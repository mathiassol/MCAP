//! Release lookup, self-update and per-user install/uninstall logic for MCAP.
//!
//! Shared by the app (`apps/mcap`) and the installer (`apps/mcap-setup`) so both agree on
//! where MCAP lives, which shortcuts exist and what the uninstall entry looks like.
//!
//! # Release asset contract
//! Every GitHub release `vX.Y.Z` of `mathiassol/MCAP` carries `MCAP.exe`,
//! `MCAP.exe.sha256` (lower-case hex digest only), `MCAP-Setup.exe` and `install.ps1`.
//! See `scripts/RELEASING.md`.
//!
//! # Typical app integration
//! ```no_run
//! fn main() {
//!     // Handles `--uninstall` (invoked from "Installed apps") and exits if it did.
//!     if let Some(code) = mcap_update::handle_cli() {
//!         std::process::exit(code);
//!     }
//!     mcap_update::cleanup_old(); // removes MCAP.exe.old left by a previous update
//!
//!     let _check = mcap_update::check_latest_in_background(env!("CARGO_PKG_VERSION"), |res| {
//!         if let Ok(Some(release)) = res {
//!             // tell the UI thread: "MCAP {release.version} is available"
//!             let _ = release;
//!         }
//!     });
//! }
//! ```

mod error;
mod github;
mod http;
mod settings;
mod sha;
mod version;

#[cfg(windows)]
pub mod install;
#[cfg(windows)]
mod update;

pub use error::{Error, Result};
pub use github::{Release, ReleaseSource, latest_release};
pub use http::download_to_file;
pub use settings::{set_updates_enabled, updates_enabled};
pub use sha::{parse_sha256_file, sha256_file};
pub use version::Version;

#[cfg(windows)]
pub use install::{
    Layout, UninstallOptions, data_dir, handle_cli, install_location, installed_exe, uninstall,
};
#[cfg(windows)]
pub use update::{StagedUpdate, apply, apply_and_restart, cleanup_old, download_and_stage, restart};

/// GitHub `owner/name` of the release repository.
pub const REPO: &str = "mathiassol/MCAP";
/// Display name used for shortcuts and the uninstall entry.
pub const APP_NAME: &str = "MCAP";
/// Publisher shown in "Installed apps".
pub const PUBLISHER: &str = "mathiassol";
/// Name of the app binary on disk and as a release asset.
pub const ASSET_EXE: &str = "MCAP.exe";
/// Release asset holding the hex SHA-256 of [`ASSET_EXE`].
pub const ASSET_SHA256: &str = "MCAP.exe.sha256";
/// Release asset of the (always identical, app-less) installer.
pub const ASSET_SETUP: &str = "MCAP-Setup.exe";

/// Returns `Ok(Some(release))` when the latest published release is newer than `current`.
///
/// Uses short timeouts (a few seconds) so it is safe to call at startup from a background
/// thread; see [`check_latest_in_background`]. Does *not* consult the opt-out setting.
pub fn check_latest(current: &str) -> Result<Option<Release>> {
    let current = Version::parse(current)
        .ok_or_else(|| Error::BadRelease(format!("current version {current:?} is not semver")))?;
    let release = latest_release()?;
    Ok((release.version > current).then_some(release))
}

/// Runs [`check_latest`] on a background thread unless the user opted out of update checks
/// ([`updates_enabled`]); `on_result` is called on that thread exactly once when a check ran.
pub fn check_latest_in_background<F>(current: &str, on_result: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce(Result<Option<Release>>) + Send + 'static,
{
    let current = current.to_owned();
    std::thread::Builder::new()
        .name("mcap-update-check".into())
        .spawn(move || {
            if !updates_enabled() {
                log::info!("update check skipped: disabled by user setting");
                return;
            }
            let res = check_latest(&current);
            match &res {
                Ok(Some(r)) => log::info!("update available: {} -> {}", current, r.version),
                Ok(None) => log::info!("up to date ({current})"),
                Err(e) => log::warn!("update check failed: {e}"),
            }
            on_result(res);
        })
        .expect("spawn update-check thread")
}
