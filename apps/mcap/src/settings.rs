//! Small persisted UI state (`%LOCALAPPDATA%\MCAP\settings.json`).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub target: String,
    pub seed: String,
    pub center: [f64; 2],
    pub zoom: f64,
    pub style: u32,
    pub quality: u32,
    pub chunk_grid: bool,
    pub region_grid: bool,
    pub contours: bool,
    pub relief: f32,
    pub radius: i32,
    pub auto_update: bool,
    pub eula_accepted: bool,
    pub dimension: String,
    pub exact: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            target: String::new(),
            seed: String::new(),
            center: [0.0, 0.0],
            zoom: -2.0,
            style: 0,
            quality: 1,
            chunk_grid: true,
            region_grid: false,
            contours: false,
            relief: 1.0,
            radius: 20,
            auto_update: true,
            eula_accepted: false,
            dimension: "minecraft:overworld".into(),
            exact: false,
        }
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("MCAP").join("settings.json")
}

impl Settings {
    pub fn load() -> Settings {
        std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(b) = serde_json::to_vec_pretty(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(tmp, p);
            }
        }
    }
}
