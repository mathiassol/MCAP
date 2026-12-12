//! Locating (or downloading) the unmodified vanilla client jar for a game version.
//!
//! Local candidates are only accepted when their SHA-1 equals Mojang's published client SHA-1
//! (from a local version json or piston-meta), so patched jars (e.g. NeoForge's
//! `libraries/net/minecraft/client/...`) are never used.

use crate::launchers::{curseforge, modrinth, prism, vanilla_launcher};
use crate::util::read_json;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";

#[derive(Default, Serialize, Deserialize)]
struct Index {
    entries: HashMap<String, IndexEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct IndexEntry {
    path: PathBuf,
    size: u64,
    mtime: i64,
    sha1: String,
}

fn stat(p: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), crate::util::mtime_ms(p).unwrap_or(0)))
}

pub fn sha1_file(p: &Path) -> Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `version.json` id inside a jar (cheap: reads one small entry).
pub fn jar_version_id(jar: &Path) -> Option<String> {
    let f = std::fs::File::open(jar).ok()?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).ok()?;
    let mut e = z.by_name("version.json").ok()?;
    let mut b = Vec::new();
    e.read_to_end(&mut b).ok()?;
    serde_json::from_slice::<Value>(&b).ok()?.get("id")?.as_str().map(str::to_string)
}

/// A local jar that may be the vanilla client, with the client SHA-1 its json claims (if any).
struct Candidate {
    jar: PathBuf,
    expected_sha1: Option<String>,
    /// The json says this is exactly `mc_version` (vs. needing a version.json check).
    json_says_version: bool,
}

fn version_dir_candidates(versions: &Path, mc: &str, out: &mut Vec<Candidate>) {
    let Ok(rd) = std::fs::read_dir(versions) else { return };
    for e in rd.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        // Modrinth names dirs `<mc>-<loader version>`; vanilla launcher `<mc>`.
        if id != mc && !id.starts_with(&format!("{mc}-")) {
            continue;
        }
        let jar = e.path().join(format!("{id}.jar"));
        if !jar.is_file() {
            continue;
        }
        let json = read_json(&e.path().join(format!("{id}.json")));
        let sha = json.as_ref().and_then(|j| j.pointer("/downloads/client/sha1")).and_then(Value::as_str).map(str::to_string);
        out.push(Candidate { jar, expected_sha1: sha, json_says_version: id == mc });
    }
}

fn candidates(mc: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    for m in modrinth::meta_dirs() {
        version_dir_candidates(&m.join("versions"), mc, &mut out);
    }
    for r in vanilla_launcher::roots() {
        version_dir_candidates(&r.join("versions"), mc, &mut out);
    }
    for r in curseforge::install_dirs() {
        version_dir_candidates(&r.join("versions"), mc, &mut out);
    }
    for (root, _) in prism::roots() {
        let jar = root.join("libraries").join("com").join("mojang").join("minecraft").join(mc).join(format!("minecraft-{mc}-client.jar"));
        if jar.is_file() {
            let sha = read_json(&root.join("meta").join("net.minecraft").join(format!("{mc}.json")))
                .and_then(|j| j.pointer("/mainJar/downloads/artifact/sha1").and_then(Value::as_str).map(str::to_string));
            out.push(Candidate { jar, expected_sha1: sha, json_says_version: true });
        }
    }
    out
}

/// Mojang's client SHA-1, size and URL for a version (network).
fn piston_client(mc: &str) -> Result<(String, u64, String)> {
    let manifest: Value = ureq::get(MANIFEST_URL).call()?.into_body().read_json()?;
    let url = manifest
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|vs| vs.iter().find(|v| v.get("id").and_then(Value::as_str) == Some(mc)))
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("version {mc} not found in piston-meta manifest"))?;
    let vj: Value = ureq::get(url).call()?.into_body().read_json()?;
    let c = vj.pointer("/downloads/client").ok_or_else(|| anyhow!("no client download for {mc}"))?;
    Ok((
        c.get("sha1").and_then(Value::as_str).unwrap_or("").to_string(),
        c.get("size").and_then(Value::as_u64).unwrap_or(0),
        c.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
    ))
}

/// The published client SHA-1 for a version, from local version jsons only.
pub fn expected_client_sha1(mc: &str) -> Option<String> {
    candidates(mc)
        .into_iter()
        .filter(|c| c.json_says_version || jar_version_id(&c.jar).as_deref() == Some(mc))
        .find_map(|c| c.expected_sha1)
}

/// Find the vanilla client jar for `mc_version` locally, else download it into `cache`
/// (SHA-1 verified). Results are remembered in `<cache>/vanilla/index.json`.
pub fn vanilla_jar(mc_version: &str, cache: &Path) -> Result<PathBuf> {
    let mc = mc_version.trim();
    if mc.is_empty() {
        bail!("empty game version");
    }
    let vdir = cache.join("vanilla");
    let index_path = vdir.join("index.json");
    let mut index: Index = std::fs::read(&index_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if let Some(e) = index.entries.get(mc) {
        if stat(&e.path) == Some((e.size, e.mtime)) {
            return Ok(e.path.clone());
        }
    }
    let remember = |index: &mut Index, path: &Path, sha1: &str| {
        if let Some((size, mtime)) = stat(path) {
            index.entries.insert(mc.to_string(), IndexEntry { path: path.to_path_buf(), size, mtime, sha1: sha1.to_string() });
            let _ = std::fs::create_dir_all(&vdir);
            if let Ok(b) = serde_json::to_vec_pretty(&*index) {
                let _ = std::fs::write(&index_path, b);
            }
        }
    };

    // Local candidates whose jar really is `mc` (version.json check), each with a claimed sha1.
    let cands: Vec<Candidate> = candidates(mc)
        .into_iter()
        .filter(|c| c.json_says_version || jar_version_id(&c.jar).as_deref() == Some(mc))
        .collect();
    let mut expected = cands.iter().find_map(|c| c.expected_sha1.clone());
    let mut remote: Option<(String, u64, String)> = None;
    if expected.is_none() {
        match piston_client(mc) {
            Ok(r) => {
                expected = Some(r.0.clone());
                remote = Some(r);
            }
            Err(e) => log::warn!("piston-meta lookup for {mc} failed: {e}"),
        }
    }
    let expected = expected.ok_or_else(|| anyhow!("no vanilla {mc} client found locally and piston-meta is unreachable"))?;
    for c in &cands {
        if sha1_file(&c.jar).map(|s| s.eq_ignore_ascii_case(&expected)).unwrap_or(false) {
            remember(&mut index, &c.jar, &expected);
            return Ok(c.jar.clone());
        }
    }

    // Previously downloaded copy.
    let dst = vdir.join(mc).join("client.jar");
    if dst.is_file() && sha1_file(&dst).map(|s| s.eq_ignore_ascii_case(&expected)).unwrap_or(false) {
        remember(&mut index, &dst, &expected);
        return Ok(dst);
    }

    // Download.
    let (sha, _size, url) = match remote {
        Some(r) => r,
        None => piston_client(mc)?,
    };
    if !sha.eq_ignore_ascii_case(&expected) {
        log::warn!("local json sha1 {expected} differs from piston-meta {sha}; trusting piston-meta");
    }
    std::fs::create_dir_all(dst.parent().unwrap())?;
    let part = dst.with_extension("jar.part");
    {
        let resp = ureq::get(&url).call().with_context(|| format!("download {url}"))?;
        let mut reader = resp.into_body().into_reader();
        let mut f = std::io::BufWriter::new(std::fs::File::create(&part)?);
        let mut h = Sha1::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            f.write_all(&buf[..n])?;
        }
        f.flush()?;
        let got = hex(&h.finalize());
        if !got.eq_ignore_ascii_case(&sha) {
            let _ = std::fs::remove_file(&part);
            bail!("sha1 mismatch for {mc} client: got {got}, expected {sha}");
        }
    }
    std::fs::rename(&part, &dst)?;
    remember(&mut index, &dst, &sha);
    Ok(dst)
}
