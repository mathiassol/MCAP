//! Manual harness for the self-update swap and the uninstall hook, standing in for MCAP.exe.
//!
//!   fake_app.exe --update-from <staged.exe>   apply <staged.exe> over itself and restart
//!   fake_app.exe --uninstall [--silent]       the registered UninstallString path
//!
//! Every run appends a line to `fake_app.log` next to the exe.

use std::io::Write;
use std::path::PathBuf;

fn note(msg: &str) {
    let exe = std::env::current_exe().unwrap();
    let log = exe.with_file_name("fake_app.log");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
    writeln!(f, "[{}] {msg}", std::process::id()).unwrap();
}

fn main() {
    if let Some(code) = mcap_update::handle_cli() {
        std::process::exit(code);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    note(&format!("start args={args:?}"));
    let cleanup = mcap_update::cleanup_old();

    if let Some(i) = args.iter().position(|a| a == "--update-from") {
        let staged = PathBuf::from(&args[i + 1]);
        if staged.exists() {
            let sha = mcap_update::sha256_file(&staged).unwrap();
            let release = mcap_update::Release {
                tag: "v9.9.9".into(),
                version: mcap_update::Version::new(9, 9, 9),
                exe_url: String::new(),
                sha256_url: String::new(),
                setup_url: None,
                exe_size: None,
                html_url: String::new(),
                source: mcap_update::ReleaseSource::Api,
            };
            note("applying update and restarting");
            let err = mcap_update::apply_and_restart(mcap_update::StagedUpdate { release, path: staged, sha256: sha });
            note(&format!("apply failed: {err:?}"));
            std::process::exit(1);
        }
        note("restarted after update (staged file consumed)");
    }
    cleanup.join().unwrap();
    let old = std::env::current_exe().unwrap().with_file_name("MCAP.exe.old");
    note(&format!("cleanup done; MCAP.exe.old exists = {}", old.exists()));
}
