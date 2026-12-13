//! Java runtime discovery (launcher runtimes, JAVA_HOME, PATH, common install dirs) and
//! Temurin JRE download from the Adoptium API as a last resort.

use crate::net;
use crate::process::hide_window;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct JavaInstall {
    pub home: PathBuf,
    pub exe: PathBuf,
    pub major: u32,
    pub version: String,
    pub source: String,
}

fn env_path(k: &str) -> Option<PathBuf> {
    std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Directories that may contain Java homes (searched a few levels deep).
fn search_roots(cache: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut v = vec![(cache.join("java"), "mcap")];
    let appdata = env_path("APPDATA");
    let local = env_path("LOCALAPPDATA");
    let home = env_path("USERPROFILE");
    if let Some(a) = &appdata {
        v.push((a.join("ModrinthApp").join("meta").join("java_versions"), "modrinth"));
        v.push((a.join("com.modrinth.theseus").join("meta").join("java_versions"), "modrinth"));
        v.push((a.join(".minecraft").join("runtime"), "mojang"));
        v.push((a.join("PrismLauncher").join("java"), "prism"));
        v.push((a.join("PolyMC").join("java"), "polymc"));
        v.push((a.join("ATLauncher").join("runtimes"), "atlauncher"));
        v.push((a.join("gdlauncher_carbon").join("data").join("runtime"), "gdlauncher"));
    }
    if let Some(l) = &local {
        if let Ok(rd) = std::fs::read_dir(l.join("Packages")) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("Microsoft.4297127D64EC6_") {
                    v.push((e.path().join("LocalCache").join("Local").join("runtime"), "mojang-store"));
                }
            }
        }
        v.push((l.join("Programs").join("PrismLauncher").join("java"), "prism"));
    }
    if let Some(h) = &home {
        v.push((h.join("curseforge").join("minecraft").join("Install").join("runtime"), "curseforge"));
        v.push((h.join("curseforge").join("minecraft").join("Install").join("java"), "curseforge"));
        v.push((h.join(".jdks"), "jdks"));
    }
    for pf in ["C:\\Program Files (x86)\\Minecraft Launcher\\runtime", "C:\\Program Files\\Minecraft Launcher\\runtime"] {
        v.push((PathBuf::from(pf), "mojang"));
    }
    for pf in [
        "C:\\Program Files\\Java",
        "C:\\Program Files\\Eclipse Adoptium",
        "C:\\Program Files\\Zulu",
        "C:\\Program Files\\Microsoft",
        "C:\\Program Files\\BellSoft",
        "C:\\Program Files\\Amazon Corretto",
        "C:\\Program Files\\Semeru",
    ] {
        v.push((PathBuf::from(pf), "system"));
    }
    v
}

fn find_homes(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    if dir.join("bin").join("java.exe").is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    if depth == 0 {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                find_homes(&e.path(), depth - 1, out);
            }
        }
    }
}

/// Parse a Java version string ("21.0.5", "1.8.0_402", "17") into its major version.
pub fn major_of(v: &str) -> Option<u32> {
    let v = v.trim().trim_matches('"');
    let mut it = v.split(['.', '_', '-', '+']);
    let a: u32 = it.next()?.parse().ok()?;
    if a == 1 { it.next()?.parse().ok() } else { Some(a) }
}

fn read_release(home: &Path) -> Option<(String, Option<String>)> {
    let s = std::fs::read_to_string(home.join("release")).ok()?;
    let mut ver = None;
    let mut arch = None;
    for l in s.lines() {
        if let Some(v) = l.strip_prefix("JAVA_VERSION=") {
            ver = Some(v.trim().trim_matches('"').to_string());
        } else if let Some(v) = l.strip_prefix("OS_ARCH=") {
            arch = Some(v.trim().trim_matches('"').to_string());
        }
    }
    Some((ver?, arch))
}

/// Run `java -version` (hidden) and parse the version.
fn probe(exe: &Path) -> Option<String> {
    let mut c = std::process::Command::new(exe);
    c.arg("-version").stdin(std::process::Stdio::null());
    hide_window(&mut c);
    let o = c.output().ok()?;
    let s = String::from_utf8_lossy(&o.stderr).to_string() + &String::from_utf8_lossy(&o.stdout);
    let i = s.find("version \"")? + 9;
    let j = s[i..].find('"')? + i;
    Some(s[i..j].to_string())
}

fn inspect(home: &Path, source: &str, allow_probe: bool) -> Option<JavaInstall> {
    let exe = home.join("bin").join("java.exe");
    if !exe.is_file() {
        return None;
    }
    let (version, arch) = match read_release(home) {
        Some(r) => r,
        None if allow_probe => (probe(&exe)?, None),
        None => return None,
    };
    if let Some(a) = arch {
        let a = a.to_ascii_lowercase();
        if !(a == "amd64" || a == "x86_64" || a == "x64") {
            return None;
        }
    }
    Some(JavaInstall { home: home.to_path_buf(), exe, major: major_of(&version)?, version, source: source.to_string() })
}

/// Every Java runtime we can find on this machine.
pub fn find_all(cache: &Path) -> Vec<JavaInstall> {
    let mut homes: Vec<(PathBuf, String, bool)> = Vec::new();
    for (root, src) in search_roots(cache) {
        let mut v = Vec::new();
        find_homes(&root, 4, &mut v);
        homes.extend(v.into_iter().map(|h| (h, src.to_string(), false)));
    }
    if let Some(j) = env_path("JAVA_HOME") {
        homes.push((j, "JAVA_HOME".into(), true));
    }
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            if d.join("java.exe").is_file() {
                if let Some(h) = d.parent() {
                    homes.push((h.to_path_buf(), "PATH".into(), true));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (h, src, probe) in homes {
        let key = std::fs::canonicalize(&h).unwrap_or(h.clone());
        if !seen.insert(key) {
            continue;
        }
        if let Some(j) = inspect(&h, &src, probe) {
            out.push(j);
        }
    }
    out
}

/// Best runtime for `required`: exact major first (preferring launcher-managed runtimes), else None.
pub fn pick_exact(list: &[JavaInstall], required: u32) -> Option<JavaInstall> {
    let rank = |s: &str| match s {
        "mcap" => 0,
        "modrinth" | "mojang" | "mojang-store" | "prism" | "curseforge" => 1,
        _ => 2,
    };
    let mut c: Vec<&JavaInstall> = list.iter().filter(|j| j.major == required).collect();
    c.sort_by_key(|j| rank(&j.source));
    c.first().map(|j| (*j).clone())
}

/// Lowest newer runtime (only for Java 17+ targets, where forward compatibility is good).
pub fn pick_newer(list: &[JavaInstall], required: u32) -> Option<JavaInstall> {
    if required < 17 {
        return None;
    }
    list.iter().filter(|j| j.major > required).min_by_key(|j| j.major).cloned()
}

/// Resolve the Java runtime to use, downloading Temurin if nothing suitable is installed.
pub fn ensure(
    cache: &Path,
    required: u32,
    explicit: Option<&Path>,
    progress: &mut dyn FnMut(&str, u64, Option<u64>),
) -> Result<JavaInstall> {
    if let Some(p) = explicit {
        let home = if p.is_file() { p.parent().and_then(|b| b.parent()).unwrap_or(p).to_path_buf() } else { p.to_path_buf() };
        let exe = if p.is_file() { p.to_path_buf() } else { home.join("bin").join("java.exe") };
        if !exe.is_file() {
            bail!("configured java not found: {}", p.display());
        }
        let version = read_release(&home).map(|r| r.0).or_else(|| probe(&exe)).unwrap_or_default();
        let major = major_of(&version).unwrap_or(required);
        return Ok(JavaInstall { home, exe, major, version, source: "explicit".into() });
    }
    let all = find_all(cache);
    if let Some(j) = pick_exact(&all, required) {
        return Ok(j);
    }
    match download_temurin(cache, required, progress) {
        Ok(j) => Ok(j),
        Err(e) => {
            if let Some(j) = pick_newer(&all, required) {
                log::warn!("Temurin download failed ({e:#}); using newer Java {}", j.version);
                return Ok(j);
            }
            Err(e.context(format!("no Java {required} runtime found and download failed")))
        }
    }
}

pub fn download_temurin(
    cache: &Path,
    major: u32,
    progress: &mut dyn FnMut(&str, u64, Option<u64>),
) -> Result<JavaInstall> {
    let url = format!(
        "https://api.adoptium.net/v3/assets/latest/{major}/hotspot?architecture=x64&image_type=jre&os=windows&vendor=eclipse"
    );
    let assets: serde_json::Value = net::get_json(&url)?;
    let a = assets
        .as_array()
        .and_then(|a| a.iter().find(|x| x["binary"]["package"]["link"].as_str().is_some_and(|l| l.ends_with(".zip"))))
        .with_context(|| format!("no Temurin {major} JRE zip available"))?;
    let pkg = &a["binary"]["package"];
    let link = pkg["link"].as_str().unwrap();
    let sum = pkg["checksum"].as_str().unwrap_or("");
    let java_dir = cache.join("java");
    let zip_path = java_dir.join(format!("temurin-{major}.zip"));
    let what = format!("Java {major} runtime (Temurin)");
    net::download(link, &zip_path, if sum.is_empty() { net::Hash::None } else { net::Hash::Sha256(sum) }, &mut |d, t| {
        progress(&what, d, t)
    })?;
    let dest = java_dir.join(format!("temurin-{major}"));
    let tmp = java_dir.join(format!("temurin-{major}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    crate::util::unzip(&zip_path, &tmp)?;
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&tmp, &dest)?;
    let _ = std::fs::remove_file(&zip_path);
    let mut homes = Vec::new();
    find_homes(&dest, 3, &mut homes);
    let h = homes.into_iter().next().context("downloaded JRE has no bin/java.exe")?;
    inspect(&h, "mcap", true).context("downloaded JRE unreadable")
}
