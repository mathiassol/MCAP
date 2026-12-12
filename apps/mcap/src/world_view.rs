//! Play mode: full-window 3D fly-through of the world around the map centre.

use crate::mesher::{self, BlockLooks, Neighborhood};
use crate::theme;
use eframe::egui::{self, Color32, Key, Pos2};
use glam::{DVec3, Vec3};
use mcap_core::{ChunkColumn, GenLevel};
use mcap_render::world::{Camera, ChunkMeshData, SceneParams, WorldPaint, WorldRenderer};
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
}

/// Deduplicating chunk store shared by mesh workers.
pub struct ChunkStore {
    generator: Arc<dyn WorldGenerator>,
    exact: Option<Arc<dyn ExactChunks>>,
    map: Mutex<HashMap<(i32, i32), Arc<OnceLock<(Arc<ChunkColumn>, bool)>>>>,
}

impl ChunkStore {
    pub fn new(generator: Arc<dyn WorldGenerator>, exact: Option<Arc<dyn ExactChunks>>) -> Self {
        ChunkStore { generator, exact, map: Mutex::new(HashMap::new()) }
    }

    /// Returns (chunk, is_exact).
    pub fn get(&self, cx: i32, cz: i32) -> (Arc<ChunkColumn>, bool) {
        let cell = self.map.lock().entry((cx, cz)).or_default().clone();
        cell.get_or_init(|| {
            if let Some(ex) = &self.exact {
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
        let Some(ex) = &self.exact else { return false };
        let is_exact = self.map.lock().get(&(cx, cz)).and_then(|c| c.get().map(|v| v.1)).unwrap_or(false);
        if is_exact {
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
}

impl PlayState {
    pub fn new(
        generator: Arc<dyn WorldGenerator>,
        exact: Option<Arc<dyn ExactChunks>>,
        looks: Arc<dyn BlockLooks>,
        x: f64,
        z: f64,
        radius: i32,
    ) -> Self {
        let mut h = [0f32];
        generator.approx_heights(x as i32, z as i32, 1, 1, 1, &mut h);
        let sea = generator.info().sea_level as f32;
        let y = h[0].max(sea) as f64 + 42.0;
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).max(2);
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("mesh-{i}")).build().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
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
        // Exact chunks: periodically swap in real-game chunks.
        if self.last_exact_poll.elapsed().as_millis() > 700 {
            self.last_exact_poll = Instant::now();
            let keys: Vec<_> = self.meshed.iter().copied().collect();
            let mut changed = Vec::new();
            for k in keys {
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
        let fog_end = (self.radius as f32 - 1.0) * 16.0;
        SceneParams {
            sun_dir: Vec3::new(0.35, 0.82, 0.45).normalize(),
            sky_top: [0.44, 0.62, 0.98],
            sky_horizon: [0.78, 0.86, 0.98],
            fog_start: fog_end * 0.62,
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
