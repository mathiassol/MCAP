//! Application state, layout and frame loop.

use crate::colors;
use crate::map_view::{self, MapCamera, MapOptions};
use crate::summary::SummaryCache;
use crate::theme::{self, ACCENT, ACCENT_TEXT, BORDER, PANEL, RAISED, TEXT, TEXT_DIM, TEXT_FAINT};
use crate::tiles::{Source, TileManager};
use crate::world::{self, LoadedWorld, ProfileData, WorldSpec};
use crate::world_view::PlayState;
use eframe::egui::{self, Align, Color32, Frame, Layout, Margin, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;
use glam::DVec2;
use mcap_core::{BiomeId, biome};
use mcap_render::map::{MapPaint, MapRenderer, MapStyle};
use mcap_render::world::WorldRenderer;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

pub const TEXTURE_SLOTS: u32 = 2048;

pub fn icon() -> egui::IconData {
    if let Ok(img) = image::load_from_memory(include_bytes!("../../../assets/icon/mcap.png")) {
        let img = img.to_rgba8();
        return egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() };
    }
    // Monochrome isometric-cube mark drawn procedurally (crisp at any size).
    let s = 64usize;
    let mut rgba = vec![0u8; s * s * 4];
    let c = (s as f32 / 2.0, s as f32 / 2.0);
    for y in 0..s {
        for x in 0..s {
            let (px, py) = (x as f32 + 0.5 - c.0, y as f32 + 0.5 - c.1);
            // Hexagon outline of an isometric cube.
            let r = 26.0;
            let ax = px.abs();
            let inside = ax <= r * 0.866 && py.abs() + ax * 0.577 <= r;
            if !inside {
                continue;
            }
            let top = py < 0.0 && py.abs() + ax * 0.577 > ax * 0.577 * 2.0 - 0.0 && py + ax * 0.577 <= 0.0;
            let shade = if top {
                245
            } else if px < 0.0 {
                170
            } else {
                105
            };
            let i = (y * s + x) * 4;
            rgba[i..i + 4].copy_from_slice(&[shade, shade, shade, 255]);
        }
    }
    egui::IconData { rgba, width: s as u32, height: s as u32 }
}

/// A selectable world source in the sidebar.
#[derive(Clone)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub mc_version: String,
    pub profile: Option<Arc<mcap_profiles::Profile>>,
    pub worlds: Vec<(String, i64)>,
    /// Edit revision (world testers): part of the cache identity.
    pub rev: u64,
}

enum LoadMsg {
    Progress(String),
    Done(Result<(Arc<ProfileData>, LoadedWorld), String>),
}

pub struct App {
    targets: Vec<Target>,
    selected: usize,
    seed_text: String,
    applied_seed: Option<i64>,
    world: Option<Arc<LoadedWorld>>,
    profile_data: Option<Arc<ProfileData>>,
    loading: Option<(String, Receiver<LoadMsg>)>,
    error: Option<String>,
    tiles: TileManager,
    cam: MapCamera,
    opts: MapOptions,
    palette_len: usize,
    play: Option<PlayState>,
    hover: Option<HoverInfo>,
    goto_text: String,
    started: Instant,
    radius: i32,
    uploaded_epoch: u64,
    settings: crate::settings::Settings,
    last_save: Instant,
    exact: Option<Arc<crate::exact::ExactBridge>>,
    /// Identity (profile/world/seed) the running exact server belongs to.
    exact_world: String,
    exact_error: Option<String>,
    eula_prompt: bool,
    update: crate::update::Updater,
    /// Selected dimension id and the dimensions of the loaded world `(id, has_ceiling)`.
    dimension: String,
    dims: Vec<(String, bool)>,
    play_after_eula: bool,
    play_without_exact: bool,
    server_wanted: bool,
    /// Sidebar tab: 0 = launcher profiles, 1 = world tester.
    tab: usize,
    testers: Vec<crate::tester::Tester>,
    tester_ui: crate::tester_ui::TesterUi,
    import_from: usize,
    store: Option<Arc<crate::store::WorldStore>>,
}

const EULA_TEXT: &str = "MCAP will download the official Minecraft server (and your profile's mod loader) and run it headless on this PC to generate chunks exactly as the game does. Running the server requires accepting the Minecraft End User License Agreement.";

struct HoverInfo {
    block: (i64, i64),
    biome: BiomeId,
    height: f32,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        if let Some(rs) = cc.wgpu_render_state.as_ref() {
            let map = MapRenderer::new(&rs.device, rs.target_format);
            let mut world = WorldRenderer::new(&rs.device, rs.target_format);
            world.init_block_textures(&rs.device, TEXTURE_SLOTS);
            let mut r = rs.renderer.write();
            r.callback_resources.insert(map);
            r.callback_resources.insert(world);
        }
        let mut targets = crate::profiles_glue::discover_targets();
        let testers = crate::tester::list();
        targets.extend(testers.iter().map(crate::profiles_glue::tester_target));
        let st = crate::settings::Settings::load();
        let mut app = App {
            targets,
            selected: 0,
            seed_text: String::new(),
            applied_seed: None,
            world: None,
            profile_data: None,
            loading: None,
            error: None,
            tiles: TileManager::new(),
            cam: MapCamera::default(),
            opts: MapOptions {
                style: MapStyle::Biomes,
                exact: false,
                chunk_grid: true,
                region_grid: false,
                contours: false,
                relief: 1.0,
            },
            palette_len: 0,
            play: None,
            hover: None,
            goto_text: String::new(),
            started: Instant::now(),
            radius: st.radius.clamp(6, 40),
            uploaded_epoch: 0,
            settings: st.clone(),
            last_save: Instant::now(),
            exact: None,
            exact_world: String::new(),
            exact_error: None,
            eula_prompt: false,
            update: crate::update::Updater::start(cc.egui_ctx.clone()),
            dimension: if st.dimension.is_empty() { "minecraft:overworld".into() } else { st.dimension.clone() },
            dims: Vec::new(),
            play_after_eula: false,
            play_without_exact: false,
            server_wanted: false,
            tab: 0,
            testers: Vec::new(),
            tester_ui: Default::default(),
            import_from: 0,
            store: None,
        };
        app.testers = testers;
        app.selected = app.targets.iter().position(|t| t.id == st.target).unwrap_or(0);
        app.tab = if st.target.starts_with("tester:") { 1 } else { 0 };
        app.seed_text = if st.seed.trim().is_empty() { random_seed().to_string() } else { st.seed.clone() };
        app.cam.center = DVec2::new(st.center[0], st.center[1]);
        app.cam.zoom = st.zoom.clamp(map_view::MIN_ZOOM, map_view::MAX_ZOOM);
        app.cam.target_zoom = app.cam.zoom;
        app.opts.style = [MapStyle::Biomes, MapStyle::Terrain, MapStyle::Mono][(st.style as usize).min(2)];
        app.opts.exact = true;
        app.opts.chunk_grid = st.chunk_grid;
        app.opts.region_grid = st.region_grid;
        app.opts.contours = st.contours;
        app.opts.relief = st.relief;
        app.apply();
        app
    }

    fn current_seed(&self) -> i64 {
        mcap_core::parse_seed(&self.seed_text).unwrap_or(0)
    }

    /// (Re)load the world for the selected target + seed.
    fn apply(&mut self) {
        let Some(t) = self.targets.get(self.selected).cloned() else {
            self.error = Some("No Minecraft installation found. Install Minecraft or a launcher profile and restart.".into());
            return;
        };
        let seed = self.current_seed();
        self.applied_seed = Some(seed);
        let world = t.profile.as_ref().and_then(|p| p.worlds.iter().find(|w| w.seed == Some(seed)).cloned());
        let data_id = format!("{}#{}|{}", t.id, t.rev, world.as_ref().map(|w| w.dir.display().to_string()).unwrap_or_default());
        let spec = WorldSpec {
            profile_id: data_id.clone(),
            mc_version: t.mc_version.clone(),
            profile: t.profile.clone(),
            world,
            seed,
            dimension: self.dimension.clone(),
        };
        let reuse = self.profile_data.clone().filter(|d| d.profile_id == data_id);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let progress = |s: &str| {
                let _ = tx.send(LoadMsg::Progress(s.to_string()));
            };
            let result = (|| -> anyhow::Result<(Arc<ProfileData>, LoadedWorld)> {
                let data = match reuse {
                    Some(d) => d,
                    None => Arc::new(world::load_profile_data(&spec, &progress)?),
                };
                progress("Preparing generator");
                let mut spec = spec;
                // Fall back to the overworld if the saved dimension doesn't exist in this profile.
                if !world::dimensions(&data.pack).iter().any(|(d, _)| *d == spec.dimension) {
                    spec.dimension = "minecraft:overworld".into();
                }
                let w = world::build_world(spec, &data, TEXTURE_SLOTS)?;
                Ok((data, w))
            })();
            let _ = tx.send(LoadMsg::Done(result.map_err(|e| format!("{e:#}"))));
        });
        self.loading = Some(("Loading".into(), rx));
        self.error = None;
    }

    fn poll_loading(&mut self) {
        let Some((label, rx)) = &mut self.loading else { return };
        while let Ok(m) = rx.try_recv() {
            match m {
                LoadMsg::Progress(s) => *label = s,
                LoadMsg::Done(Ok((data, w))) => {
                    self.profile_data = Some(data);
                    let w = Arc::new(w);
                    self.install_world(w);
                    self.loading = None;
                    // Dev/testing hook: jump straight into Play mode.
                    if std::env::var_os("MCAP_AUTOPLAY").is_some() && self.play.is_none() {
                        self.enter_play();
                    }
                    return;
                }
                LoadMsg::Done(Err(e)) => {
                    self.error = Some(e);
                    self.loading = None;
                    return;
                }
            }
        }
    }

    fn ceiling(&self) -> bool {
        self.dims.iter().any(|(d, c)| *d == self.dimension && *c)
    }

    fn install_world(&mut self, w: Arc<LoadedWorld>) {
        self.dims = world::dimensions(&w.pack);
        self.dimension = w.spec.dimension.clone();
        let ceiling = self.ceiling();
        let scan_from = ceiling.then_some(100);
        let looks = w.looks.clone();
        let colorize: Arc<crate::summary::Colorizer> = Arc::new(move |b, bi| looks.map_color(b, bi));
        // Everything generated for this world is cached on disk under a stable key.
        let world_id = format!("{}|{}", w.spec.profile_id, w.spec.seed);
        let key = crate::store::world_key(&[
            &world_id,
            &w.spec.mc_version,
            &w.pack.layers.join(";"),
            &w.pack.file_count().to_string(),
        ]);
        let store = crate::store::WorldStore::open(&key, &self.dimension);
        let generator = w.generator.clone();
        let sea = generator.info().sea_level;
        let st = store.clone();
        self.tiles.set_source(|epoch| {
            Some(Source {
                epoch,
                generator,
                sea_level: sea,
                summaries: Arc::new(SummaryCache::new(24_000, colorize, scan_from)),
                store: st,
                snowy: crate::tiles::snowy_table(),
                fixed_biome_qy: ceiling.then_some(16),
            })
        });
        self.palette_len = 0;
        // Same world, other dimension: keep the server running and just retarget it.
        if self.exact_world == world_id {
            if let Some(b) = &self.exact {
                b.set_dimension(&self.dimension, store.clone(), scan_from);
            }
        } else {
            self.exact = None; // dropping the bridge stops the previous server
            self.exact_world = world_id;
            self.exact_error = None;
        }
        self.store = Some(store);
        self.world = Some(w);
    }

    /// Start (or keep) the real-game server when Exact quality is selected.
    fn ensure_exact(&mut self) {
        let wanted = self.server_wanted || self.play.is_some();
        if !wanted || self.exact.is_some() || self.exact_error.is_some() || self.eula_prompt {
            return;
        }
        let Some(w) = self.world.clone() else { return };
        if !mcap_exact::eula_accepted(&mcap_exact::default_cache_root()) {
            self.eula_prompt = true;
            return;
        }
        let spec = crate::exact::spec_for(w.spec.profile.as_deref(), &w.spec.mc_version, w.spec.world.as_ref());
        let looks = w.looks.clone();
        let colorize: Arc<crate::summary::Colorizer> = Arc::new(move |b, bi| looks.map_color(b, bi));
        let Some(store) = self.store.clone() else { return };
        let scan_from = self.ceiling().then_some(100);
        match crate::exact::ExactBridge::start(spec, w.spec.seed, colorize, &self.dimension, store, scan_from) {
            Ok(b) => self.exact = Some(b),
            Err(e) => self.exact_error = Some(format!("{e:#}")),
        }
    }

    fn eula_dialog(&mut self, ctx: &egui::Context) {
        if !self.eula_prompt {
            return;
        }
        let mut close = false;
        let mut accepted = false;
        egui::Window::new("exact-eula")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(420.0, 0.0))
            .show(ctx, |ui| {
                ui.label(RichText::new("Exact mode runs the real game").font(theme::bold(16.0)).color(TEXT));
                ui.add_space(6.0);
                ui.label(RichText::new(EULA_TEXT).color(TEXT_DIM));
                ui.add_space(4.0);
                ui.hyperlink_to(RichText::new("Read the Minecraft EULA").color(TEXT), "https://aka.ms/MinecraftEULA");
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(RichText::new("I accept").color(ACCENT_TEXT)).fill(ACCENT)).clicked() {
                        let _ = mcap_exact::accept_eula(&mcap_exact::default_cache_root());
                        close = true;
                        accepted = true;
                    }
                    if ui.button(if self.play_after_eula { "Play without it" } else { "Cancel" }).clicked() {
                        self.server_wanted = false;
                        close = true;
                    }
                });
            });
        if close {
            self.eula_prompt = false;
            if std::mem::take(&mut self.play_after_eula) {
                self.play_without_exact = !accepted;
                self.enter_play();
                self.play_without_exact = false;
            }
        }
    }

    fn upload_tiles(&mut self, frame: &eframe::Frame) {
        let Some(rs) = frame.wgpu_render_state() else { return };
        let results = self.tiles.poll(32);
        let mut r = rs.renderer.write();
        let Some(map) = r.callback_resources.get_mut::<MapRenderer>() else { return };
        // New biomes may have been interned by generation: refresh palette rows.
        let n = biome::count();
        if n != self.palette_len {
            let rows = colors::build_rows(self.world.as_ref().map(|w| &*w.pack));
            for (i, row) in rows.iter().enumerate() {
                map.set_palette_row(&rs.queue, i as u32, row);
            }
            self.palette_len = n;
        }
        if self.tiles.epoch() != self.uploaded_epoch {
            map.evict_all();
            self.uploaded_epoch = self.tiles.epoch();
        }
        let mut evicted = Vec::new();
        for t in results {
            if let Some(e) = map.upload(&rs.queue, t.key.pack(), &t.data) {
                evicted.push(e);
            }
        }
        drop(r);
        for e in evicted {
            self.tiles.forget(e);
        }
    }

    fn update_hover(&mut self, block: Option<(i64, i64)>) {
        let (Some(b), Some(w)) = (block, &self.world) else {
            self.hover = None;
            return;
        };
        if self.hover.as_ref().is_some_and(|h| h.block == b) {
            return;
        }
        let g = &w.generator;
        let mut h = [0f32];
        g.approx_heights(b.0 as i32, b.1 as i32, 1, 1, 1, &mut h);
        let qy = if self.ceiling() { 16 } else { ((h[0].max(g.info().sea_level as f32) as i32) - 1) >> 2 };
        let bi = g.biome_at_quart((b.0 >> 2) as i32, qy, (b.1 >> 2) as i32);
        self.hover = Some(HoverInfo { block: b, biome: bi, height: h[0] });
    }

    fn enter_play(&mut self) {
        // Play generates the real world around you; that needs the EULA once.
        if !mcap_exact::eula_accepted(&mcap_exact::default_cache_root()) && !self.play_without_exact {
            self.eula_prompt = true;
            self.play_after_eula = true;
            return;
        }
        let Some(w) = &self.world else { return };
        let looks: Arc<dyn crate::mesher::BlockLooks> = w.looks.clone();
        let exact: Option<Arc<dyn crate::world_view::ExactChunks>> = self.exact.clone().map(|b| b as Arc<dyn crate::world_view::ExactChunks>);
        let look = match self.dimension.as_str() {
            "minecraft:the_nether" => crate::world_view::DimLook::Nether,
            "minecraft:the_end" => crate::world_view::DimLook::End,
            _ if self.ceiling() => crate::world_view::DimLook::Nether,
            _ => crate::world_view::DimLook::Overworld,
        };
        self.play = Some(PlayState::new(
            w.generator.clone(),
            exact,
            looks,
            Some(w.pack.clone()),
            self.cam.center.x,
            self.cam.center.y,
            self.radius,
            look,
        ));
    }

    /// Re-read a tester from disk and reload the world if it is selected.
    fn refresh_tester(&mut self, id: &str) {
        let Some(t) = self.testers.iter().find(|t| t.id() == id).cloned() else { return };
        let target = crate::profiles_glue::tester_target(&t);
        if let Some(i) = self.targets.iter().position(|x| x.id == id) {
            self.targets[i] = target;
            if i == self.selected {
                self.profile_data = None;
                self.apply();
            }
        }
    }

    fn add_tester(&mut self, t: crate::tester::Tester) {
        self.targets.push(crate::profiles_glue::tester_target(&t));
        self.testers.push(t);
        self.selected = self.targets.len() - 1;
        self.profile_data = None;
        self.apply();
    }

    fn selected_tester(&self) -> Option<usize> {
        let id = &self.targets.get(self.selected)?.id;
        self.testers.iter().position(|t| t.id() == *id)
    }

    fn tester_sidebar(&mut self, ui: &mut egui::Ui) -> Option<usize> {
        let mut clicked = None;
        section(ui, "Test worlds");
        egui::ScrollArea::vertical().id_salt("testers").max_height(170.0).show(ui, |ui| {
            for (i, t) in self.targets.iter().enumerate().filter(|(_, t)| t.id.starts_with("tester:")) {
                if profile_row(ui, i == self.selected, &t.name, &t.detail).clicked() {
                    clicked = Some(i);
                }
            }
            if self.testers.is_empty() {
                ui.label(RichText::new("No test worlds yet").color(TEXT_DIM));
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("New").on_hover_text("Start from scratch").clicked() {
                self.tester_ui.creating = !self.tester_ui.creating;
            }
            let profiles: Vec<(usize, String)> = self
                .targets
                .iter()
                .enumerate()
                .filter(|(_, t)| t.profile.is_some() && !t.id.starts_with("tester:"))
                .map(|(i, t)| (i, t.name.clone()))
                .collect();
            if !profiles.is_empty() {
                let cur = profiles.iter().find(|(i, _)| *i == self.import_from).map(|p| p.1.clone()).unwrap_or_else(|| profiles[0].1.clone());
                egui::ComboBox::from_id_salt("import-from").selected_text(cur).width(110.0).show_ui(ui, |ui| {
                    for (i, n) in &profiles {
                        ui.selectable_value(&mut self.import_from, *i, n);
                    }
                });
                if ui.button("Import").on_hover_text("Copy this profile's worldgen mods (with dependencies) and configs").clicked() {
                    let src = self.targets.get(self.import_from).filter(|t| !t.id.starts_with("tester:")).or_else(|| self.targets.get(profiles[0].0));
                    if let Some(p) = src.and_then(|t| t.profile.clone()) {
                        match crate::tester::Tester::import(&p, &format!("{} test", p.name)) {
                            Ok(t) => self.add_tester(t),
                            Err(e) => self.error = Some(format!("Import failed: {e:#}")),
                        }
                    }
                }
            }
        });
        if let Some(t) = self.tester_ui.new_form(ui) {
            self.add_tester(t);
        }
        if let Some(ti) = self.selected_tester() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let b = egui::Button::new(RichText::new("Mods & config").color(ACCENT_TEXT)).fill(ACCENT);
                if ui.add(b).clicked() {
                    self.tester_ui.open = true;
                }
                if ui.button("Delete").clicked() {
                    let t = self.testers.remove(ti);
                    let id = t.id();
                    t.delete();
                    self.targets.retain(|x| x.id != id);
                    self.selected = 0;
                    self.profile_data = None;
                    self.apply();
                }
            });
        }
        clicked
    }

    // ----------------------------------------------------------------------------------- UI

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(icon::CUBE).font(theme::icons(20.0)).color(TEXT));
            ui.label(RichText::new("MCAP").font(theme::bold(17.0)).color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("v{}", crate::VERSION)).font(theme::mono(11.0)).color(TEXT_FAINT));
            });
        });
        ui.add_space(14.0);

        self.tab = segmented(ui, "sidebar-tab", self.tab, &[("Profiles", "Your launcher profiles"), ("World tester", "Build test setups from worldgen mods")]);
        ui.add_space(10.0);
        let mut clicked = None;
        if self.tab == 0 {
            section(ui, "Profile");
            egui::ScrollArea::vertical().id_salt("profiles").max_height(220.0).show(ui, |ui| {
                for (i, t) in self.targets.iter().enumerate().filter(|(_, t)| !t.id.starts_with("tester:")) {
                    let sel = i == self.selected;
                    if profile_row(ui, sel, &t.name, &t.detail).clicked() {
                        clicked = Some(i);
                    }
                }
                if self.targets.is_empty() {
                    ui.label(RichText::new("No profiles found").color(TEXT_DIM));
                }
            });
        } else {
            clicked = self.tester_sidebar(ui);
        }
        if let Some(i) = clicked {
            if i != self.selected {
                self.selected = i;
                self.profile_data = None;
                self.apply();
            }
        }

        ui.add_space(12.0);
        section(ui, "Seed");
        let mut apply = false;
        ui.horizontal(|ui| {
            let te = egui::TextEdit::singleline(&mut self.seed_text)
                .font(theme::mono(13.0))
                .hint_text("Seed or text")
                .desired_width(ui.available_width() - 64.0)
                .margin(Margin::symmetric(8, 6));
            let r = ui.add(te);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                apply = true;
            }
            if icon_button(ui, icon::DICE_FIVE, "Random seed").clicked() {
                self.seed_text = random_seed().to_string();
                apply = true;
            }
            if icon_button(ui, icon::COPY, "Copy seed").clicked() {
                ui.ctx().copy_text(self.current_seed().to_string());
            }
        });
        let worlds: Vec<(String, i64)> = self.targets.get(self.selected).map(|t| t.worlds.clone()).unwrap_or_default();
        if !worlds.is_empty() {
            ui.add_space(2.0);
            egui::ComboBox::from_id_salt("worlds")
                .width(ui.available_width())
                .selected_text(RichText::new("Use a seed from a saved world").color(TEXT_DIM))
                .show_ui(ui, |ui| {
                    for (name, seed) in &worlds {
                        if ui.selectable_label(false, format!("{name}   {seed}")).clicked() {
                            self.seed_text = seed.to_string();
                            apply = true;
                        }
                    }
                });
        }
        if apply || (self.applied_seed != Some(self.current_seed()) && !ui.ctx().egui_wants_keyboard_input()) {
            if self.applied_seed != Some(self.current_seed()) {
                self.apply();
            }
        }

        ui.add_space(12.0);
        section(ui, "Dimension");
        let mut new_dim = None;
        egui::ComboBox::from_id_salt("dimension")
            .width(ui.available_width())
            .selected_text(world::pretty_dimension(&self.dimension))
            .show_ui(ui, |ui| {
                for (d, _) in &self.dims {
                    if ui.selectable_label(*d == self.dimension, world::pretty_dimension(d)).clicked() && *d != self.dimension {
                        new_dim = Some(d.clone());
                    }
                }
            });
        if let Some(d) = new_dim {
            self.dimension = d;
            self.apply();
        }

        ui.add_space(12.0);
        section(ui, "Real game");
        if self.exact.is_none() {
            let b = egui::Button::new(RichText::new("Start game server").color(TEXT)).min_size(Vec2::new(ui.available_width(), 28.0));
            if ui.add(b).on_hover_text("Warm up the real game now so Play shows trees and structures right away").clicked() {
                self.server_wanted = true;
            }
        }
        ui.label(
            RichText::new("Play generates the real game around you (trees, structures, mods) only while you're in 3D. Generated areas stay saved and show on the map.")
                .small()
                .color(TEXT_FAINT),
        );
        if self.exact.is_some() || self.exact_error.is_some() {
            ui.add_space(4.0);
            if let Some(e) = &self.exact_error {
                ui.label(RichText::new(e).small().color(theme::ERR));
            } else if let Some(b) = &self.exact {
                let st = b.status.lock().clone();
                ui.horizontal(|ui| {
                    let glyph = if st.failed.is_some() {
                        icon::WARNING
                    } else if st.ready {
                        icon::CHECK_CIRCLE
                    } else {
                        spinner(self.started)
                    };
                    ui.label(RichText::new(glyph).font(theme::icons(13.0)).color(TEXT_DIM));
                    ui.label(RichText::new(&st.line).font(theme::mono(11.0)).color(TEXT_DIM));
                });
                if let Some(f) = &st.failed {
                    ui.label(RichText::new(f).small().color(theme::ERR));
                }
                if let Some(f) = &st.fallback {
                    ui.label(RichText::new(format!("Mods could not be loaded: {f}")).small().color(theme::WARN));
                }
                if !st.excluded.is_empty() {
                    ui.label(RichText::new(format!("{} client-only mods skipped", st.excluded.len())).small().color(TEXT_FAINT))
                        .on_hover_text(st.excluded.join(", "));
                }
            }
        }

        ui.add_space(12.0);
        section(ui, "Map");
        let s = segmented(ui, "style", self.opts.style as usize, &[("Biomes", ""), ("Terrain", ""), ("Mono", "")]);
        self.opts.style = [MapStyle::Biomes, MapStyle::Terrain, MapStyle::Mono][s];
        ui.add_space(4.0);
        toggle_row(ui, "Chunk grid", &mut self.opts.chunk_grid);
        toggle_row(ui, "Region grid", &mut self.opts.region_grid);
        toggle_row(ui, "Contour lines", &mut self.opts.contours);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Relief").color(TEXT_DIM));
            ui.add(egui::Slider::new(&mut self.opts.relief, 0.0..=3.0).show_value(false));
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("3D distance").color(TEXT_DIM));
            ui.add(egui::Slider::new(&mut self.radius, 6..=40).suffix(" ch"));
        });

        // Bottom: hover + status.
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(4.0);
            if self.update.ui(ui) {
                self.snapshot_settings();
                self.settings.save();
                self.update.install();
            }
            let busy = self.tiles.busy();
            let (glyph, status) = if let Some((l, _)) = &self.loading {
                (spinner(self.started), format!("{l}…"))
            } else if busy > 0 {
                (spinner(self.started), format!("generating · {busy} queued"))
            } else {
                (icon::CHECK, format!("ready · {:.0} ms/tile", self.tiles.last_tile_ms))
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(glyph).font(theme::icons(12.0)).color(TEXT_FAINT));
                ui.label(RichText::new(status).font(theme::mono(11.0)).color(TEXT_FAINT));
            });
            if let Some(w) = &self.world {
                let v = w.pack.version().map(|v| v.id.clone()).unwrap_or_default();
                ui.label(RichText::new(format!("{v} · {:?} · seed {}", w.generator.info().dialect, w.spec.seed)).font(theme::mono(11.0)).color(TEXT_FAINT));
            }
            ui.add_space(6.0);
            if let Some(h) = &self.hover {
                Frame::new().fill(RAISED).corner_radius(8).stroke(Stroke::new(1.0, BORDER)).inner_margin(10).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(colors::pretty_biome(biome::name(h.biome))).font(theme::bold(14.0)).color(TEXT));
                    ui.label(RichText::new(format!("X {}   Z {}", h.block.0, h.block.1)).font(theme::mono(12.0)).color(TEXT_DIM));
                    ui.label(RichText::new(format!("≈ Y {:.0}   chunk {} {}", h.height, h.block.0 >> 4, h.block.1 >> 4)).font(theme::mono(12.0)).color(TEXT_FAINT));
                });
            }
        });
    }

    fn map_panel(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let (rect, resp) = map_view::allocate(ui);
        let animating = self.cam.input(ui, &resp, rect);
        if resp.double_clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let w = self.cam.screen_to_world(rect, ui.ctx().pixels_per_point(), p);
                self.cam.center = w;
                self.cam.target_zoom = (self.cam.target_zoom + 1.0).min(map_view::MAX_ZOOM);
            }
        }
        let ppp = ui.ctx().pixels_per_point();
        let sea = self.world.as_ref().map(|w| w.generator.info().sea_level as f32).unwrap_or(63.0);
        let hover_pos = resp.hover_pos();
        let mut hover_block = None;
        if let Some(rs) = frame.wgpu_render_state() {
            let mut r = rs.renderer.write();
            if let Some(map) = r.callback_resources.get_mut::<MapRenderer>() {
                let f = map_view::plan_frame(&self.cam, rect, ppp, &self.opts, &self.tiles, map, sea, hover_pos);
                map.prepare(&rs.device, &rs.queue, &f.gpu, &f.tiles);
                hover_block = f.hover_block;
            }
        }
        ui.painter().add(egui::Shape::Callback(mcap_render::egui_wgpu::Callback::new_paint_callback(rect, MapPaint)));
        map_view::draw_overlays(ui, &self.cam, rect);
        self.update_hover(hover_block);
        if self.world.is_none() {
            if let Some((l, _)) = &self.loading {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, format!("{l}…"), theme::mono(13.0), TEXT_DIM);
            }
        }
        if let Some(e) = self.error.clone() {
            let (title, body) = friendly_error(&e);
            egui::Area::new(egui::Id::new("error-card")).anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO).show(ui.ctx(), |ui| {
                Frame::new().fill(PANEL).corner_radius(10).stroke(Stroke::new(1.0, BORDER)).inner_margin(16).show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.label(RichText::new(title).font(theme::bold(15.0)).color(TEXT));
                    ui.add_space(4.0);
                    ui.label(RichText::new(body).color(TEXT_DIM));
                    ui.add_space(6.0);
                    ui.label(RichText::new("Details").small().color(TEXT_FAINT)).on_hover_text(e.clone());
                });
            });
        }

        // Floating controls: go-to (top right).
        egui::Area::new(egui::Id::new("goto")).fixed_pos(rect.right_top() + Vec2::new(-276.0, 14.0)).show(ui.ctx(), |ui| {
            Frame::new().fill(PANEL).corner_radius(8).stroke(Stroke::new(1.0, BORDER)).inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icon::CROSSHAIR).font(theme::icons(15.0)).color(TEXT_DIM));
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.goto_text)
                            .font(theme::mono(12.0))
                            .hint_text("x z  — go to")
                            .desired_width(150.0)
                            .frame(Frame::NONE),
                    );
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        let nums: Vec<f64> =
                            self.goto_text.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|s| s.trim().parse().ok()).collect();
                        if nums.len() >= 2 {
                            self.cam.center = DVec2::new(nums[0], nums[nums.len() - 1]);
                        }
                    }
                    if icon_button(ui, icon::MAGNIFYING_GLASS_MINUS, "Zoom out").clicked() {
                        self.cam.target_zoom = (self.cam.target_zoom - 1.0).max(map_view::MIN_ZOOM);
                    }
                    if icon_button(ui, icon::MAGNIFYING_GLASS_PLUS, "Zoom in").clicked() {
                        self.cam.target_zoom = (self.cam.target_zoom + 1.0).min(map_view::MAX_ZOOM);
                    }
                });
            });
        });

        // Play button (bottom right).
        let can_play = self.world.is_some();
        let size = Vec2::new(148.0, 46.0);
        let prect = egui::Rect::from_min_size(rect.right_bottom() - size - Vec2::new(22.0, 22.0), size);
        let presp = ui.interact(prect, ui.scope_id().with("play"), Sense::click());
        let t = ui.ctx().animate_bool_with_time(presp.id, presp.hovered() && can_play, 0.12);
        let p = ui.painter();
        let fill = if can_play { Color32::from_gray((236.0 + 19.0 * t) as u8) } else { Color32::from_gray(70) };
        p.rect_filled(prect.expand(2.0 * t), 11.0, fill);
        p.text(prect.center() - Vec2::new(14.0, 0.0), egui::Align2::RIGHT_CENTER, icon::PLAY, theme::icons(17.0), ACCENT_TEXT);
        p.text(prect.center() - Vec2::new(6.0, 0.0), egui::Align2::LEFT_CENTER, "Play", theme::bold(15.0), ACCENT_TEXT);
        let key_play = !ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(egui::Key::P));
        if (presp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Fly through this spot in 3D (P) · Esc to return").clicked() || key_play) && can_play {
            self.enter_play();
        }

        if animating || self.tiles.busy() > 0 || self.loading.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn play_panel(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        let Some(play) = &mut self.play else { return };
        if let Some(b) = &self.exact {
            play.attach_exact(b.clone());
        }
        if !play.update(&ctx) {
            if let Some((x, z)) = play.exit_to {
                self.cam.center = DVec2::new(x, z);
            }
            if let Some(rs) = frame.wgpu_render_state() {
                if let Some(w) = rs.renderer.write().callback_resources.get_mut::<WorldRenderer>() {
                    w.clear_chunks();
                }
            }
            if let Some(b) = &self.exact {
                b.stop_generating();
            }
            self.play = None;
            return;
        }
        let mut stats = Default::default();
        if let Some(rs) = frame.wgpu_render_state() {
            let mut r = rs.renderer.write();
            if let Some(wr) = r.callback_resources.get_mut::<WorldRenderer>() {
                play.stream(wr, &rs.device, &rs.queue);
                if let Some(w) = &self.world {
                    for (asset_layer, slot) in w.looks.resident.take_pending() {
                        wr.write_block_texture(&rs.queue, slot, &w.looks.layer_mips(asset_layer));
                    }
                }
                let ppp = ctx.pixels_per_point();
                let size = ((rect.width() * ppp) as u32, (rect.height() * ppp) as u32);
                wr.prepare_frame(&rs.device, &rs.queue, size, &play.cam, &play.scene());
                stats = wr.stats;
            }
        }
        let biome_name = self
            .world
            .as_ref()
            .map(|w| {
                let p = play.cam.pos;
                colors::pretty_biome(biome::name(w.generator.biome_at_quart((p.x.floor() as i32) >> 2, (p.y.floor() as i32) >> 2, (p.z.floor() as i32) >> 2)))
            })
            .unwrap_or_default();
        let line = match &self.exact {
            Some(b) => {
                let st = b.status.lock();
                if st.ready { format!("{biome_name}  ·  real world: {}", st.line) } else { format!("{biome_name}  ·  {}", st.line) }
            }
            None => biome_name,
        };
        play.ui(ui, rect, stats, &line);
        ctx.request_repaint();
    }
}

impl App {
    fn snapshot_settings(&mut self) {
        let s = &mut self.settings;
        s.target = self.targets.get(self.selected).map(|t| t.id.clone()).unwrap_or_default();
        s.seed = self.seed_text.clone();
        s.center = [self.cam.center.x, self.cam.center.y];
        s.zoom = self.cam.target_zoom;
        s.style = self.opts.style as u32;
        s.exact = self.opts.exact;
        s.dimension = self.dimension.clone();
        s.chunk_grid = self.opts.chunk_grid;
        s.region_grid = self.opts.region_grid;
        s.contours = self.opts.contours;
        s.relief = self.opts.relief;
        s.radius = self.radius;
    }
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.snapshot_settings();
        self.settings.save();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.last_save.elapsed().as_secs() >= 20 {
            self.snapshot_settings();
            self.settings.save();
            self.last_save = Instant::now();
        }
        self.poll_loading();
        self.ensure_exact();
        if let Some(b) = self.exact.clone() {
            b.pump();
            let fresh = b.take_ingested();
            if !fresh.is_empty() {
                self.tiles.exact_chunks_arrived(&fresh);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        self.eula_dialog(ui.ctx());
        if let Some(ti) = self.selected_tester() {
            let mut t = self.testers[ti].clone();
            let out = self.tester_ui.window(ui.ctx(), &mut t);
            // Background installs bumped the revision on disk; re-read it.
            let fresh = if out.changed { crate::tester::list().into_iter().find(|x| x.id() == t.id()).unwrap_or(t) } else { t };
            let id = fresh.id();
            let changed = out.changed || fresh.meta.revision != self.testers[ti].meta.revision;
            self.testers[ti] = fresh;
            if changed {
                self.refresh_tester(&id);
            }
        }
        self.upload_tiles(frame);
        if self.play.is_some() {
            egui::CentralPanel::default().frame(Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| self.play_panel(ui, frame));
            return;
        }
        egui::Panel::left("side")
            .exact_size(296.0)
            .resizable(false)
            .frame(Frame::new().fill(PANEL).inner_margin(Margin::same(16)).stroke(Stroke::new(1.0, BORDER)))
            .show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().frame(Frame::NONE.fill(theme::BG)).show(ui, |ui| self.map_panel(ui, frame));
    }
}

// ------------------------------------------------------------------------------- widgets

fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title.to_uppercase()).font(theme::bold(10.5)).color(TEXT_FAINT).extra_letter_spacing(1.2));
    ui.add_space(2.0);
}

fn profile_row(ui: &mut egui::Ui, selected: bool, name: &str, detail: &str) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 44.0), Sense::click());
    let p = ui.painter();
    let bg = if selected {
        Color32::from_rgb(0x24, 0x26, 0x2B)
    } else if resp.hovered() {
        Color32::from_rgb(0x1C, 0x1D, 0x21)
    } else {
        Color32::TRANSPARENT
    };
    p.rect_filled(rect, 7.0, bg);
    if selected {
        p.rect_filled(egui::Rect::from_min_size(rect.left_top() + Vec2::new(0.0, 10.0), Vec2::new(2.5, 24.0)), 2.0, ACCENT);
    }
    p.text(rect.left_top() + Vec2::new(12.0, 8.0), egui::Align2::LEFT_TOP, name, theme::bold(13.0), TEXT);
    p.text(rect.left_top() + Vec2::new(12.0, 26.0), egui::Align2::LEFT_TOP, detail, theme::mono(10.5), TEXT_DIM);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn icon_button(ui: &mut egui::Ui, glyph: &str, tip: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(glyph).font(theme::icons(16.0)).color(TEXT)).frame(false).min_size(Vec2::new(24.0, 24.0)))
        .on_hover_text(tip)
}

fn segmented(ui: &mut egui::Ui, id: &str, current: usize, items: &[(&str, &str)]) -> usize {
    let mut out = current;
    let w = ui.available_width();
    let h = 30.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(rect, 7.0, theme::BG);
    p.rect_stroke(rect, 7.0, Stroke::new(1.0, BORDER), egui::StrokeKind::Inside);
    let seg = w / items.len() as f32;
    for (i, (label, tip)) in items.iter().enumerate() {
        let r = egui::Rect::from_min_size(rect.min + Vec2::new(seg * i as f32, 0.0), Vec2::new(seg, h)).shrink(3.0);
        let resp = ui.interact(r, ui.id().with((id, i)), Sense::click());
        let resp = if tip.is_empty() { resp } else { resp.on_hover_text(*tip) };
        if resp.clicked() {
            out = i;
        }
        let sel = i == out;
        if sel {
            p.rect_filled(r, 5.0, Color32::from_rgb(0x2C, 0x2E, 0x34));
        } else if resp.hovered() {
            p.rect_filled(r, 5.0, Color32::from_rgb(0x1E, 0x20, 0x24));
        }
        p.text(r.center(), egui::Align2::CENTER_CENTER, *label, if sel { theme::bold(12.5) } else { egui::FontId::proportional(12.5) }, if sel { TEXT } else { TEXT_DIM });
    }
    out
}

fn toggle_row(ui: &mut egui::Ui, label: &str, v: &mut bool) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(TEXT_DIM));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(30.0, 16.0), Sense::click());
            if resp.clicked() {
                *v = !*v;
            }
            let t = ui.ctx().animate_bool_responsive(resp.id, *v);
            let p = ui.painter();
            p.rect_filled(rect, 8.0, Color32::from_gray((0x2A as f32 + t * (0xE6 - 0x2A) as f32) as u8));
            let x = egui::lerp(rect.left() + 8.0..=rect.right() - 8.0, t);
            p.circle_filled(egui::pos2(x, rect.center().y), 6.0, if *v { ACCENT_TEXT } else { TEXT_DIM });
        });
    });
}

fn spinner(start: Instant) -> &'static str {
    const F: [&str; 4] = [icon::CIRCLE_NOTCH, icon::CIRCLE_NOTCH, icon::SPINNER, icon::SPINNER];
    F[(start.elapsed().as_millis() / 150 % 4) as usize]
}

fn random_seed() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1) as u64;
    let mut x = n ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^= x >> 33;
    x as i64
}

/// Turn internal errors into something a user can act on.
fn friendly_error(e: &str) -> (String, String) {
    if e.contains("v26 world generation not implemented") {
        return (
            "Minecraft 26.x isn't supported natively yet".into(),
            "Native generation for 26.x versions is coming in an update (MCAP updates itself). 1.21.x profiles work now.".into(),
        );
    }
    if let Some(i) = e.find("unsupported density function type ") {
        let t = e[i + 34..].split_whitespace().next().unwrap_or("").to_string();
        let m = t.split(':').next().unwrap_or("a mod").to_string();
        return (
            format!("This profile uses custom terrain from {m}"),
            format!("The mod adds terrain code ({t}) that MCAP can't generate natively yet. Try another profile or world; support is being added."),
        );
    }
    if e.contains("client jar") {
        return ("Couldn't get the Minecraft game files".into(), "MCAP needs the version's client jar (downloaded from Mojang if not installed). Check your internet connection.".into());
    }
    let short: String = e.chars().take(220).collect();
    ("Couldn't load this world".into(), short)
}
