//! Modrinth App (`%APPDATA%\ModrinthApp`): SQLite `app.db`.
//!
//! Current schema: `instances` (name, path, icon_path, last_played in seconds,
//! `applied_content_set_id`) joined with `instance_content_sets` (game_version, loader,
//! loader_version). Older app versions used a single `profiles` table with
//! `game_version`/`mod_loader`/`mod_loader_version`; very old ones a `profile.json` per profile.

use super::existing;
use crate::util::{appdata, env_dir, read_json, to_ms};
use crate::{Launcher, Loader, ProfileStub};
use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn roots() -> Vec<PathBuf> {
    existing([
        env_dir("MCAP_MODRINTH_DIR"),
        appdata().map(|a| a.join("ModrinthApp")),
        appdata().map(|a| a.join("com.modrinth.theseus")),
    ])
}

pub fn discover() -> Vec<ProfileStub> {
    roots().iter().flat_map(|r| discover_root(r)).collect()
}

/// Run `f` on a read-only connection. The app keeps the DB open in WAL mode, so a direct
/// read-only open normally works; if it doesn't (locked / no shm access), copy db+wal+shm to temp.
pub fn with_db<T>(db: &Path, f: impl Fn(&Connection) -> Result<T>) -> Result<T> {
    let direct = (|| -> Result<T> {
        let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        c.busy_timeout(std::time::Duration::from_millis(250))?;
        f(&c)
    })();
    match direct {
        Ok(v) => Ok(v),
        Err(e) => {
            log::debug!("modrinth db direct open failed ({e}); copying to temp");
            let tmp = std::env::temp_dir().join(format!("mcap-modrinth-{}", std::process::id()));
            std::fs::create_dir_all(&tmp)?;
            let name = db.file_name().unwrap_or_default().to_string_lossy().into_owned();
            for suffix in ["", "-wal", "-shm"] {
                let src = db.with_file_name(format!("{name}{suffix}"));
                if src.exists() {
                    std::fs::copy(&src, tmp.join(format!("{name}{suffix}")))?;
                }
            }
            let r = (|| -> Result<T> {
                let c = Connection::open_with_flags(tmp.join(&name), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
                f(&c)
            })();
            let _ = std::fs::remove_dir_all(&tmp);
            r
        }
    }
}

fn has_table(c: &Connection, t: &str) -> bool {
    c.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", [t], |_| Ok(())).is_ok()
}

fn columns(c: &Connection, t: &str) -> Vec<String> {
    let Ok(mut st) = c.prepare(&format!("PRAGMA table_info({t})")) else { return Vec::new() };
    st.query_map([], |r| r.get::<_, String>(1)).map(|it| it.flatten().collect()).unwrap_or_default()
}

struct Row {
    id: String,
    path: String,
    name: String,
    icon: Option<String>,
    last_played: Option<i64>,
    game_version: String,
    loader: String,
    loader_version: Option<String>,
}

fn query(c: &Connection) -> Result<(Option<String>, Vec<Row>)> {
    let custom_dir: Option<String> = if columns(c, "settings").iter().any(|s| s == "custom_dir") {
        c.query_row("SELECT custom_dir FROM settings LIMIT 1", [], |r| r.get(0)).ok().flatten()
    } else {
        None
    };
    let mut rows = Vec::new();
    if has_table(c, "instances") && has_table(c, "instance_content_sets") {
        // Prefer the applied content set; else the most recently modified one.
        let mut st = c.prepare(
            "SELECT i.id, i.path, i.name, i.icon_path, i.last_played, cs.game_version, cs.loader, cs.loader_version
             FROM instances i
             JOIN instance_content_sets cs ON cs.id = COALESCE(i.applied_content_set_id,
                 (SELECT id FROM instance_content_sets WHERE instance_id = i.id ORDER BY modified DESC LIMIT 1))",
        )?;
        let it = st.query_map([], |r| {
            Ok(Row {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                icon: r.get(3)?,
                last_played: r.get(4)?,
                game_version: r.get(5)?,
                loader: r.get(6)?,
                loader_version: r.get(7)?,
            })
        })?;
        rows.extend(it.flatten());
    } else if has_table(c, "profiles") {
        let cols = columns(c, "profiles");
        let col = |n: &str| if cols.iter().any(|c| c == n) { n.to_string() } else { "NULL".to_string() };
        let sql = format!(
            "SELECT path, path, name, {}, {}, game_version, mod_loader, {} FROM profiles",
            col("icon_path"),
            col("last_played"),
            col("mod_loader_version")
        );
        let mut st = c.prepare(&sql)?;
        let it = st.query_map([], |r| {
            Ok(Row {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                icon: r.get(3).ok().flatten(),
                last_played: r.get(4).ok().flatten(),
                game_version: r.get(5)?,
                loader: r.get(6)?,
                loader_version: r.get(7).ok().flatten(),
            })
        })?;
        rows.extend(it.flatten());
    }
    Ok((custom_dir, rows))
}

pub fn discover_root(root: &Path) -> Vec<ProfileStub> {
    let db = root.join("app.db");
    let (custom_dir, rows) = if db.is_file() {
        match with_db(&db, query) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("modrinth: cannot read {}: {e}", db.display());
                (None, Vec::new())
            }
        }
    } else {
        (None, Vec::new())
    };
    let base = custom_dir.map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| root.to_path_buf());
    let profiles_dir = base.join("profiles");
    let mut out: Vec<ProfileStub> = rows
        .into_iter()
        .map(|r| ProfileStub {
            id: format!("modrinth:{}", r.id),
            game_dir: profiles_dir.join(&r.path),
            mc_version: r.game_version,
            loader: Loader::parse(&r.loader).unwrap_or(Loader::Vanilla),
            loader_version: r.loader_version.filter(|s| !s.is_empty()),
            icon: r.icon.map(PathBuf::from).filter(|p| p.is_file()),
            last_played: r.last_played.and_then(to_ms),
            name: r.name,
            launcher: Launcher::Modrinth,
        })
        .collect();

    // Legacy: profiles/<name>/profile.json (pre-SQLite app versions).
    if out.is_empty() {
        if let Ok(rd) = std::fs::read_dir(&profiles_dir) {
            for e in rd.flatten() {
                let Some(j) = read_json(&e.path().join("profile.json")) else { continue };
                let m = j.get("metadata").unwrap_or(&j);
                let s = |p: &str| m.pointer(p).and_then(Value::as_str).map(str::to_string);
                out.push(ProfileStub {
                    id: format!("modrinth:{}", e.file_name().to_string_lossy()),
                    name: s("/name").unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()),
                    launcher: Launcher::Modrinth,
                    game_dir: e.path(),
                    mc_version: s("/game_version").unwrap_or_default(),
                    loader: s("/loader").and_then(|l| Loader::parse(&l)).unwrap_or(Loader::Vanilla),
                    loader_version: s("/loader_version/id"),
                    icon: s("/icon").map(PathBuf::from).filter(|p| p.is_file()),
                    last_played: m.get("last_played").and_then(crate::util::json_time_ms),
                });
            }
        }
    }
    out
}

/// The app's version-meta directory (holds vanilla client jars under `meta/versions`).
pub fn meta_dirs() -> Vec<PathBuf> {
    roots().into_iter().map(|r| r.join("meta")).filter(|p| p.is_dir()).collect()
}
