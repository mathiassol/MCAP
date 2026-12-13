//! World tester UI: tester list/creation in the sidebar and the mods & config window
//! (installed mods, Modrinth browser, config editor).

use crate::tester::{self, Hit, Tester};
use crate::theme::{self, ACCENT, ACCENT_TEXT, BORDER, PANEL, RAISED, TEXT, TEXT_DIM, TEXT_FAINT};
use eframe::egui::{self, Frame, Margin, RichText, Stroke, Vec2};
use parking_lot::Mutex;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Default)]
struct Net {
    searching: bool,
    results: Option<Result<Vec<Hit>, String>>,
    installing: Vec<String>,
    log: Vec<(bool, String)>,
    /// Set by background installs; the app reloads the tester.
    changed: bool,
}

pub struct TesterUi {
    pub open: bool,
    tab: usize,
    query: String,
    worldgen_only: bool,
    datapacks: bool,
    net: Arc<Mutex<Net>>,
    // new tester form
    pub creating: bool,
    new_name: String,
    new_version: String,
    new_loader: usize,
    // config editor
    cfg_path: Option<PathBuf>,
    cfg_json: Option<Value>,
    cfg_text: String,
    cfg_dirty: bool,
    cfg_filter: String,
    searched_once: bool,
}

/// What the app should do after drawing.
#[derive(Default)]
pub struct Outcome {
    /// The tester's files changed: rebuild the world.
    pub changed: bool,
    pub created: Option<Tester>,
}

const LOADERS: [&str; 4] = ["fabric", "neoforge", "forge", "vanilla"];

impl Default for TesterUi {
    fn default() -> Self {
        TesterUi {
            open: false,
            tab: 0,
            query: String::new(),
            worldgen_only: true,
            datapacks: false,
            net: Arc::new(Mutex::new(Net::default())),
            creating: false,
            new_name: "My test world".into(),
            new_version: "1.21.1".into(),
            new_loader: 0,
            cfg_path: None,
            cfg_json: None,
            cfg_text: String::new(),
            cfg_dirty: false,
            cfg_filter: String::new(),
            searched_once: false,
        }
    }
}

impl TesterUi {
    /// Inline "new tester" form in the sidebar.
    pub fn new_form(&mut self, ui: &mut egui::Ui) -> Option<Tester> {
        if !self.creating {
            return None;
        }
        let mut out = None;
        Frame::new().fill(RAISED).corner_radius(8).stroke(Stroke::new(1.0, BORDER)).inner_margin(10).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("New test world").font(theme::bold(13.0)).color(TEXT));
            ui.add(egui::TextEdit::singleline(&mut self.new_name).hint_text("Name").desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Version").color(TEXT_DIM));
                ui.add(egui::TextEdit::singleline(&mut self.new_version).font(theme::mono(12.0)).desired_width(80.0));
                egui::ComboBox::from_id_salt("new-loader").selected_text(LOADERS[self.new_loader]).show_ui(ui, |ui| {
                    for (i, l) in LOADERS.iter().enumerate() {
                        ui.selectable_value(&mut self.new_loader, i, *l);
                    }
                });
            });
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new("Create").color(ACCENT_TEXT)).fill(ACCENT)).clicked() {
                    match Tester::create(&self.new_name, &self.new_version, tester::loader_from(LOADERS[self.new_loader]), None) {
                        Ok(t) => {
                            out = Some(t);
                            self.creating = false;
                            self.open = true;
                            self.tab = 1;
                        }
                        Err(e) => self.net.lock().log.push((false, format!("{e:#}"))),
                    }
                }
                if ui.button("Cancel").clicked() {
                    self.creating = false;
                }
            });
        });
        out
    }

    /// The mods & config window for the selected tester.
    pub fn window(&mut self, ctx: &egui::Context, t: &mut Tester) -> Outcome {
        let mut outcome = Outcome::default();
        {
            let mut n = self.net.lock();
            if std::mem::take(&mut n.changed) {
                outcome.changed = true;
            }
        }
        if !self.open {
            return outcome;
        }
        let mut open = self.open;
        egui::Window::new(RichText::new(format!("{}  ·  {} {}", t.meta.name, t.meta.loader, t.meta.mc_version)).font(theme::bold(14.0)))
            .id(egui::Id::new("tester-window"))
            .open(&mut open)
            .default_size(Vec2::new(760.0, 560.0))
            .min_size(Vec2::new(520.0, 360.0))
            .collapsible(false)
            .frame(Frame::new().fill(PANEL).stroke(Stroke::new(1.0, BORDER)).corner_radius(10).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (i, l) in ["Installed", "Browse Modrinth", "Config"].iter().enumerate() {
                        let sel = self.tab == i;
                        let txt = RichText::new(*l).color(if sel { TEXT } else { TEXT_DIM });
                        if ui.add(egui::Button::new(if sel { txt.strong() } else { txt }).frame(sel)).clicked() {
                            self.tab = i;
                        }
                    }
                });
                ui.separator();
                match self.tab {
                    0 => self.installed(ui, t, &mut outcome),
                    1 => self.browse(ui, t),
                    _ => self.config(ui, t, &mut outcome),
                }
                let n = self.net.lock();
                if let Some((ok, msg)) = n.log.last() {
                    ui.separator();
                    ui.label(RichText::new(msg).small().color(if *ok { theme::OK } else { theme::ERR }));
                }
            });
        self.open = open;
        outcome
    }

    fn installed(&mut self, ui: &mut egui::Ui, t: &mut Tester, out: &mut Outcome) {
        let mods = t.mods();
        let packs = t.datapacks();
        if mods.is_empty() && packs.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No mods yet").font(theme::bold(14.0)).color(TEXT));
                ui.label(RichText::new("Browse Modrinth to add worldgen mods, or import them from a profile.").color(TEXT_DIM));
                if ui.button("Browse Modrinth").clicked() {
                    self.tab = 1;
                }
            });
            return;
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (path, enabled) in mods {
                let name = path.file_name().map(|n| n.to_string_lossy().trim_end_matches(".disabled").to_string()).unwrap_or_default();
                ui.horizontal(|ui| {
                    let mut on = enabled;
                    if ui.checkbox(&mut on, "").changed() {
                        if let Err(e) = t.set_enabled(&path, on) {
                            self.net.lock().log.push((false, format!("{e:#}")));
                        }
                        out.changed = true;
                    }
                    ui.label(RichText::new(&name).font(theme::mono(12.0)).color(if enabled { TEXT } else { TEXT_FAINT }));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Remove").clicked() {
                            let _ = t.remove(&path);
                            out.changed = true;
                        }
                    });
                });
            }
            if !packs.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("DATAPACKS").font(theme::bold(10.5)).color(TEXT_FAINT));
                for p in packs {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(p.file_name().unwrap_or_default().to_string_lossy()).font(theme::mono(12.0)).color(TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                let _ = t.remove(&p);
                                out.changed = true;
                            }
                        });
                    });
                }
            }
        });
    }

    fn start_search(&mut self, t: &Tester) {
        let q = self.query.clone();
        let meta = t.meta.clone();
        let (wg, dp) = (self.worldgen_only, self.datapacks);
        let net = self.net.clone();
        net.lock().searching = true;
        std::thread::spawn(move || {
            let r = tester::search(&q, &meta, wg, dp).map_err(|e| format!("{e:#}"));
            let mut n = net.lock();
            n.results = Some(r);
            n.searching = false;
        });
    }

    fn browse(&mut self, ui: &mut egui::Ui, t: &mut Tester) {
        if !self.searched_once {
            self.searched_once = true;
            self.start_search(t);
        }
        let mut go = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Search Modrinth (empty = most popular)")
                    .desired_width(ui.available_width() - 210.0)
                    .margin(Margin::symmetric(8, 6)),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            go |= ui.checkbox(&mut self.worldgen_only, "Worldgen").changed();
            go |= ui.checkbox(&mut self.datapacks, "Datapacks").changed();
            go |= ui.button("Search").clicked();
        });
        if go {
            self.start_search(t);
        }
        ui.add_space(4.0);
        let (searching, results, installing) = {
            let n = self.net.lock();
            (n.searching, n.results.clone(), n.installing.clone())
        };
        if searching {
            ui.label(RichText::new("Searching…").color(TEXT_DIM));
        }
        let Some(results) = results else { return };
        match results {
            Err(e) => {
                ui.label(RichText::new(format!("Modrinth unavailable: {e}")).color(theme::ERR));
            }
            Ok(hits) => {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    if hits.is_empty() {
                        ui.label(RichText::new("No results for this version and loader.").color(TEXT_DIM));
                    }
                    for h in hits {
                        Frame::new().fill(RAISED).corner_radius(8).inner_margin(10).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width() - 110.0);
                                    ui.label(RichText::new(&h.title).font(theme::bold(13.0)).color(TEXT));
                                    ui.label(RichText::new(&h.description).color(TEXT_DIM));
                                    ui.label(
                                        RichText::new(format!("{} downloads · {}", fmt_count(h.downloads), h.categories.join(", ")))
                                            .small()
                                            .color(TEXT_FAINT),
                                    );
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let have = t.meta.modrinth.contains_key(&h.project_id);
                                    let busy = installing.contains(&h.project_id);
                                    if have {
                                        ui.label(RichText::new("Installed").color(theme::OK));
                                    } else if busy {
                                        ui.label(RichText::new("Installing…").color(TEXT_DIM));
                                    } else if ui.add(egui::Button::new(RichText::new("Install").color(ACCENT_TEXT)).fill(ACCENT)).clicked() {
                                        self.install(t, &h);
                                    }
                                });
                            });
                        });
                        ui.add_space(4.0);
                    }
                });
            }
        }
    }

    fn install(&mut self, t: &Tester, h: &Hit) {
        let net = self.net.clone();
        let mut tt = t.clone();
        let pid = h.project_id.clone();
        let title = h.title.clone();
        let dp = h.project_type == "datapack";
        net.lock().installing.push(pid.clone());
        std::thread::spawn(move || {
            let r = tester::install(&mut tt, &pid, dp);
            let mut n = net.lock();
            n.installing.retain(|p| *p != pid);
            match r {
                Ok(files) => {
                    n.log.push((true, format!("Installed {title}: {}", files.join(", "))));
                    n.changed = true;
                }
                Err(e) => n.log.push((false, format!("{title}: {e:#}"))),
            }
        });
    }

    fn config(&mut self, ui: &mut egui::Ui, t: &mut Tester, out: &mut Outcome) {
        let files = t.config_files();
        ui.columns(2, |cols| {
            let left = &mut cols[0];
            left.add(egui::TextEdit::singleline(&mut self.cfg_filter).hint_text("Filter config files").desired_width(f32::INFINITY));
            egui::ScrollArea::vertical().id_salt("cfg-list").auto_shrink(false).show(left, |ui| {
                let f = self.cfg_filter.to_lowercase();
                for p in files.iter().filter(|p| f.is_empty() || p.to_string_lossy().to_lowercase().contains(&f)) {
                    let rel = p.strip_prefix(t.dir.join("config")).unwrap_or(p).to_string_lossy().to_string();
                    let sel = self.cfg_path.as_ref() == Some(p);
                    if ui.selectable_label(sel, RichText::new(rel).font(theme::mono(11.5))).clicked() && !sel {
                        self.load_cfg(p.clone());
                    }
                }
                if files.is_empty() {
                    ui.label(RichText::new("No config files yet. Mods create them on first run; imported profiles bring theirs.").color(TEXT_DIM));
                }
            });
            let right = &mut cols[1];
            let Some(path) = self.cfg_path.clone() else {
                right.label(RichText::new("Select a config file. Changes apply to the map when saved.").color(TEXT_DIM));
                return;
            };
            right.horizontal(|ui| {
                ui.label(RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).font(theme::bold(13.0)).color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let b = egui::Button::new(RichText::new("Save & apply").color(ACCENT_TEXT)).fill(ACCENT);
                    if ui.add_enabled(self.cfg_dirty, b).clicked() {
                        let text = match &self.cfg_json {
                            Some(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
                            None => self.cfg_text.clone(),
                        };
                        match std::fs::write(&path, text) {
                            Ok(_) => {
                                self.cfg_dirty = false;
                                t.bump();
                                out.changed = true;
                                self.net.lock().log.push((true, format!("Saved {}", path.display())));
                            }
                            Err(e) => self.net.lock().log.push((false, format!("{e}"))),
                        }
                    }
                });
            });
            egui::ScrollArea::vertical().id_salt("cfg-edit").auto_shrink(false).show(right, |ui| {
                if let Some(v) = &mut self.cfg_json {
                    if edit_json(ui, "", v, 0) {
                        self.cfg_dirty = true;
                    }
                } else if ui
                    .add(egui::TextEdit::multiline(&mut self.cfg_text).font(theme::mono(12.0)).code_editor().desired_width(f32::INFINITY))
                    .changed()
                {
                    self.cfg_dirty = true;
                }
            });
        });
    }

    fn load_cfg(&mut self, p: PathBuf) {
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        self.cfg_json = if p.extension().and_then(|x| x.to_str()) == Some("json") { serde_json::from_str(&text).ok() } else { None };
        self.cfg_text = text;
        self.cfg_path = Some(p);
        self.cfg_dirty = false;
    }
}

/// Structured JSON editor: numbers as drag values, booleans as toggles, strings as text.
fn edit_json(ui: &mut egui::Ui, key: &str, v: &mut Value, depth: usize) -> bool {
    let mut changed = false;
    match v {
        Value::Object(map) => {
            let mut body = |ui: &mut egui::Ui| {
                let mut c = false;
                for (k, child) in map.iter_mut() {
                    c |= edit_json(ui, k, child, depth + 1);
                }
                c
            };
            if depth == 0 {
                changed |= body(ui);
            } else {
                changed |= egui::CollapsingHeader::new(RichText::new(pretty(key)).color(TEXT))
                    .id_salt((key, depth, ui.next_auto_id()))
                    .default_open(depth <= 1)
                    .show(ui, body)
                    .body_returned
                    .unwrap_or(false);
            }
        }
        Value::Array(items) => {
            changed |= egui::CollapsingHeader::new(RichText::new(format!("{} ({})", pretty(key), items.len())).color(TEXT))
                .id_salt((key, depth, ui.next_auto_id()))
                .show(ui, |ui| {
                    let mut c = false;
                    for (i, it) in items.iter_mut().enumerate() {
                        c |= edit_json(ui, &format!("#{i}"), it, depth + 1);
                    }
                    c
                })
                .body_returned
                .unwrap_or(false);
        }
        Value::Bool(b) => {
            changed |= ui.checkbox(b, pretty(key)).changed();
        }
        Value::Number(n) => {
            let n = n.clone();
            ui.horizontal(|ui| {
                ui.label(RichText::new(pretty(key)).color(TEXT_DIM));
                if let Some(i) = n.as_i64() {
                    let mut x = i;
                    if ui.add(egui::DragValue::new(&mut x)).changed() {
                        *v = Value::from(x);
                        changed = true;
                    }
                } else {
                    let mut x = n.as_f64().unwrap_or(0.0);
                    if ui.add(egui::DragValue::new(&mut x).speed(0.01).max_decimals(4)).changed() {
                        if let Some(nn) = serde_json::Number::from_f64(x) {
                            *v = Value::Number(nn);
                            changed = true;
                        }
                    }
                }
            });
        }
        Value::String(s) => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(pretty(key)).color(TEXT_DIM));
                changed |= ui.text_edit_singleline(s).changed();
            });
        }
        Value::Null => {
            ui.label(RichText::new(format!("{}: null", pretty(key))).color(TEXT_FAINT));
        }
    }
    changed
}

fn pretty(k: &str) -> String {
    let s = k.replace(['_', '-'], " ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn fmt_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}
