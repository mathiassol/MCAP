//! MCAP-Setup.exe — always the same small binary; it never embeds the app. It looks up the
//! latest GitHub release, downloads + verifies `MCAP.exe`, installs it per-user to
//! `%LOCALAPPDATA%\Programs\MCAP`, creates shortcuts and the uninstall entry, then starts MCAP.
//!
//! Flags: `--silent` (no UI; exit code reports the result), `--no-launch`,
//! `--uninstall [--silent] [--purge]`. Log: `%LOCALAPPDATA%\MCAP\setup.log`.
//!
//! Exit codes: 0 ok, 1 error, 2 no release published, 3 offline, 4 checksum mismatch,
//! 1602 cancelled, 5 another setup is already running.
#![windows_subsystem = "windows"]

#[cfg(windows)]
mod flow;
#[cfg(windows)]
mod logger;
#[cfg(windows)]
mod ui;

#[cfg(not(windows))]
fn main() {
    eprintln!("MCAP-Setup only runs on Windows");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    logger::init();
    let args: Vec<String> = std::env::args().skip(1).map(|a| a.to_lowercase()).collect();
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let silent = has(&["--silent", "/silent", "/s", "-s", "--quiet", "/q"]);
    log::info!("MCAP-Setup {} args {:?}", env!("CARGO_PKG_VERSION"), args);

    if has(&["--help", "-h", "/?"]) {
        ui::message(
            "MCAP-Setup [--silent] [--no-launch]\n       MCAP-Setup --uninstall [--silent] [--purge]\n\n\
             Installs the latest MCAP for the current user (no admin rights needed).\n\
             Log: %LOCALAPPDATA%\\MCAP\\setup.log",
            false,
        );
        return;
    }
    if let Some(code) = mcap_update::handle_cli() {
        // `--uninstall` (shares the app's implementation).
        std::process::exit(code);
    }

    let Some(_single) = ui::SingleInstance::acquire() else {
        log::warn!("another MCAP-Setup is already running");
        if !silent {
            ui::focus_existing();
        }
        std::process::exit(5);
    };

    let opts = flow::Options { launch: !has(&["--no-launch"]) };
    let code = if silent { run_silent(opts) } else { ui::run(opts) };
    log::info!("exit code {code}");
    std::process::exit(code);
}

#[cfg(windows)]
struct SilentReporter;

#[cfg(windows)]
impl flow::Reporter for SilentReporter {
    fn headline(&self, text: &str) {
        log::info!("== {text}");
    }
    fn status(&self, text: &str, detail: &str) {
        // Download progress would flood the log; only record step changes.
        if !text.starts_with("Downloading") || detail.is_empty() {
            log::info!("{text} {detail}");
        }
    }
    fn progress(&self, _fraction: Option<f32>) {}
    fn wait_for_app(&self, layout: &mcap_update::Layout, pids: &[u32]) -> flow::AppDecision {
        log::info!("asking running MCAP to close");
        flow::silent_wait_for_app(layout, pids)
    }
}

#[cfg(windows)]
fn run_silent(opts: flow::Options) -> i32 {
    match flow::run(opts, &SilentReporter) {
        Ok(o) => {
            log::info!("{} (v{})", o.summary, o.version);
            0
        }
        Err(e) => {
            log::error!("setup failed: {e}");
            flow::exit_code(&e)
        }
    }
}
