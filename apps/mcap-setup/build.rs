//! Embeds the shared icon, manifest (asInvoker, PMv2 DPI, UTF-8) and version info.
//! Same recipe as assets/icon/build.rs.example, with Setup-specific strings.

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
    let num = |i: usize| std::env::var(["CARGO_PKG_VERSION_MAJOR", "CARGO_PKG_VERSION_MINOR", "CARGO_PKG_VERSION_PATCH"][i]).unwrap();
    let macros = [
        format!("MCAP_VER_MAJOR={}", num(0)),
        format!("MCAP_VER_MINOR={}", num(1)),
        format!("MCAP_VER_PATCH={}", num(2)),
        format!("MCAP_VER_STR=\"{ver}\""),
        "MCAP_FILE_DESC=\"MCAP Setup\"".to_owned(),
        "MCAP_ORIGINAL_FILENAME=\"MCAP-Setup.exe\"".to_owned(),
    ];
    embed_resource::compile(root.join("mcap.rc"), embed_resource::ParamsMacros(&macros))
        .manifest_required()
        .unwrap();
}
