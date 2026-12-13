//! Self-update UI on top of `mcap-update` (GitHub releases).

use crate::theme::{self, ACCENT, ACCENT_TEXT, BORDER, RAISED, TEXT, TEXT_DIM};
use eframe::egui::{self, Frame, RichText, Stroke};
use mcap_update::Release;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Clone)]
enum State {
    Idle,
    Available(Release),
    Downloading(f32),
    Failed(String),
}

pub struct Updater {
    state: Arc<Mutex<State>>,
    ctx: egui::Context,
}

impl Updater {
    pub fn start(ctx: egui::Context) -> Updater {
        let state = Arc::new(Mutex::new(State::Idle));
        if mcap_update::updates_enabled() && std::env::var_os("MCAP_NO_UPDATE_CHECK").is_none() {
            let st = state.clone();
            let c = ctx.clone();
            let _ = mcap_update::check_latest_in_background(crate::VERSION, move |r| {
                if let Ok(Some(rel)) = r {
                    *st.lock() = State::Available(rel);
                    c.request_repaint();
                }
            });
        }
        Updater { state, ctx }
    }

    /// Draws the update card if relevant. Returns true when the user clicked "Update".
    pub fn ui(&self, ui: &mut egui::Ui) -> bool {
        let st = self.state.lock().clone();
        let mut clicked = false;
        match st {
            State::Idle => {}
            State::Available(rel) => {
                card(ui, |ui| {
                    ui.label(RichText::new(format!("MCAP {} is available", rel.version)).font(theme::bold(13.0)).color(TEXT));
                    ui.horizontal(|ui| {
                        let b = egui::Button::new(RichText::new("Update & restart").color(ACCENT_TEXT)).fill(ACCENT);
                        if ui.add(b).clicked() {
                            clicked = true;
                        }
                        ui.hyperlink_to(RichText::new("Notes").color(TEXT_DIM), &rel.html_url);
                    });
                });
            }
            State::Downloading(p) => {
                card(ui, |ui| {
                    ui.label(RichText::new("Downloading update…").color(TEXT));
                    ui.add(egui::ProgressBar::new(p).desired_height(4.0));
                });
                ui.ctx().request_repaint();
            }
            State::Failed(e) => {
                card(ui, |ui| {
                    ui.label(RichText::new("Update failed").color(theme::ERR));
                    ui.label(RichText::new(e).small().color(TEXT_DIM));
                });
            }
        }
        clicked
    }

    /// Download, verify, swap the exe and relaunch (exits the process on success).
    pub fn install(&self) {
        let rel = match &*self.state.lock() {
            State::Available(r) => r.clone(),
            _ => return,
        };
        *self.state.lock() = State::Downloading(0.0);
        let st = self.state.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let st2 = st.clone();
            let c2 = ctx.clone();
            let res = mcap_update::download_and_stage(&rel, move |done, total| {
                if let Some(t) = total.filter(|t| *t > 0) {
                    *st2.lock() = State::Downloading(done as f32 / t as f32);
                    c2.request_repaint();
                }
            });
            match res.and_then(mcap_update::apply_and_restart) {
                Ok(_) => {}
                Err(e) => {
                    *st.lock() = State::Failed(e.to_string());
                    ctx.request_repaint();
                }
            }
        });
    }
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    Frame::new().fill(RAISED).corner_radius(8).stroke(Stroke::new(1.0, BORDER)).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // The sidebar footer is laid out bottom-up; keep card contents top-down.
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), add);
    });
    ui.add_space(6.0);
}
