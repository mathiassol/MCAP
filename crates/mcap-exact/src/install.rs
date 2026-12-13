//! Server installs, cached per (Minecraft version, loader, loader version) under
//! `<cache>/installs/<mc>/`.

use crate::java::JavaInstall;
use crate::mojang::{self, VersionInfo};
use crate::util::{fwd, maven_path};
use crate::{ExactEvent, Loader, net};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How to launch an installed server: `java <memory/gc flags> <args...> nogui`, cwd = instance dir.
#[derive(Clone, Debug)]
pub struct LaunchPlan {
    pub args: Vec<String>,
    pub loader: Loader,
    pub loader_version: Option<String>,
    /// The vanilla server jar (for reading pack format etc.).
    pub vanilla_jar: PathBuf,
}

type Emit<'a> = &'a dyn Fn(ExactEvent);

fn dl_progress<'a>(emit: Emit<'a>, what: &'a str) -> impl FnMut(u64, Option<u64>) + 'a {
    let mut last = -1i32;
    move |d, t| {
        let pct = t.filter(|t| *t > 0).map(|t| (d as f64 / t as f64 * 100.0) as f32).unwrap_or(0.0);
        if pct as i32 != last {
            last = pct as i32;
            emit(ExactEvent::Downloading { what: what.to_string(), pct });
        }
    }
}

pub fn install(
    cache: &Path,
    v: &VersionInfo,
    loader: Loader,
    loader_version: Option<&str>,
    java: &JavaInstall,
    emit: Emit,
) -> Result<LaunchPlan> {
    let what = format!("Minecraft {} server", v.id);
    let vanilla_jar = mojang::server_jar(cache, v, &mut dl_progress(emit, &what))?;
    let base = cache.join("installs").join(&v.id);
    match loader {
        Loader::Vanilla => Ok(LaunchPlan {
            args: vec![
                format!("-DbundlerRepoDir={}", fwd(&base.join("bundler"))),
                "-jar".into(),
                fwd(&vanilla_jar),
            ],
            loader,
            loader_version: None,
            vanilla_jar,
        }),
        Loader::Fabric | Loader::Quilt => install_fabricish(&base, v, loader, loader_version, vanilla_jar, emit),
        Loader::NeoForge | Loader::Forge => install_forgeish(&base, v, loader, loader_version, java, vanilla_jar, emit),
    }
}

fn latest_fabric_loader(mc: &str) -> Result<String> {
    let j: Value = net::get_json(&format!("https://meta.fabricmc.net/v2/versions/loader/{mc}"))?;
    let a = j.as_array().context("fabric meta")?;
    a.iter()
        .find(|e| e["loader"]["stable"].as_bool() == Some(true))
        .or(a.first())
        .and_then(|e| e["loader"]["version"].as_str())
        .map(str::to_string)
        .with_context(|| format!("no Fabric loader for {mc}"))
}

fn latest_quilt_loader(mc: &str) -> Result<String> {
    let j: Value = net::get_json(&format!("https://meta.quiltmc.org/v3/versions/loader/{mc}"))?;
    let a = j.as_array().context("quilt meta")?;
    let vers: Vec<&str> = a.iter().filter_map(|e| e["loader"]["version"].as_str()).collect();
    vers.iter()
        .find(|v| !v.contains('-'))
        .or(vers.first())
        .map(|s| s.to_string())
        .with_context(|| format!("no Quilt loader for {mc}"))
}

fn install_fabricish(
    base: &Path,
    v: &VersionInfo,
    loader: Loader,
    lv: Option<&str>,
    vanilla_jar: PathBuf,
    emit: Emit,
) -> Result<LaunchPlan> {
    let quilt = loader == Loader::Quilt;
    let lv = match lv {
        Some(s) => s.to_string(),
        None if quilt => latest_quilt_loader(&v.id)?,
        None => latest_fabric_loader(&v.id)?,
    };
    let dir = base.join(format!("{}-{lv}", if quilt { "quilt" } else { "fabric" }));
    let prof_path = dir.join("profile.json");
    let profile: Value = match std::fs::read(&prof_path).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        Some(p) if dir.join(".installed").exists() => p,
        _ => {
            emit(ExactEvent::Installing(format!("{} loader {lv}", if quilt { "Quilt" } else { "Fabric" })));
            let url = if quilt {
                format!("https://meta.quiltmc.org/v3/versions/loader/{}/{lv}/server/json", v.id)
            } else {
                format!("https://meta.fabricmc.net/v2/versions/loader/{}/{lv}/server/json", v.id)
            };
            let p: Value = net::get_json(&url)?;
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&prof_path, serde_json::to_vec_pretty(&p)?)?;
            p
        }
    };
    let main = profile["mainClass"].as_str().context("loader profile has no mainClass")?.to_string();
    let mut cp = Vec::new();
    let libs = profile["libraries"].as_array().cloned().unwrap_or_default();
    let n = libs.len();
    for (i, l) in libs.iter().enumerate() {
        let name = l["name"].as_str().context("library without name")?;
        let rel = maven_path(name).with_context(|| format!("bad maven coordinate {name}"))?;
        let path = dir.join("libraries").join(&rel);
        if !path.exists() {
            let mut base_url = l["url"].as_str().unwrap_or("https://maven.fabricmc.net/").to_string();
            if !base_url.ends_with('/') {
                base_url.push('/');
            }
            let url = base_url + &fwd(&rel);
            let sha = l["sha1"].as_str().unwrap_or("");
            emit(ExactEvent::Downloading { what: format!("loader libraries ({}/{n})", i + 1), pct: i as f32 / n as f32 * 100.0 });
            net::download(&url, &path, if sha.is_empty() { net::Hash::None } else { net::Hash::Sha1(sha) }, &mut |_, _| {})?;
        }
        cp.push(fwd(&path));
    }
    std::fs::write(dir.join(".installed"), &lv)?;
    let mut args: Vec<String> =
        profile["arguments"]["jvm"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    if quilt {
        args.push(format!("-Dloader.gameJarPath={}", fwd(&vanilla_jar)));
    } else {
        args.push(format!("-Dfabric.gameJarPath={}", fwd(&vanilla_jar)));
    }
    args.push("-cp".into());
    args.push(cp.join(";"));
    args.push(main);
    Ok(LaunchPlan { args, loader, loader_version: Some(lv), vanilla_jar })
}

/// NeoForge version prefix for a Minecraft release: 1.21.1 -> "21.1.", 1.21 -> "21.0.", 26.1 -> "26.1.".
fn neoforge_prefix(mc: &str) -> Option<String> {
    let (a, b, c) = mojang::parse_release(mc)?;
    Some(if a == 1 { format!("{b}.{c}.") } else { format!("{a}.{b}.") })
}

fn latest_neoforge(mc: &str) -> Result<String> {
    let j: Value = net::get_json("https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge")?;
    let pre = neoforge_prefix(mc).with_context(|| format!("cannot map {mc} to a NeoForge version"))?;
    let vers: Vec<&str> =
        j["versions"].as_array().context("neoforge versions")?.iter().filter_map(|x| x.as_str()).filter(|s| s.starts_with(&pre)).collect();
    vers.iter()
        .rev()
        .find(|s| !s.contains("beta") && !s.contains("alpha"))
        .or(vers.last())
        .map(|s| s.to_string())
        .with_context(|| format!("no NeoForge release for {mc}"))
}

fn latest_forge(mc: &str) -> Result<String> {
    let j: Value = net::get_json("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")?;
    let p = &j["promos"];
    p[format!("{mc}-recommended")]
        .as_str()
        .or(p[format!("{mc}-latest")].as_str())
        .map(str::to_string)
        .with_context(|| format!("no Forge build for {mc}"))
}

fn install_forgeish(
    base: &Path,
    v: &VersionInfo,
    loader: Loader,
    lv: Option<&str>,
    java: &JavaInstall,
    vanilla_jar: PathBuf,
    emit: Emit,
) -> Result<LaunchPlan> {
    let neo = loader == Loader::NeoForge;
    let lv = match lv {
        Some(s) => s.to_string(),
        None if neo => latest_neoforge(&v.id)?,
        None => latest_forge(&v.id)?,
    };
    let dir = base.join(format!("{}-{lv}", if neo { "neoforge" } else { "forge" }));
    let args_rel: PathBuf = if neo {
        ["libraries", "net", "neoforged", "neoforge", &lv, "win_args.txt"].iter().collect()
    } else {
        ["libraries", "net", "minecraftforge", "forge", &format!("{}-{lv}", v.id), "win_args.txt"].iter().collect()
    };
    if !dir.join(".installed").exists() || !dir.join(&args_rel).exists() {
        std::fs::create_dir_all(&dir)?;
        let (url, flag) = if neo {
            (format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{lv}/neoforge-{lv}-installer.jar"), "--install-server")
        } else {
            let fv = format!("{}-{lv}", v.id);
            (format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{fv}/forge-{fv}-installer.jar"), "--installServer")
        };
        let inst = dir.join("installer.jar");
        let what = format!("{} {lv} installer", if neo { "NeoForge" } else { "Forge" });
        if !inst.exists() {
            net::download(&url, &inst, net::Hash::None, &mut dl_progress(emit, &what))?;
        }
        emit(ExactEvent::Installing(format!("{} {lv} (running installer)", if neo { "NeoForge" } else { "Forge" })));
        let args = vec!["-jar".to_string(), fwd(&inst), flag.to_string(), fwd(&dir)];
        let (ok, out) = crate::process::run_to_end(&java.exe, &args, &dir, &dir.join("installer-run.log"), Duration::from_secs(1800))?;
        if !ok || !dir.join(&args_rel).exists() {
            let tail: String = out.lines().rev().take(25).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            bail!("{} installer failed:\n{tail}", if neo { "NeoForge" } else { "Forge" });
        }
        std::fs::write(dir.join(".installed"), &lv)?;
    }
    // Rewrite the args file with absolute library paths so the server can run from the instance dir.
    let text = std::fs::read_to_string(dir.join(&args_rel))?;
    let toks = parse_argfile(&text);
    let abs: Vec<String> = toks.iter().map(|t| absolutize(t, &dir)).collect();
    let argfile = dir.join("mcap_win_args.txt");
    let mut out = String::new();
    for t in &abs {
        if t.contains(char::is_whitespace) || t.contains('#') {
            out.push('"');
            out.push_str(t);
            out.push('"');
        } else {
            out.push_str(t);
        }
        out.push('\n');
    }
    std::fs::write(&argfile, out)?;
    let mut args = Vec::new();
    if let Ok(u) = std::fs::read_to_string(dir.join("user_jvm_args.txt")) {
        for l in u.lines() {
            let l = l.trim();
            if !l.is_empty() && !l.starts_with('#') {
                args.extend(parse_argfile(l));
            }
        }
    }
    args.push(format!("@{}", fwd(&argfile)));
    Ok(LaunchPlan { args, loader, loader_version: Some(lv), vanilla_jar })
}

/// Tokenize a Java @argfile (whitespace separated, double/single quotes, `#` comments).
pub fn parse_argfile(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let mut cur = String::new();
        let mut q: Option<char> = None;
        let mut has = false;
        for ch in line.chars() {
            match q {
                Some(c) if ch == c => q = None,
                Some(_) => cur.push(ch),
                None if ch == '"' || ch == '\'' => {
                    q = Some(ch);
                    has = true
                }
                None if ch.is_whitespace() => {
                    if has || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                None => cur.push(ch),
            }
        }
        if has || !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn absolutize(tok: &str, base: &Path) -> String {
    let fix = |piece: &str| -> String {
        if piece == "libraries" || piece.starts_with("libraries/") || piece.starts_with("libraries\\") {
            format!("{}/{}", fwd(base), piece.replace('\\', "/"))
        } else {
            piece.to_string()
        }
    };
    let fix_list = |s: &str| s.split(';').map(fix).collect::<Vec<_>>().join(";");
    if let Some(rest) = tok.strip_prefix("-D") {
        if let Some((k, v)) = rest.split_once('=') {
            return format!("-D{k}={}", fix_list(v));
        }
    }
    fix_list(tok)
}
