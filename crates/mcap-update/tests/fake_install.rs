//! Exercises install -> shortcuts -> uninstall entry -> running detection -> uninstall against a
//! throwaway layout (temp dir + `HKCU\...\Uninstall\MCAP-test-<pid>`). Leaves nothing behind.
#![cfg(windows)]

use std::path::PathBuf;
use std::time::Duration;

use mcap_update::install::{self, Layout, UninstallOptions};

struct Cleanup(PathBuf, Layout);
impl Drop for Cleanup {
    fn drop(&mut self) {
        // Best effort even when an assertion failed half way.
        let _ = mcap_update::uninstall(&self.1, &UninstallOptions::default());
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fake_install_roundtrip() {
    let root = std::env::temp_dir().join(format!("mcap-fake-install-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let layout = Layout {
        install_dir: root.join("Programs").join("MCAP"),
        start_menu_shortcut: Some(root.join("StartMenu").join("MCAP.lnk")),
        desktop_shortcut: Some(root.join("Desktop").join("MCAP.lnk")),
        uninstall_key: format!("MCAP-test-{}", std::process::id()),
    };
    let _guard = Cleanup(root.clone(), layout.clone());

    // A real, runnable dummy "app": a copy of cmd.exe.
    let sysdir = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    let staged = root.join("staged.exe");
    std::fs::copy(sysdir.join("cmd.exe"), &staged).unwrap();

    assert!(!layout.is_installed());
    assert_eq!(layout.installed_version(), None);

    layout.install_exe(&staged).unwrap();
    layout.create_shortcuts().unwrap();
    layout.register("0.0.1-test").unwrap();

    let exe = layout.exe_path();
    assert!(layout.is_installed());
    for lnk in [&layout.start_menu_shortcut, &layout.desktop_shortcut].into_iter().flatten() {
        let target = install::shortcut_target(lnk).unwrap();
        // Compare canonical paths: TEMP may be an 8.3 short path (e.g. RUNNER~1 on CI).
        let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        assert_eq!(canon(&target), canon(&exe));
    }
    assert_eq!(layout.installed_version().as_deref(), Some("0.0.1-test"));
    assert_eq!(
        install::registered_value(&layout, "UninstallString").unwrap(),
        format!("\"{}\" --uninstall", exe.display())
    );
    assert_eq!(install::registered_value(&layout, "DisplayName").as_deref(), Some("MCAP"));

    // Reinstall over an existing copy while it is running (upgrade path).
    let mut child = std::process::Command::new(&exe)
        .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let pids = layout.running_instances();
    assert_eq!(pids, vec![child.id()], "running instance detection");
    assert!(!install::wait_for_exit(&pids, Duration::from_millis(200)));
    layout.install_exe(&staged).unwrap();
    assert!(exe.is_file());
    layout.update_registered_version("0.0.2-test").unwrap();
    assert_eq!(layout.installed_version().as_deref(), Some("0.0.2-test"));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(install::wait_for_exit(&pids, Duration::from_secs(5)));
    assert!(layout.running_instances().is_empty());

    mcap_update::uninstall(&layout, &UninstallOptions::default()).unwrap();
    assert!(!layout.install_dir.exists(), "install dir removed");
    assert!(!layout.start_menu_shortcut.as_ref().unwrap().exists());
    assert!(!layout.desktop_shortcut.as_ref().unwrap().exists());
    assert_eq!(layout.installed_version(), None, "uninstall entry removed");
}

#[test]
fn uninstall_refuses_odd_directories() {
    let layout = Layout {
        install_dir: std::env::temp_dir(),
        start_menu_shortcut: None,
        desktop_shortcut: None,
        uninstall_key: format!("MCAP-test-odd-{}", std::process::id()),
    };
    assert!(mcap_update::uninstall(&layout, &UninstallOptions::default()).is_err());
}
