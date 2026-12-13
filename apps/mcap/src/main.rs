#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! MCAP — instant Minecraft seed maps and 3D fly-throughs for your real launcher profiles.

mod app;
mod profiles_glue;
mod colors;
mod update;
mod exact;
mod looks;
mod map_view;
mod mesher;
mod settings;
mod store;
mod summary;
mod tester;
mod tester_ui;
mod theme;
mod tiles;
mod world;
mod world_view;

use eframe::egui;
use mcap_render::egui_wgpu;
use std::sync::Arc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> eframe::Result<()> {
    // `MCAP.exe --uninstall` (registered UninstallString) and post-update cleanup.
    if let Some(code) = mcap_update::handle_cli() {
        std::process::exit(code);
    }
    let _ = mcap_update::cleanup_old();
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.power_preference = mcap_render::wgpu::PowerPreference::HighPerformance;
    setup.device_descriptor = Arc::new(|adapter| {
        let a = adapter.limits();
        mcap_render::wgpu::DeviceDescriptor {
            label: Some("mcap"),
            required_limits: mcap_render::wgpu::Limits {
                max_texture_dimension_2d: a.max_texture_dimension_2d.min(16384),
                max_texture_array_layers: a.max_texture_array_layers.min(2048),
                ..mcap_render::wgpu::Limits::default()
            },
            ..Default::default()
        }
    });
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_title("MCAP")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 600.0])
            .with_icon(app::icon()),
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native("MCAP", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}
