//! MCAP renderer: wgpu pipelines for the 2D tile map and the 3D voxel world.
//!
//! Both renderers live inside egui-wgpu's `CallbackResources` so they share the UI's device
//! and queue. Uploads happen from the app's update loop (via `RenderState`), drawing happens
//! in paint callbacks — the map draws straight into the UI pass, the 3D world renders into its
//! own MSAA + depth target in `prepare` and is composited in `paint`.

pub use egui_wgpu;
pub use egui_wgpu::wgpu;

pub mod map;
pub mod world;

/// Convert an sRGB-encoded colour to the gamma-space float the UI target expects.
pub fn rgb(c: [u8; 3]) -> [f32; 3] {
    [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]
}
