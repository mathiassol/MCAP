// Ready-to-copy build script for apps/mcap (MCAP.exe). Embeds assets/icon/mcap.rc:
//   * icon resource id 1 (Explorer, taskbar, shortcuts, "Installed apps"),
//   * application manifest assets/icon/app.manifest (asInvoker, per-monitor-v2 DPI aware,
//     UTF-8 active code page, long paths, common controls v6),
//   * VERSIONINFO filled from the crate version (= [workspace.package] version).
//
// Usage:
//   1. copy this file to apps/mcap/build.rs
//   2. add to apps/mcap/Cargo.toml:
//        [build-dependencies]
//        embed-resource = "3"
//   3. (winit/egui) the window/taskbar icon can then be loaded from the exe itself, e.g.
//        winit::platform::windows::IconExtWindows::from_resource(1, None)
//
// apps/mcap-setup/build.rs uses exactly this recipe with Setup-specific strings.

use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../assets/icon");
    for f in ["mcap.rc", "mcap.ico", "app.manifest"] {
        println!("cargo:rerun-if-changed={}", root.join(f).display());
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let num = |k: &str| std::env::var(k).unwrap();
    let macros = [
        format!("MCAP_VER_MAJOR={}", num("CARGO_PKG_VERSION_MAJOR")),
        format!("MCAP_VER_MINOR={}", num("CARGO_PKG_VERSION_MINOR")),
        format!("MCAP_VER_PATCH={}", num("CARGO_PKG_VERSION_PATCH")),
        format!("MCAP_VER_STR=\"{ver}\""),
        "MCAP_FILE_DESC=\"MCAP\"".to_owned(),
        "MCAP_ORIGINAL_FILENAME=\"MCAP.exe\"".to_owned(),
    ];
    embed_resource::compile(root.join("mcap.rc"), embed_resource::ParamsMacros(&macros))
        .manifest_required()
        .unwrap();
}
