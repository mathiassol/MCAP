//! Play mode: full-window 3D fly-through of the world around the map centre.

use crate::mesher::{self, BlockLooks, Neighborhood};
use crate::theme;
use eframe::egui::{self, Color32, Key, Pos2};
use glam::{DVec3, Vec3};
use mcap_core::{ChunkColumn, GenLevel};
use mcap_render::world::{Camera, ChunkMeshData, FarVertex, SceneParams, WorldPaint, WorldRenderer};
use mcap_worldgen::WorldGenerator;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Supplies exact (real game) chunks when available.
pub trait ExactChunks: Send + Sync {
    fn chunk(&self, cx: i32, cz: i32) -> Option<Arc<ChunkColumn>>;
    fn request(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32);
    /// Chunks that became available since the last call.
    fn drain_new(&self) -> Vec<(i32, i32)>;
}

/// Look of the dimension in 3D.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum DimLook {
    Overworld,
    Nether,
    End,
}

/// Deduplicating chunk store shared by mesh workers.
pub struct ChunkStore {
    generator: Arc<dyn WorldGenerator>,
    exact: parking_lot::RwLock<Option<Arc<dyn ExactChunks>>>,
    map: Mutex<HashMap<(i32, i32), Arc<OnceLock<(Arc<ChunkColumn>, bool)>>>>,
}

impl ChunkStore {
    pub fn new(generator: Arc<dyn WorldGenerator>, exact: Option<Arc<dyn ExactChunks>>) -> Self {
        ChunkStore { generator, exact: parking_lot::RwLock::new(exact), map: Mutex::new(HashMap::new()) }
    }

    pub fn exact(&self) -> Option<Arc<dyn ExactChunks>> {
        self.exact.read().clone()
    }

    pub fn set_exact(&self, ex: Arc<dyn ExactChunks>) {
        *self.exact.write() = Some(ex);
    }

    /// Returns (chunk, is_exact).
    pub fn get(&self, cx: i32, cz: i32) -> (Arc<ChunkColumn>, bool) {
        let cell = self.map.lock().entry((cx, cz)).or_default().clone();
        cell.get_or_init(|| {
            if let Some(ex) = self.exact() {
                if let Some(c) = ex.chunk(cx, cz) {
                    return (c, true);
                }
            }
            (Arc::new(self.generator.generate_chunk(cx, cz, GenLevel::Surface)), false)
        })
        .clone()
    }

    /// Replace a native chunk once the exact one shows up. Returns true if it changed.
    pub fn upgrade(&self, cx: i32, cz: i32) -> bool {
        let Some(ex) = self.exact() else { return false };
        let is_exact = self.map.lock().get(&(cx, cz)).and_then(|c| c.get().map(|v| v.1)).unwrap_or(false);
        if is_exact {
            return false;
        }
        if !self.map.lock().contains_key(&(cx, cz)) {
            return false;
        }
        if let Some(c) = ex.chunk(cx, cz) {
            let cell = Arc::new(OnceLock::new());
            let _ = cell.set((c, true));
            self.map.lock().insert((cx, cz), cell);
            return true;
        }
        false
    }

    pub fn retain(&self, keep: impl Fn(i32, i32) -> bool) {
        self.map.lock().retain(|k, _| keep(k.0, k.1));
    }
}

pub struct PlayState {
    pub cam: Camera,
    vel: Vec3,
    pub speed: f32,
    fov_kick: f32,
    store: Arc<ChunkStore>,
    looks: Arc<dyn BlockLooks>,
    pool: rayon::ThreadPool,
    inflight: Arc<AtomicUsize>,
    requested: HashSet<(i32, i32)>,
    meshed: HashSet<(i32, i32)>,
    tx: crossbeam_channel::Sender<((i32, i32), ChunkMeshData)>,
    rx: crossbeam_channel::Receiver<((i32, i32), ChunkMeshData)>,
    pub radius: i32,
    started: Instant,
    last: Instant,
    pub show_hud: bool,
    frame_ms: f32,
    grabbed: bool,
    last_exact_poll: Instant,
    pub exit_to: Option<(f64, f64)>,
    look: DimLook,
    /// Centre chunk of the last real-game generation request.
    exact_center: Option<(i32, i32)>,
    generator: Arc<dyn WorldGenerator>,
    pack: Option<Arc<mcap_core::DataPack>>,
    far_center: Option<(f64, f64)>,
    far_busy: bool,
    far_tx: crossbeam_channel::Sender<((f64, f64), Vec<FarVertex>)>,
    far_rx: crossbeam_channel::Receiver<((f64, f64), Vec<FarVertex>)>,
    coverage: f32,
}

pub const FAR_N: u32 = 257;
pub const FAR_SPACING: f64 = 16.0;

/// Low-detail heightfield around (`cx`,`cz`): approximate terrain heights + biome colours.
fn build_far(generator: &dyn WorldGenerator, pack: Option<&mcap_core::DataPack>, cx: f64, cz: f64) -> ((f64, f64), Vec<FarVertex>) {
    let n = FAR_N as usize;
    let s = FAR_SPACING;
    let x0 = ((cx - s * (n as f64 - 1.0) / 2.0) / s).floor() * s;
    let z0 = ((cz - s * (n as f64 - 1.0) / 2.0) / s).floor() * s;
    let mut h = vec![0f32; n * n];
    generator.approx_heights(x0 as i32, z0 as i32, n, n, s as i32, &mut h);
    let mut b = vec![mcap_core::BiomeId::default(); n * n];
    generator.biomes_2d((x0 as i32) >> 2, (z0 as i32) >> 2, n, n, (s as i32) / 4, None, &mut b);
    let sea = generator.info().sea_level as f32;
    let mut cache: HashMap<u16, ([u8; 4], [u8; 4])> = HashMap::new();
    let mut out = Vec::with_capacity(n * n);
    let light = Vec3::new(-0.45, 0.8, -0.4).normalize();
    for j in 0..n {
        for i in 0..n {
            let k = j * n + i;
            let (ground, water) = *cache.entry(b[k].0).or_insert_with(|| {
                let name = mcap_core::biome::name(b[k]);
                let g = if crate::colors::is_snowy(name) { [236, 240, 244, 255] } else { crate::colors::natural_color(name, pack) };
                let w = crate::colors::water_color(name, pack);
                (g, w)
            });
            let hh = |ii: usize, jj: usize| h[jj.min(n - 1) * n + ii.min(n - 1)];
            let dx = hh(i + 1, j) - hh(i.saturating_sub(1), j);
            let dz = hh(i, j + 1) - hh(i, j.saturating_sub(1));
            let nrm = Vec3::new(-dx / (2.0 * s as f32), 1.0, -dz / (2.0 * s as f32)).normalize();
            let shade = (0.55 + 0.6 * nrm.dot(light).max(0.0)).min(1.15);
            let is_water = h[k] < sea;
            let (c, y) = if is_water { (water, sea - 0.1) } else { (ground, h[k]) };
            let f = if is_water { 1.0 } else { shade };
            out.push(FarVertex {
                pos: [(i as f64 * s) as f32, y, (j as f64 * s) as f32],
                color: [(c[0] as f32 * f).min(255.0) as u8, (c[1] as f32 * f).min(255.0) as u8, (c[2] as f32 * f).min(255.0) as u8, 255],
            });
        }
    }
    ((x0, z0), out)
}

impl PlayState {
    pub fn new(
        generator: Arc<dyn WorldGenerator>,
        exact: Option<Arc<dyn ExactChunks>>,
        looks: Arc<dyn BlockLooks>,
        pack: Option<Arc<mcap_core::DataPack>>,
        x: f64,
        z: f64,
        radius: i32,
        look: DimLook,
    ) -> Self {
        let mut h = [0f32];
        generator.approx_heights(x as i32, z as i32, 1, 1, 1, &mut h);
        let sea = generator.info().sea_level as f32;
        let y = match look {
            // Under the Nether roof, in the open cavern layer.
            DimLook::Nether => 72.0,
            _ => h[0].max(sea) as f64 + 42.0,
        };
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).max(2);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("mesh-{i}")).build().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (far_tx, far_rx) = crossbeam_channel::unbounded();
        let gen_for_far = generator.clone();
        if let Some(ex) = &exact {
            let (cx, cz) = ((x as i32) >> 4, (z as i32) >> 4);
            ex.request(cx - radius, cz - radius, cx + radius, cz + radius);
        }
        PlayState {
            cam: Camera { pos: DVec3::new(x, y, z), yaw: 0.0, pitch: -0.32, fov_y: 72f32.to_radians() },
            vel: Vec3::ZERO,
            speed: 24.0,
            fov_kick: 0.0,
            store: Arc::new(ChunkStore::new(generator, exact)),
            generator: gen_for_far,
            pack,
            far_center: None,
            far_busy: false,
            far_tx,
            far_rx,
            coverage: 0.0,
            looks,
            pool,
            inflight: Arc::new(AtomicUsize::new(0)),
            requested: HashSet::new(),
            meshed: HashSet::new(),
            tx,
            rx,
            radius,
            started: Instant::now(),
            last: Instant::now(),
            show_hud: true,
            frame_ms: 16.0,
            grabbed: false,
            last_exact_poll: Instant::now(),
            exit_to: None,
            look,
            exact_center: None,
        }
    }

    /// Real-game chunks became available (server finished starting): use them from now on.
    pub fn attach_exact(&mut self, ex: Arc<dyn ExactChunks>) {
        if self.store.exact().is_none() {
            self.store.set_exact(ex);
            self.exact_center = None;
        }
    }

    fn center_chunk(&self) -> (i32, i32) {
        ((self.cam.pos.x.floor() as i32) >> 4, (self.cam.pos.z.floor() as i32) >> 4)
    }

    fn schedule(&mut self) {
        let (ccx, ccz) = self.center_chunk();
        let r = self.radius;
        let cap = self.pool.current_num_threads() * 2;
        let fwd = self.cam.forward();
        let mut want: Vec<((i32, i32), f32)> = Vec::new();
        for dz in -r..=r {
            for dx in -r..=r {
                let d2 = (dx * dx + dz * dz) as f32;
                if d2 > (r * r) as f32 + 0.5 {
                    continue;
                }
                let k = (ccx + dx, ccz + dz);
                if self.requested.contains(&k) {
                    continue;
                }
                // Prefer chunks in front of the camera.
                let dir = Vec3::new(dx as f32, 0.0, dz as f32).normalize_or_zero();
                let facing = 1.0 - 0.5 * dir.dot(Vec3::new(fwd.x, 0.0, fwd.z).normalize_or_zero()).max(0.0);
                want.push((k, d2.sqrt() * facing));
            }
        }
        want.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in want {
            if self.inflight.load(Ordering::Relaxed) >= cap {
                break;
            }
            self.requested.insert(k);
            self.spawn_mesh(k);
        }
    }

    fn spawn_mesh(&self, k: (i32, i32)) {
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let store = self.store.clone();
        let looks = self.looks.clone();
        let tx = self.tx.clone();
        let inflight = self.inflight.clone();
        self.pool.spawn(move || {
            let mut chunks: [Option<Arc<ChunkColumn>>; 9] = Default::default();
            for dz in -1..=1 {
                for dx in -1..=1 {
                    chunks[((dz + 1) * 3 + dx + 1) as usize] = Some(store.get(k.0 + dx, k.1 + dz).0);
                }
            }
            let refs: [Option<&ChunkColumn>; 9] = std::array::from_fn(|i| chunks[i].as_deref());
            let mesh = mesher::mesh_chunk(&Neighborhood { chunks: refs }, &*looks);
            let _ = tx.send((k, mesh));
            inflight.fetch_sub(1, Ordering::Relaxed);
        });
    }

    /// Integrate input and camera. Returns false when the user leaves play mode.
    pub fn update(&mut self, ctx: &egui::Context) -> bool {
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.1);
        self.last = now;
        self.frame_ms = self.frame_ms * 0.9 + dt * 1000.0 * 0.1;

        if !self.grabbed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::Confined));
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
            self.grabbed = true;
        }

        let mut exit = false;
        let mut look = egui::Vec2::ZERO;
        let mut scroll = 0.0;
        let (mut fwd, mut right, mut up, mut sprint) = (0.0f32, 0.0f32, 0.0f32, false);
        ctx.input(|i| {
            for e in &i.raw.events {
                match e {
                    egui::Event::MouseMoved(d) => look += *d,
                    egui::Event::MouseWheel { delta, unit, .. } => {
                        scroll += delta.y * if *unit == egui::MouseWheelUnit::Line { 40.0 } else { 1.0 };
                    }
                    _ => {}
                }
            }
            if i.key_pressed(Key::Escape) {
                exit = true;
            }
            if i.key_pressed(Key::Tab) {
                self.show_hud = !self.show_hud;
            }
            if i.key_pressed(Key::F11) {
                let fs = i.viewport().fullscreen.unwrap_or(false);
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
            }
            if i.key_down(Key::W) {
                fwd += 1.0;
            }
            if i.key_down(Key::S) {
                fwd -= 1.0;
            }
            if i.key_down(Key::D) {
                right += 1.0;
            }
            if i.key_down(Key::A) {
                right -= 1.0;
            }
            if i.key_down(Key::Space) || i.key_down(Key::E) {
                up += 1.0;
            }
            if i.modifiers.shift || i.key_down(Key::Q) {
                up -= 1.0;
            }
            sprint = i.modifiers.ctrl || i.modifiers.alt;
        });
        if exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorGrab(egui::CursorGrab::None));
            ctx.send_viewport_cmd(egui::ViewportCommand::CursorVisible(true));
            self.exit_to = Some((self.cam.pos.x, self.cam.pos.z));
            return false;
        }

        let sens = 0.0022;
        self.cam.yaw -= look.x * sens;
        self.cam.pitch = (self.cam.pitch - look.y * sens).clamp(-1.55, 1.55);
        if scroll != 0.0 {
            self.speed = (self.speed * (1.0 + scroll * 0.0025)).clamp(2.0, 600.0);
        }

        let yaw_fwd = Vec3::new(-self.cam.yaw.sin(), 0.0, -self.cam.yaw.cos());
        let yaw_right = Vec3::new(yaw_fwd.z * -1.0, 0.0, yaw_fwd.x);
        let mut wish = yaw_fwd * fwd + yaw_right * right + Vec3::Y * up;
        if wish.length_squared() > 1.0 {
            wish = wish.normalize();
        }
        let speed = self.speed * if sprint { 3.0 } else { 1.0 };
        let target = wish * speed;
        // Critically damped approach to the target velocity for a smooth, weighty feel.
        let k = 1.0 - (-dt * 9.0).exp();
        self.vel += (target - self.vel) * k;
        self.cam.pos += DVec3::new(self.vel.x as f64, self.vel.y as f64, self.vel.z as f64) * dt as f64;
        let kick_target = if sprint && wish != Vec3::ZERO { 1.0 } else { 0.0 };
        self.fov_kick += (kick_target - self.fov_kick) * (1.0 - (-dt * 6.0).exp());
        self.cam.fov_y = (72.0 + 10.0 * self.fov_kick).to_radians();
        true
    }

    /// Stream chunks and upload finished meshes.
    pub fn stream(&mut self, renderer: &mut WorldRenderer, device: &mcap_render::wgpu::Device, queue: &mcap_render::wgpu::Queue) {
        // Upload a bounded amount per frame to keep frame times smooth.
        let mut budget = 6 * 1024 * 1024usize;
        while budget > 0 {
            let Ok((k, mesh)) = self.rx.try_recv() else { break };
            let bytes = (mesh.opaque.len() + mesh.cutout.len() + mesh.translucent.len()) * 24;
            renderer.upload_chunk(device, queue, k, &mesh);
            self.meshed.insert(k);
            budget = budget.saturating_sub(bytes.max(1));
        }
        // Distant terrain: rebuild in the background when the camera moved far enough.
        if let Ok((origin, verts)) = self.far_rx.try_recv() {
            renderer.set_far_terrain(device, origin, FAR_N, &verts);
            self.far_busy = false;
        }
        let (px, pz) = (self.cam.pos.x, self.cam.pos.z);
        let moved = self.far_center.is_none_or(|(fx, fz)| (fx - px).abs() > 512.0 || (fz - pz).abs() > 512.0);
        if moved && !self.far_busy {
            self.far_busy = true;
            self.far_center = Some((px, pz));
            let g = self.generator.clone();
            let pack = self.pack.clone();
            let tx = self.far_tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(build_far(&*g, pack.as_deref(), px, pz));
            });
        }
        // Radius around the camera fully covered by meshed chunks (the far terrain hole).
        {
            let (ccx, ccz) = self.center_chunk();
            let mut r = 0;
            'grow: while r < self.radius {
                let n = r + 1;
                for dz in -n..=n {
                    for dx in -n..=n {
                        if dx * dx + dz * dz <= n * n && !self.meshed.contains(&(ccx + dx, ccz + dz)) {
                            break 'grow;
                        }
                    }
                }
                r = n;
            }
            self.coverage = (r as f32 - 1.0).max(0.0) * 16.0;
        }
        // Unload far chunks.
        let (ccx, ccz) = self.center_chunk();
        let r = self.radius + 2;
        let far = |k: &(i32, i32)| (k.0 - ccx).abs() > r || (k.1 - ccz).abs() > r;
        let drop: Vec<_> = self.meshed.iter().filter(|k| far(k)).copied().collect();
        for k in drop {
            renderer.remove_chunk(k);
            self.meshed.remove(&k);
        }
        self.requested.retain(|k| !far(k));
        if self.started.elapsed().as_secs() % 4 == 0 {
            self.store.retain(|x, z| (x - ccx).abs() <= r + 1 && (z - ccz).abs() <= r + 1);
        }
        // Real-game chunks: keep generating around the camera and swap them in as they arrive.
        if let Some(ex) = self.store.exact() {
            let (ccx, ccz) = self.center_chunk();
            let far = self.exact_center.is_none_or(|(x, z)| (x - ccx).abs() > 3 || (z - ccz).abs() > 3);
            if far {
                self.exact_center = Some((ccx, ccz));
                let r = self.radius;
                ex.request(ccx - r, ccz - r, ccx + r, ccz + r);
            }
        }
        if self.last_exact_poll.elapsed().as_millis() > 250 {
            self.last_exact_poll = Instant::now();
            let fresh = self.store.exact().map(|e| e.drain_new()).unwrap_or_default();
            let mut changed = Vec::new();
            for k in fresh {
                if self.store.upgrade(k.0, k.1) {
                    changed.push(k);
                }
            }
            for k in changed {
                for dz in -1..=1 {
                    for dx in -1..=1 {
                        let n = (k.0 + dx, k.1 + dz);
                        if self.requested.contains(&n) && self.inflight.load(Ordering::Relaxed) < 64 {
                            self.spawn_mesh(n);
                        }
                    }
                }
            }
        }
        self.schedule();
    }

    pub fn scene(&self) -> SceneParams {
        let chunk_dist = (self.radius as f32 - 1.0) * 16.0;
        let fog_end = (FAR_N as f32 - 1.0) * FAR_SPACING as f32 * 0.46;
        SceneParams {
            chunk_dist,
            far_hole: self.coverage,
            sun_dir: Vec3::new(0.35, 0.82, 0.45).normalize(),
            sky_top: match self.look {
                DimLook::Overworld => [0.44, 0.62, 0.98],
                DimLook::Nether => [0.20, 0.03, 0.02],
                DimLook::End => [0.05, 0.03, 0.08],
            },
            sky_horizon: match self.look {
                DimLook::Overworld => [0.78, 0.86, 0.98],
                DimLook::Nether => [0.34, 0.08, 0.05],
                DimLook::End => [0.16, 0.12, 0.20],
            },
            fog_start: fog_end * 0.35,
            fog_end,
            time: self.started.elapsed().as_secs_f32(),
        }
    }

    pub fn ui(&self, ui: &mut egui::Ui, rect: egui::Rect, stats: mcap_render::world::FrameStats, biome: &str) {
        ui.painter().add(egui_wgpu_callback(rect));
        let p = ui.painter();
        // Crosshair.
        let c = rect.center();
        let s = egui::Stroke::new(1.5, Color32::from_white_alpha(170));
        p.line_segment([c - egui::vec2(7.0, 0.0), c + egui::vec2(7.0, 0.0)], s);
        p.line_segment([c - egui::vec2(0.0, 7.0), c + egui::vec2(0.0, 7.0)], s);
        if self.show_hud {
            let pos = self.cam.pos;
            let lines = [
                format!("{:.1}  {:.1}  {:.1}", pos.x, pos.y, pos.z),
                biome.to_string(),
                format!("{:.0} fps  ·  {} chunks  ·  {:.0} b/s", 1000.0 / self.frame_ms.max(0.1), stats.chunks_drawn, self.speed),
            ];
            let mut y = rect.top() + 16.0;
            for l in lines {
                let g = p.layout_no_wrap(l, theme::mono(12.0), Color32::from_white_alpha(230));
                let r = egui::Rect::from_min_size(Pos2::new(rect.left() + 14.0, y), g.size()).expand2(egui::vec2(6.0, 3.0));
                p.rect_filled(r, 4.0, Color32::from_black_alpha(110));
                p.galley(Pos2::new(rect.left() + 14.0, y), g, Color32::WHITE);
                y += 22.0;
            }
        }
        let t = self.started.elapsed().as_secs_f32();
        if t < 6.0 {
            let a = ((6.0 - t).min(1.0) * 200.0) as u8;
            p.text(
                Pos2::new(rect.center().x, rect.bottom() - 28.0),
                egui::Align2::CENTER_CENTER,
                "WASD move  ·  Space / Shift up-down  ·  Ctrl sprint  ·  Scroll speed  ·  Tab HUD  ·  F11 fullscreen  ·  Esc back to map",
                theme::mono(12.0),
                Color32::from_white_alpha(a),
            );
        }
    }
}

fn egui_wgpu_callback(rect: egui::Rect) -> egui::Shape {
    egui::Shape::Callback(mcap_render::egui_wgpu::Callback::new_paint_callback(rect, WorldPaint))
}
