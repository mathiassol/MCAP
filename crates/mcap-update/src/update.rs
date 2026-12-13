//! In-app self-update: download + verify, swap the running exe, relaunch, clean up.

use std::convert::Infallible;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::error::{Error, IoContext, Result};
use crate::github::Release;
use crate::http;
use crate::install::{Layout, replace_exe, same_path, swap_leftovers};

/// A downloaded, checksum-verified `MCAP.exe` waiting in the temp directory.
#[derive(Debug, Clone)]
pub struct StagedUpdate {
    pub release: Release,
    pub path: PathBuf,
    pub sha256: String,
}

fn staging_dir() -> PathBuf {
    std::env::temp_dir().join("MCAP-update")
}

/// Fetches and parses `MCAP.exe.sha256` for `release`.
pub(crate) fn expected_sha256(release: &Release) -> Result<String> {
    let (status, body) = http::get_text(&http::api_agent(), &release.sha256_url, "application/octet-stream")?;
    match status {
        200 => crate::sha::parse_sha256_file(&body),
        404 => Err(Error::MissingAsset(crate::ASSET_SHA256)),
        s => Err(Error::Http(format!("HTTP {s} fetching {}", crate::ASSET_SHA256))),
    }
}

/// Downloads `release`'s `MCAP.exe` to `%TEMP%\MCAP-update\` and verifies it against
/// `MCAP.exe.sha256`. `progress(downloaded, total)` is called from the current thread.
pub fn download_and_stage(release: &Release, mut progress: impl FnMut(u64, Option<u64>)) -> Result<StagedUpdate> {
    let expected = expected_sha256(release)?;
    let dir = staging_dir();
    std::fs::create_dir_all(&dir).ctx(|| format!("create {}", dir.display()))?;
    let part = dir.join(format!("MCAP-{}-{}.exe.part", release.version, std::process::id()));
    let fin = dir.join(format!("MCAP-{}.exe", release.version));
    let actual = match http::download_to_file(&release.exe_url, &part, &mut progress) {
        Ok(h) => h,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
    };
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        return Err(Error::Checksum { expected, actual });
    }
    if let Some(size) = release.exe_size {
        let got = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if got != size {
            let _ = std::fs::remove_file(&part);
            return Err(Error::Http(format!("size mismatch ({got} bytes, release says {size})")));
        }
    }
    let _ = std::fs::remove_file(&fin);
    std::fs::rename(&part, &fin).ctx(|| format!("stage {}", fin.display()))?;
    log::info!("staged {} ({actual})", fin.display());
    Ok(StagedUpdate { release: release.clone(), path: fin, sha256: actual })
}

/// Swaps the staged exe into the running exe's place (`MCAP.exe` -> `MCAP.exe.old`, new ->
/// `MCAP.exe`) and refreshes the uninstall entry when running from the standard install.
/// Re-verifies the checksum first. Returns the path of the replaced exe.
pub fn apply(staged: &StagedUpdate) -> Result<PathBuf> {
    let actual = crate::sha::sha256_file(&staged.path)?;
    if actual != staged.sha256 {
        return Err(Error::Checksum { expected: staged.sha256.clone(), actual });
    }
    let target = std::env::current_exe().ctx(|| "locate current exe".into())?;
    replace_exe(&target, &staged.path)?;
    let _ = std::fs::remove_file(&staged.path);
    let layout = Layout::user();
    if same_path(&target, &layout.exe_path())
        && let Err(e) = layout.update_registered_version(&staged.release.version.to_string())
    {
        log::warn!("could not update uninstall entry: {e}");
    }
    log::info!("applied update {} to {}", staged.release.version, target.display());
    Ok(target)
}

/// Relaunches the current exe with the same arguments and exits this process.
/// Flush/save application state before calling.
pub fn restart() -> Result<Infallible> {
    let exe = std::env::current_exe().ctx(|| "locate current exe".into())?;
    let mut cmd = Command::new(&exe);
    cmd.args(std::env::args_os().skip(1));
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().ctx(|| format!("relaunch {}", exe.display()))?;
    std::process::exit(0)
}

/// [`apply`] followed by [`restart`]. Only returns on error (the old exe is restored when the
/// swap fails).
pub fn apply_and_restart(staged: StagedUpdate) -> Result<Infallible> {
    apply(&staged)?;
    restart()
}

/// Deletes `MCAP.exe.old` (and other swap leftovers) next to the current exe plus stale
/// staged downloads. Runs on a background thread with retries, because right after a
/// restart the previous process may still be exiting. Call once at startup.
pub fn cleanup_old() -> std::thread::JoinHandle<()> {
    std::thread::spawn(|| {
        let Ok(exe) = std::env::current_exe() else { return };
        let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else { return };
        let name = name.to_string_lossy().into_owned();
        for attempt in 0..20 {
            let left: Vec<PathBuf> =
                swap_leftovers(dir, &name).into_iter().filter(|p| std::fs::remove_file(p).is_err()).collect();
            if left.is_empty() {
                break;
            }
            if attempt == 19 {
                log::warn!("could not remove {left:?}");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        let _ = std::fs::remove_dir_all(staging_dir());
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_swap_leftovers() {
        let dir = std::env::temp_dir().join(format!("mcap-leftover-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["MCAP.exe", "MCAP.exe.old", "MCAP.exe.old.1234", "MCAP.exe.new", "MCAP.exe.older", "notes.txt"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut names: Vec<String> = swap_leftovers(&dir, "MCAP.exe")
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["MCAP.exe.new", "MCAP.exe.old", "MCAP.exe.old.1234"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replace_exe_swaps_and_keeps_old_aside() {
        let dir = std::env::temp_dir().join(format!("mcap-replace-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("MCAP.exe");
        let src = dir.join("staged.exe");
        std::fs::write(&src, b"v1").unwrap();
        replace_exe(&target, &src).unwrap(); // fresh install
        assert_eq!(std::fs::read(&target).unwrap(), b"v1");
        std::fs::write(&src, b"v2").unwrap();
        {
            // Hold the target open without FILE_SHARE_DELETE, like a locked file.
            use std::os::windows::fs::OpenOptionsExt;
            let _lock = std::fs::OpenOptions::new().read(true).share_mode(0x1 /* READ only */).open(&target).unwrap();
            // Locked without delete sharing: replacement must fail cleanly and keep v1.
            assert!(replace_exe(&target, &src).is_err());
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"v1");
        replace_exe(&target, &src).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"v2");
        assert!(!dir.join("MCAP.exe.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
