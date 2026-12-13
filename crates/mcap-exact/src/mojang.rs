//! Mojang piston-meta: version manifest, version JSON, vanilla server jar.

use crate::net;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Clone, Debug)]
pub struct VersionInfo {
    pub id: String,
    pub java_major: u32,
    pub server_url: String,
    pub server_sha1: String,
}

fn meta_dir(cache: &Path) -> PathBuf {
    cache.join("meta").join("mojang")
}

/// Version JSON for `version`, cached on disk so warm starts work offline.
pub fn version_info(cache: &Path, version: &str) -> Result<VersionInfo> {
    let dir = meta_dir(cache);
    std::fs::create_dir_all(&dir)?;
    let vpath = dir.join(format!("{version}.json"));
    let json: Value = match std::fs::read(&vpath).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(v) => v,
        None => {
            let man: Value = net::get_json(MANIFEST)?;
            let url = man["versions"]
                .as_array()
                .and_then(|a| a.iter().find(|v| v["id"].as_str() == Some(version)))
                .and_then(|v| v["url"].as_str())
                .with_context(|| format!("Minecraft version {version} not found in Mojang manifest"))?
                .to_string();
            let v: Value = net::get_json(&url)?;
            std::fs::write(&vpath, serde_json::to_vec(&v)?)?;
            v
        }
    };
    let server = &json["downloads"]["server"];
    let server_url = server["url"].as_str().with_context(|| format!("{version} has no dedicated server download"))?;
    Ok(VersionInfo {
        id: version.to_string(),
        java_major: json["javaVersion"]["majorVersion"].as_u64().unwrap_or(8) as u32,
        server_url: server_url.to_string(),
        server_sha1: server["sha1"].as_str().unwrap_or("").to_string(),
    })
}

/// Download (once) the vanilla server jar for `v` into `<cache>/installs/<ver>/server.jar`.
pub fn server_jar(cache: &Path, v: &VersionInfo, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<PathBuf> {
    let p = cache.join("installs").join(&v.id).join("server.jar");
    if p.exists() {
        return Ok(p);
    }
    let h = if v.server_sha1.is_empty() { net::Hash::None } else { net::Hash::Sha1(&v.server_sha1) };
    net::download(&v.server_url, &p, h, progress)?;
    Ok(p)
}

/// Parse a release id like `1.21.1` / `26.4` into a comparable triple. Snapshots return None.
pub fn parse_release(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.split(['-', '+', ' ']).next()?;
    let mut it = core.split('.');
    let a = it.next()?.parse().ok()?;
    let b = it.next().map(|s| s.parse().ok()).unwrap_or(Some(0))?;
    let c = it.next().map(|s| s.parse().ok()).unwrap_or(Some(0))?;
    Some((a, b, c))
}

/// True when `v` is at least `min`. Unparseable ids (snapshots) are treated as new.
pub fn at_least(v: &str, min: (u32, u32, u32)) -> bool {
    parse_release(v).map(|p| p >= min).unwrap_or(true)
}

/// Data pack format from the server jar's embedded `version.json` (bundler root or classic jar).
pub fn data_pack_format(server_jar: &Path) -> Option<u32> {
    let f = std::fs::File::open(server_jar).ok()?;
    let mut z = zip::ZipArchive::new(f).ok()?;
    let mut s = String::new();
    {
        use std::io::Read;
        let mut e = z.by_name("version.json").ok()?;
        e.read_to_string(&mut s).ok()?;
    }
    let v: Value = serde_json::from_str(&s).ok()?;
    let pv = &v["pack_version"];
    pv["data"].as_u64().or_else(|| pv["data_major"].as_u64()).or_else(|| pv.as_u64()).map(|x| x as u32)
}

pub fn ensure_known(v: &str) -> Result<()> {
    if v.trim().is_empty() {
        bail!("empty Minecraft version");
    }
    Ok(())
}
