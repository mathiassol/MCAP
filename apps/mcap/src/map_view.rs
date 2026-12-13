//! Interactive 2D map: camera, input, tile scheduling and drawing.

use crate::theme;
use crate::tiles::{MAX_LOD, Quality, TileKey, TileManager};
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use glam::DVec2;
use mcap_render::map::{MAPFLAG_CHUNK_GRID, MAPFLAG_CONTOURS, MAPFLAG_REGION_GRID, MapRenderer, MapStyle, MapView as GpuView, TILE, TileInstance};
use std::time::Instant;

pub struct MapCamera {
    /// World block coords (x, z) at the view centre.
    pub center: DVec2,
    /// log2(physical pixels per block).
    pub zoom: f64,
    pub target_zoom: f64,
    zoom_anchor: Option<(Pos2, DVec2)>,
    velocity: DVec2,
    last_frame: Instant,
}

impl Default for MapCamera {
    fn default() -> Self {
        MapCamera {
            center: DVec2::ZERO,
            zoom: -2.0,
            target_zoom: -2.0,
            zoom_anchor: None,
            velocity: DVec2::ZERO,
            last_frame: Instant::now(),
        }
    }
}

pub struct MapOptions {
    pub style: MapStyle,
    pub quality: Quality,
    pub chunk_grid: bool,
    pub region_grid: bool,
    pub contours: bool,
    pub relief: f32,
}

pub struct MapFrame {
    pub hover_block: Option<(i64, i64)>,
    pub lod: u8,
    pub px_per_block: f64,
    pub tiles: Vec<TileInstance>,
    pub gpu: GpuView,
    pub rect: Rect,
}

pub const MIN_ZOOM: f64 = -11.0;
pub const MAX_ZOOM: f64 = 5.0;

impl MapCamera {
    pub fn px_per_block(&self) -> f64 {
        self.zoom.exp2()
    }

    pub fn world_to_screen(&self, rect: Rect, ppp: f32, p: DVec2) -> Pos2 {
        let ppb = self.px_per_block() / ppp as f64;
        let c = rect.center();
        Pos2::new(c.x + ((p.x - self.center.x) * ppb) as f32, c.y + ((p.y - self.center.y) * ppb) as f32)
    }

    pub fn screen_to_world(&self, rect: Rect, ppp: f32, s: Pos2) -> DVec2 {
        let ppb = self.px_per_block() / ppp as f64;
        let c = rect.center();
        DVec2::new(self.center.x + (s.x - c.x) as f64 / ppb, self.center.y + (s.y - c.y) as f64 / ppb)
    }

    /// Handle input for the map rect. Returns true if the view is animating.
    pub fn input(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: Rect) -> bool {
        let ppp = ui.ctx().pixels_per_point();
        let dt = self.last_frame.elapsed().as_secs_f64().min(0.05);
        self.last_frame = Instant::now();
        let ppb_pts = self.px_per_block() / ppp as f64;

        if resp.dragged_by(egui::PointerButton::Primary) || resp.dragged_by(egui::PointerButton::Middle) {
            let d = resp.drag_delta();
            self.center -= DVec2::new(d.x as f64, d.y as f64) / ppb_pts;
            if dt > 0.0 {
                let v = -DVec2::new(d.x as f64, d.y as f64) / ppb_pts / dt.max(1.0 / 240.0);
                self.velocity = self.velocity * 0.4 + v * 0.6;
            }
        } else if resp.drag_stopped() {
            // keep velocity for inertia
        } else {
            self.center += self.velocity * dt;
            self.velocity *= (-dt * 7.0).exp();
            if self.velocity.length() * ppb_pts < 2.0 {
                self.velocity = DVec2::ZERO;
            }
        }

        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y + i.zoom_delta().ln() * 220.0);
            if scroll != 0.0 {
                self.target_zoom = (self.target_zoom + scroll as f64 * 0.0045).clamp(MIN_ZOOM, MAX_ZOOM);
                if let Some(p) = resp.hover_pos() {
                    self.zoom_anchor = Some((p, self.screen_to_world(rect, ppp, p)));
                }
            }
        }
        ui.input(|i| {
            let step = 0.5;
            if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                self.target_zoom = (self.target_zoom + step).min(MAX_ZOOM);
                self.zoom_anchor = None;
            }
            if i.key_pressed(egui::Key::Minus) {
                self.target_zoom = (self.target_zoom - step).max(MIN_ZOOM);
                self.zoom_anchor = None;
            }
        });

        let diff = self.target_zoom - self.zoom;
        let animating = diff.abs() > 1e-3 || self.velocity != DVec2::ZERO;
        if diff.abs() > 1e-4 {
            self.zoom += diff * (1.0 - (-dt * 16.0).exp());
            if diff.abs() < 1e-3 {
                self.zoom = self.target_zoom;
            }
            if let Some((sp, wp)) = self.zoom_anchor {
                // Keep the world point under the cursor fixed.
                let ppb = self.px_per_block() / ppp as f64;
                let c = rect.center();
                self.center = DVec2::new(wp.x - (sp.x - c.x) as f64 / ppb, wp.y - (sp.y - c.y) as f64 / ppb);
            }
        } else {
            self.zoom_anchor = None;
        }
        animating
    }
}

/// Lay out tiles for this frame and queue generation requests.
pub fn plan_frame(
    cam: &MapCamera,
    rect: Rect,
    ppp: f32,
    opts: &MapOptions,
    tiles: &TileManager,
    renderer: &mut MapRenderer,
    sea_level: f32,
    hover: Option<Pos2>,
) -> MapFrame {
    let ppb = cam.px_per_block();
    let vw = rect.width() as f64 * ppp as f64;
    let vh = rect.height() as f64 * ppp as f64;
    let bpp = 1.0 / ppb;
    let lod = (bpp.log2().floor().max(0.0) as u8).min(MAX_LOD);

    let half_w = vw / 2.0 / ppb;
    let half_h = vh / 2.0 / ppb;
    let (wx0, wx1) = (cam.center.x - half_w, cam.center.x + half_w);
    let (wz0, wz1) = (cam.center.y - half_h, cam.center.y + half_h);

    let mut wanted: Vec<(TileKey, Quality, f32)> = Vec::new();
    let mut draw_keys: Vec<TileKey> = Vec::new();
    let tile_range = |l: u8, margin: i64| {
        let span = (TILE as i64) << l;
        let tx0 = (wx0.floor() as i64).div_euclid(span) - margin;
        let tx1 = (wx1.floor() as i64).div_euclid(span) + margin;
        let tz0 = (wz0.floor() as i64).div_euclid(span) - margin;
        let tz1 = (wz1.floor() as i64).div_euclid(span) + margin;
        (tx0, tx1, tz0, tz1, span)
    };
    let center_dist = |k: TileKey, span: i64| {
        let cx = (k.tx as f64 + 0.5) * span as f64;
        let cz = (k.tz as f64 + 0.5) * span as f64;
        (((cx - cam.center.x) / (half_w.max(1.0))).powi(2) + ((cz - cam.center.y) / (half_h.max(1.0))).powi(2)).sqrt() as f32
    };

    // Overview levels first so the screen fills instantly, then the target level.
    for (rank, l) in [(lod + 3).min(MAX_LOD), (lod + 1).min(MAX_LOD), lod].into_iter().enumerate() {
        let margin = if l == lod { 1 } else { 0 };
        let (tx0, tx1, tz0, tz1, span) = tile_range(l, margin);
        if (tx1 - tx0 + 1) * (tz1 - tz0 + 1) > 600 {
            continue;
        }
        for tz in tz0..=tz1 {
            for tx in tx0..=tx1 {
                let k = TileKey { lod: l, tx: tx as i32, tz: tz as i32 };
                let d = center_dist(k, span);
                if l == lod {
                    wanted.push((k, Quality::Sketch, d));
                }
                wanted.push((k, Quality::Biomes, rank as f32 * 10.0 + 5.0 + d));
                if l == lod && opts.quality >= Quality::Terrain && l <= Quality::Terrain.max_lod() {
                    wanted.push((k, Quality::Terrain, 40.0 + d));
                }
                if l == lod && opts.quality == Quality::Exact && l <= Quality::Exact.max_lod() {
                    wanted.push((k, Quality::Exact, 60.0 + d));
                }
            }
        }
    }
    tiles.request(&wanted);

    // Draw: for each target tile use the finest available ancestor.
    let (tx0, tx1, tz0, tz1, _) = tile_range(lod, 0);
    let mut seen = std::collections::HashSet::new();
    for tz in tz0..=tz1 {
        for tx in tx0..=tx1 {
            let mut k = TileKey { lod, tx: tx as i32, tz: tz as i32 };
            loop {
                if renderer.has(k.pack()) {
                    if seen.insert(k) {
                        draw_keys.push(k);
                    }
                    break;
                }
                if k.lod >= MAX_LOD {
                    break;
                }
                k = k.parent();
            }
        }
    }
    draw_keys.sort_by(|a, b| b.lod.cmp(&a.lod));
    let mut instances = Vec::with_capacity(draw_keys.len());
    for k in draw_keys {
        let Some(layer) = renderer.touch(k.pack()) else { continue };
        let (ox, oz) = k.origin();
        let span = k.span() as f64;
        let x0 = ((ox as f64 - cam.center.x) * ppb + vw / 2.0) as f32;
        let y0 = ((oz as f64 - cam.center.y) * ppb + vh / 2.0) as f32;
        let x1 = x0 + (span * ppb) as f32;
        let y1 = y0 + (span * ppb) as f32;
        instances.push(TileInstance {
            rect: [x0, y0, x1, y1],
            origin_mod: [ox.rem_euclid(512) as f32, oz.rem_euclid(512) as f32],
            spacing: k.spacing() as f32,
            layer,
        });
    }

    let mut flags = 0;
    if opts.chunk_grid {
        flags |= MAPFLAG_CHUNK_GRID;
    }
    if opts.region_grid {
        flags |= MAPFLAG_REGION_GRID;
    }
    if opts.contours {
        flags |= MAPFLAG_CONTOURS;
    }
    let bg = theme::BG;
    let hover_block = hover.map(|p| {
        let w = cam.screen_to_world(rect, ppp, p);
        (w.x.floor() as i64, w.y.floor() as i64)
    });
    MapFrame {
        hover_block,
        lod,
        px_per_block: ppb,
        tiles: instances,
        gpu: GpuView {
            viewport_px: [vw as f32, vh as f32],
            px_per_block: ppb as f32,
            style: opts.style,
            sea_level,
            relief: opts.relief,
            flags,
            min_h: -40.0,
            max_h: 220.0,
            background: [bg.r() as f32 / 255.0, bg.g() as f32 / 255.0, bg.b() as f32 / 255.0, 1.0],
        },
        rect,
    }
}

/// Overlays drawn with egui on top of the map: origin marker, scale bar, play target.
pub fn draw_overlays(ui: &egui::Ui, cam: &MapCamera, rect: Rect) {
    let p = ui.painter_at(rect);
    let ppp = ui.ctx().pixels_per_point();
    // Origin marker.
    let o = cam.world_to_screen(rect, ppp, DVec2::ZERO);
    if rect.expand(10.0).contains(o) {
        p.circle_stroke(o, 5.0, Stroke::new(1.5, Color32::from_white_alpha(200)));
        p.circle_filled(o, 1.5, Color32::WHITE);
    }
    // Centre reticle (where Play will spawn).
    let c = rect.center();
    let s = Stroke::new(1.0, Color32::from_white_alpha(140));
    p.line_segment([c - Vec2::new(9.0, 0.0), c - Vec2::new(3.0, 0.0)], s);
    p.line_segment([c + Vec2::new(3.0, 0.0), c + Vec2::new(9.0, 0.0)], s);
    p.line_segment([c - Vec2::new(0.0, 9.0), c - Vec2::new(0.0, 3.0)], s);
    p.line_segment([c + Vec2::new(0.0, 3.0), c + Vec2::new(0.0, 9.0)], s);

    // Scale bar.
    let ppb_pts = cam.px_per_block() / ppp as f64;
    let target_pts = 110.0;
    let raw = target_pts / ppb_pts;
    let mag = 10f64.powf(raw.log10().floor());
    let nice = [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * mag).find(|v| *v >= raw * 0.6).unwrap_or(mag);
    let len = (nice * ppb_pts) as f32;
    let base = Pos2::new(rect.left() + 18.0, rect.bottom() - 18.0);
    let st = Stroke::new(1.5, Color32::from_white_alpha(210));
    p.line_segment([base, base + Vec2::new(len, 0.0)], st);
    p.line_segment([base, base - Vec2::new(0.0, 5.0)], st);
    p.line_segment([base + Vec2::new(len, 0.0), base + Vec2::new(len, -5.0)], st);
    let label = if nice >= 1000.0 { format!("{} km", nice / 1000.0) } else { format!("{nice} blocks") };
    p.text(base + Vec2::new(len / 2.0, -8.0), egui::Align2::CENTER_BOTTOM, label, theme::mono(11.0), Color32::from_white_alpha(210));
}

pub fn allocate(ui: &mut egui::Ui) -> (Rect, egui::Response) {
    let rect = ui.available_rect_before_wrap();
    let resp = ui.allocate_rect(rect, Sense::click_and_drag());
    (rect, resp)
}
