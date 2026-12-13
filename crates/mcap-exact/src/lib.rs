//! "Exact mode": run the real Minecraft dedicated server headless (vanilla, Fabric, Quilt,
//! NeoForge or Forge, with the profile's mods) to generate chunks 1:1 and read them back from
//! the region files.
//!
//! ```no_run
//! use mcap_exact::*;
//! let cache = default_cache_root();
//! accept_eula(&cache).unwrap(); // only after the user agreed in the UI!
//! let spec = ServerSpec::vanilla("1.21.1");
//! let s = ExactSession::start(spec, 12345, ExactOptions::default()).unwrap();
//! s.request_area(-4, -4, 3, 3);
//! while let Some(ev) = s.recv_event(std::time::Duration::from_secs(600)) {
//!     if let ExactEvent::ChunksReady(v) = &ev {
//!         for &(x, z) in v { let _col = s.read_chunk(x, z); }
//!     }
//! }
//! ```

pub mod install;
pub mod java;
pub mod mods;
pub mod mojang;
mod net;
pub mod process;
mod session;
mod util;
pub mod world;

pub use session::{ExactSession, SessionReport, SessionState};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    NeoForge,
    Forge,
}

impl Loader {
    pub fn name(self) -> &'static str {
        match self {
            Loader::Vanilla => "vanilla",
            Loader::Fabric => "fabric",
            Loader::Quilt => "quilt",
            Loader::NeoForge => "neoforge",
            Loader::Forge => "forge",
        }
    }
}

/// What server to run. Built by profile discovery; decoupled from it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ServerSpec {
    pub mc_version: String,
    pub loader: Loader,
    /// `None` = latest stable loader for `mc_version`.
    pub loader_version: Option<String>,
    pub mod_jars: Vec<PathBuf>,
    /// Datapack zips or directories, installed into the world's `datapacks/`.
    pub datapacks: Vec<PathBuf>,
    /// The profile's `config/` folder (copied, so worldgen configs apply). A sibling
    /// `defaultconfigs/` and `kubejs/` folder are copied too when present.
    pub config_dir: Option<PathBuf>,
    /// Explicit java.exe or Java home; `None` = auto-detect / download.
    pub java: Option<PathBuf>,
}

impl ServerSpec {
    pub fn vanilla(mc_version: &str) -> Self {
        ServerSpec {
            mc_version: mc_version.into(),
            loader: Loader::Vanilla,
            loader_version: None,
            mod_jars: vec![],
            datapacks: vec![],
            config_dir: None,
            java: None,
        }
    }
}

/// Progress / state notifications. Delivered through [`ExactSession::recv_event`] /
/// [`ExactSession::poll_events`] and the optional [`ExactOptions::on_event`] callback.
#[derive(Clone, Debug)]
pub enum ExactEvent {
    Downloading { what: String, pct: f32 },
    Installing(String),
    /// Launching the server (attempt number, 1-based; >1 after crash-driven retries).
    Starting { attempt: u32 },
    Ready,
    Generating { done: usize, total: usize },
    ChunksReady(Vec<(i32, i32)>),
    /// Mods left out of the server (static filter or crash-retry), as `"id (file): reason"`.
    ModsExcluded(Vec<String>),
    /// Mods could not be applied; running vanilla (+ datapacks extracted from mods) instead.
    Fallback(String),
    /// Non-fatal problem (e.g. some chunks did not reach `full`).
    Warning(String),
    Failed(String),
    Stopped,
}

pub type EventCallback = Arc<dyn Fn(&ExactEvent) + Send + Sync>;

#[derive(Clone)]
pub struct ExactOptions {
    /// Cache root (default `%LOCALAPPDATA%\MCAP\exact`).
    pub cache_root: PathBuf,
    /// Max heap in MiB; `None` = sized from RAM and mod count.
    pub xmx_mb: Option<u32>,
    /// Max server launches for the mod crash-retry loop (before falling back to vanilla).
    pub max_attempts: u32,
    /// Give up on a single start attempt after this long.
    pub start_timeout: Duration,
    /// Forceload batches (≤256 chunks each) generated concurrently.
    pub parallel_batches: usize,
    /// Fall back to vanilla + extracted datapacks when mods cannot be made to work.
    pub allow_vanilla_fallback: bool,
    /// Apply the static client-only filter before the first launch (disable only to test the
    /// crash-retry loop).
    pub static_filter: bool,
    pub on_event: Option<EventCallback>,
}

impl Default for ExactOptions {
    fn default() -> Self {
        ExactOptions {
            cache_root: default_cache_root(),
            xmx_mb: None,
            max_attempts: 8,
            start_timeout: Duration::from_secs(20 * 60),
            parallel_batches: 24,
            allow_vanilla_fallback: true,
            static_filter: true,
            on_event: None,
        }
    }
}

impl std::fmt::Debug for ExactOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExactOptions")
            .field("cache_root", &self.cache_root)
            .field("xmx_mb", &self.xmx_mb)
            .field("max_attempts", &self.max_attempts)
            .field("parallel_batches", &self.parallel_batches)
            .finish()
    }
}

/// `%LOCALAPPDATA%\MCAP\exact`.
pub fn default_cache_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("MCAP")
        .join("exact")
}

fn eula_marker(cache_root: &Path) -> PathBuf {
    cache_root.join("eula-accepted.txt")
}

/// Whether the user has accepted the Minecraft EULA (https://aka.ms/MinecraftEULA) in the app.
pub fn eula_accepted(cache_root: &Path) -> bool {
    std::fs::read_to_string(eula_marker(cache_root)).map(|s| s.contains("eula=true")).unwrap_or(false)
}

/// Record that the user accepted the Minecraft EULA. Call only after explicit user consent.
pub fn accept_eula(cache_root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_root)?;
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    std::fs::write(
        eula_marker(cache_root),
        format!("# Accepted in MCAP by the user (https://aka.ms/MinecraftEULA)\n# unix_time={ts}\neula=true\n"),
    )
}

/// Withdraw EULA acceptance.
pub fn revoke_eula(cache_root: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(eula_marker(cache_root)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
