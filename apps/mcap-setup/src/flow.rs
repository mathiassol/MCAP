//! The install sequence, independent of how progress is shown (window or silent).

use std::time::Duration;

use mcap_update::install::{self, Layout};
use mcap_update::{Error, Version};

/// What to do while the installed MCAP.exe is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppDecision {
    /// It has exited; install normally.
    Closed,
    /// Install anyway (the running exe is moved aside) and do not relaunch.
    InstallAlongside,
    Cancel,
}

pub trait Reporter: Sync {
    /// Headline: what is happening overall ("Installing MCAP 0.2.0").
    fn headline(&self, text: &str);
    /// Current step plus optional detail line.
    fn status(&self, text: &str, detail: &str);
    /// `Some(0..=1)` determinate, `None` indeterminate.
    fn progress(&self, fraction: Option<f32>);
    /// Called when MCAP is running from the install dir; blocks until decided.
    fn wait_for_app(&self, layout: &Layout, pids: &[u32]) -> AppDecision;
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub launch: bool,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub version: Version,
    pub launched: bool,
    pub summary: String,
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

pub fn run(opts: Options, rep: &dyn Reporter) -> Result<Outcome, Error> {
    let layout = Layout::user();
    log::info!(
        "setup {} starting; install dir {}",
        env!("CARGO_PKG_VERSION"),
        layout.install_dir.display()
    );
    rep.headline("Setup");
    rep.status("Checking for the latest version…", "github.com/mathiassol/MCAP");
    rep.progress(None);
    let release = mcap_update::latest_release()?;

    let previous = layout
        .is_installed()
        .then(|| layout.installed_version())
        .flatten()
        .and_then(|v| Version::parse(&v));
    let verb = match &previous {
        Some(p) if *p == release.version => "Reinstalling",
        Some(p) if *p < release.version => "Updating",
        _ => "Installing",
    };
    let target = release.version.to_string();
    match &previous {
        Some(p) if verb == "Updating" => rep.headline(&format!("Updating {p} → {target}")),
        _ => rep.headline(&format!("{verb} {target}")),
    }
    log::info!("{verb} MCAP {target} (previous: {previous:?}) from {:?} source", release.source);

    rep.status(&format!("Downloading MCAP {target}"), "");
    let mut last_pct = u32::MAX;
    let staged = mcap_update::download_and_stage(&release, |done, total| {
        let frac = total.filter(|&t| t > 0).map(|t| (done as f64 / t as f64).min(1.0) as f32);
        let pct = frac.map_or(done as u32 / (256 * 1024), |f| (f * 1000.0) as u32);
        if pct != last_pct {
            last_pct = pct;
            let detail = match total {
                Some(t) => format!("{} of {}", mb(done), mb(t)),
                None => mb(done),
            };
            rep.status(&format!("Downloading MCAP {target}"), &detail);
            rep.progress(frac);
        }
    })?;
    rep.status("Download verified", &format!("SHA-256 {}…", &staged.sha256[..16]));

    let mut launch = opts.launch;
    let pids = layout.running_instances();
    if !pids.is_empty() {
        log::info!("MCAP is running (pids {pids:?})");
        match rep.wait_for_app(&layout, &pids) {
            AppDecision::Closed => log::info!("running instances closed"),
            AppDecision::InstallAlongside => {
                log::warn!("MCAP still running; replacing exe in place, not relaunching");
                launch = false;
            }
            AppDecision::Cancel => {
                let _ = std::fs::remove_file(&staged.path);
                return Err(Error::Cancelled);
            }
        }
    }

    rep.status(&format!("{verb} MCAP {target}"), &layout.install_dir.display().to_string());
    rep.progress(None);
    let installed = layout.install_exe(&staged.path);
    let _ = std::fs::remove_file(&staged.path);
    installed?;
    layout.create_shortcuts()?;
    layout.register(&target)?;
    log::info!("installed {} to {}", target, layout.exe_path().display());

    let mut launched = false;
    if launch {
        rep.status("Starting MCAP…", "");
        match install::launch(&layout.exe_path(), &[]) {
            Ok(()) => launched = true,
            Err(e) => log::warn!("could not start MCAP: {e}"),
        }
    }
    rep.progress(Some(1.0));
    let summary = match verb {
        "Updating" => format!("MCAP was updated to {target}."),
        "Reinstalling" => format!("MCAP {target} was reinstalled."),
        _ => format!("MCAP {target} is installed."),
    };
    Ok(Outcome { version: release.version, launched, summary })
}

/// Non-interactive policy for a running app: ask it to close, wait, then install alongside.
pub fn silent_wait_for_app(layout: &Layout, pids: &[u32]) -> AppDecision {
    install::request_close(pids);
    if install::wait_for_exit(pids, Duration::from_secs(30)) && layout.running_instances().is_empty() {
        AppDecision::Closed
    } else {
        AppDecision::InstallAlongside
    }
}

/// Process exit code for an error (documented in scripts/RELEASING.md).
pub fn exit_code(e: &Error) -> i32 {
    match e {
        Error::NoRelease => 2,
        Error::Offline(_) => 3,
        Error::Checksum { .. } => 4,
        Error::Cancelled => 1602,
        _ => 1,
    }
}
