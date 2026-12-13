//! Per-user install layout shared by MCAP-Setup.exe and MCAP.exe: paths, Start Menu /
//! Desktop shortcuts, the "Installed apps" uninstall entry, running-instance detection and
//! uninstall. Everything lives under the current user's profile and `HKCU`; no elevation.

use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IDYES, IsWindowVisible, MB_ICONERROR, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, GUID, Interface, PCWSTR, PWSTR};

use crate::error::{Error, IoContext, Result};
use crate::{APP_NAME, ASSET_EXE, PUBLISHER, REPO};

const UNINSTALL_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// Win32 `CREATE_NO_WINDOW` process creation flag.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where MCAP is (or will be) installed for the current user and what it registers.
///
/// [`Layout::user`] is the real layout; tests build a custom one pointing at a temp dir and a
/// throwaway uninstall key.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Directory holding `MCAP.exe`. Its last component must be `MCAP` (safety check for the
    /// recursive delete in [`uninstall`]).
    pub install_dir: PathBuf,
    pub start_menu_shortcut: Option<PathBuf>,
    pub desktop_shortcut: Option<PathBuf>,
    /// Subkey of `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall`.
    pub uninstall_key: String,
}

/// Options for [`uninstall`].
#[derive(Debug, Clone, Default)]
pub struct UninstallOptions {
    /// Also delete `%LOCALAPPDATA%\MCAP` (settings, caches, logs).
    pub remove_user_data: bool,
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.0 as *const c_void));
        Some(path)
    }
}

fn local_app_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir)
}

/// `%LOCALAPPDATA%\Programs\MCAP`
pub fn install_location() -> PathBuf {
    local_app_data().join("Programs").join(APP_NAME)
}

/// `%LOCALAPPDATA%\Programs\MCAP\MCAP.exe`
pub fn installed_exe() -> PathBuf {
    install_location().join(ASSET_EXE)
}

/// `%LOCALAPPDATA%\MCAP` — per-user data, settings and logs (kept on uninstall by default).
pub fn data_dir() -> PathBuf {
    local_app_data().join(APP_NAME)
}

fn normalize(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let s = abs.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    normalize(a) == normalize(b)
}

fn is_within(path: &Path, dir: &Path) -> bool {
    let (p, d) = (normalize(path), normalize(dir));
    p.len() > d.len() && p.starts_with(&d) && p.as_bytes()[d.len()] == b'\\'
}

impl Layout {
    /// The real per-user layout.
    pub fn user() -> Layout {
        let lnk = format!("{APP_NAME}.lnk");
        Layout {
            install_dir: install_location(),
            start_menu_shortcut: known_folder(&FOLDERID_Programs).map(|d| d.join(&lnk)),
            desktop_shortcut: known_folder(&FOLDERID_Desktop).map(|d| d.join(&lnk)),
            uninstall_key: APP_NAME.to_owned(),
        }
    }

    pub fn exe_path(&self) -> PathBuf {
        self.install_dir.join(ASSET_EXE)
    }

    pub fn is_installed(&self) -> bool {
        self.exe_path().is_file()
    }

    fn uninstall_subkey(&self) -> String {
        format!(r"{UNINSTALL_ROOT}\{}", self.uninstall_key)
    }

    /// `DisplayVersion` of the existing uninstall entry, if any.
    pub fn installed_version(&self) -> Option<String> {
        reg_get_string(&self.uninstall_subkey(), "DisplayVersion")
    }

    /// Copies `staged` to `MCAP.exe`, atomically replacing an existing copy. Works while the
    /// old copy is running (it is moved aside to `MCAP.exe.old`).
    pub fn install_exe(&self, staged: &Path) -> Result<()> {
        // Stale swap files from earlier upgrades (fails harmlessly if still in use).
        for p in swap_leftovers(&self.install_dir, ASSET_EXE) {
            let _ = std::fs::remove_file(p);
        }
        replace_exe(&self.exe_path(), staged)
    }

    /// Creates (or refreshes) the Start Menu and Desktop shortcuts.
    pub fn create_shortcuts(&self) -> Result<()> {
        let exe = self.exe_path();
        for lnk in [&self.start_menu_shortcut, &self.desktop_shortcut].into_iter().flatten() {
            create_shortcut(lnk, &exe, "", &self.install_dir, "MCAP")?;
        }
        Ok(())
    }

    /// Writes the "Installed apps" entry for `version`.
    pub fn register(&self, version: &str) -> Result<()> {
        let exe = self.exe_path();
        let exe_s = exe.display().to_string();
        let size_kb = std::fs::metadata(&exe).map(|m| m.len().div_ceil(1024)).unwrap_or(0);
        let key = RegKey::create(&self.uninstall_subkey())?;
        key.set_sz("DisplayName", APP_NAME)?;
        key.set_sz("DisplayVersion", version)?;
        key.set_sz("Publisher", PUBLISHER)?;
        key.set_sz("DisplayIcon", &format!("\"{exe_s}\",0"))?;
        key.set_sz("InstallLocation", &self.install_dir.display().to_string())?;
        key.set_sz("UninstallString", &format!("\"{exe_s}\" --uninstall"))?;
        key.set_sz("QuietUninstallString", &format!("\"{exe_s}\" --uninstall --silent"))?;
        key.set_sz("URLInfoAbout", &format!("https://github.com/{REPO}"))?;
        key.set_sz("HelpLink", &format!("https://github.com/{REPO}/issues"))?;
        key.set_sz("InstallDate", &today_yyyymmdd())?;
        key.set_dword("EstimatedSize", u32::try_from(size_kb).unwrap_or(u32::MAX))?;
        key.set_dword("NoModify", 1)?;
        key.set_dword("NoRepair", 1)?;
        Ok(())
    }

    /// Updates `DisplayVersion`/`EstimatedSize` after a self-update (only if registered).
    pub fn update_registered_version(&self, version: &str) -> Result<()> {
        if self.installed_version().is_none() {
            return Ok(());
        }
        let key = RegKey::create(&self.uninstall_subkey())?;
        key.set_sz("DisplayVersion", version)?;
        if let Ok(m) = std::fs::metadata(self.exe_path()) {
            key.set_dword("EstimatedSize", u32::try_from(m.len().div_ceil(1024)).unwrap_or(u32::MAX))?;
        }
        Ok(())
    }

    /// PIDs of processes running this layout's `MCAP.exe` (excluding the current process).
    pub fn running_instances(&self) -> Vec<u32> {
        running_instances(&self.exe_path())
    }
}

/// Local date as `YYYYMMDD` (the format "Installed apps" expects for `InstallDate`).
fn today_yyyymmdd() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}{:02}{:02}", t.wYear, t.wMonth, t.wDay)
}

/// `MCAP.exe.old`, `MCAP.exe.old.<pid>` and `MCAP.exe.new` files left by exe swaps in `dir`.
pub(crate) fn swap_leftovers(dir: &Path, exe_name: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let old = format!("{}.old", exe_name.to_lowercase());
    let new = format!("{}.new", exe_name.to_lowercase());
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            n == old || n.starts_with(&format!("{old}.")) || n == new
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Replacing the executable
// ---------------------------------------------------------------------------------------------

fn sibling(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Puts `source` at `target`. If `target` is locked because it is running, it is renamed to
/// `<target>.old` first (Windows allows renaming a running image) and the new file moved in.
pub(crate) fn replace_exe(target: &Path, source: &Path) -> Result<()> {
    let dir = target.parent().ok_or_else(|| Error::Os(format!("bad target {}", target.display())))?;
    std::fs::create_dir_all(dir).ctx(|| format!("create {}", dir.display()))?;
    let new = sibling(target, ".new");
    let _ = std::fs::remove_file(&new);
    std::fs::copy(source, &new).ctx(|| format!("copy to {}", new.display()))?;
    match std::fs::rename(&new, target) {
        Ok(()) => return Ok(()),
        Err(e) if !target.exists() => {
            let _ = std::fs::remove_file(&new);
            return Err(Error::Io(format!("move into {}", target.display()), e));
        }
        Err(e) => log::info!("direct replace of {} failed ({e}); moving it aside", target.display()),
    }
    let mut old = sibling(target, ".old");
    if old.exists() && std::fs::remove_file(&old).is_err() {
        // An earlier .old is still mapped by a process that has not exited yet.
        old = sibling(target, &format!(".old.{}", std::process::id()));
    }
    if let Err(e) = std::fs::rename(target, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(Error::Io(format!("{} is in use and cannot be replaced", target.display()), e));
    }
    if let Err(e) = std::fs::rename(&new, target) {
        let _ = std::fs::rename(&old, target);
        let _ = std::fs::remove_file(&new);
        return Err(Error::Io(format!("move into {}", target.display()), e));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Shortcuts (IShellLinkW)
// ---------------------------------------------------------------------------------------------

struct ComGuard(bool);
impl ComGuard {
    fn init() -> ComGuard {
        // S_OK / S_FALSE need balancing; RPC_E_CHANGED_MODE (already MTA) is fine to use as is.
        ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Writes a `.lnk` at `lnk` pointing at `target` (icon = the target's first icon).
pub fn create_shortcut(lnk: &Path, target: &Path, args: &str, workdir: &Path, description: &str) -> Result<()> {
    if let Some(dir) = lnk.parent() {
        std::fs::create_dir_all(dir).ctx(|| format!("create {}", dir.display()))?;
    }
    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(wide(target).as_ptr()))?;
        link.SetArguments(PCWSTR(wide(args).as_ptr()))?;
        link.SetWorkingDirectory(PCWSTR(wide(workdir).as_ptr()))?;
        link.SetDescription(PCWSTR(wide(description).as_ptr()))?;
        link.SetIconLocation(PCWSTR(wide(target).as_ptr()), 0)?;
        let file: IPersistFile = link.cast()?;
        file.Save(PCWSTR(wide(lnk).as_ptr()), true)?;
    }
    log::info!("shortcut {} -> {}", lnk.display(), target.display());
    Ok(())
}

/// Reads the target path stored in a `.lnk` (used by tests and diagnostics).
pub fn shortcut_target(lnk: &Path) -> Result<PathBuf> {
    use windows::Win32::System::Com::STGM_READ;
    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        file.Load(PCWSTR(wide(lnk).as_ptr()), STGM_READ)?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(PathBuf::from(OsString::from_wide(&buf[..len])))
    }
}

// ---------------------------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------------------------

struct RegKey(HKEY);

impl RegKey {
    fn create(subkey: &str) -> Result<RegKey> {
        let mut h = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(wide(subkey).as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut h,
                None,
            )
            .ok()?;
        }
        Ok(RegKey(h))
    }

    fn set_raw(&self, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Result<()> {
        unsafe { RegSetValueExW(self.0, PCWSTR(wide(name).as_ptr()), None, kind, Some(data)).ok()? };
        Ok(())
    }

    fn set_sz(&self, name: &str, value: &str) -> Result<()> {
        let w = wide(value);
        let bytes: Vec<u8> = w.iter().flat_map(|c| c.to_le_bytes()).collect();
        self.set_raw(name, REG_SZ, &bytes)
    }

    fn set_dword(&self, name: &str, value: u32) -> Result<()> {
        self.set_raw(name, REG_DWORD, &value.to_le_bytes())
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn reg_get_string(subkey: &str, value: &str) -> Option<String> {
    let (k, v) = (wide(subkey), wide(value));
    let mut buf = vec![0u16; 512];
    let mut bytes = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Reads a string value from this layout's uninstall entry (tests / diagnostics).
pub fn registered_value(layout: &Layout, value: &str) -> Option<String> {
    reg_get_string(&layout.uninstall_subkey(), value)
}

fn delete_uninstall_key(layout: &Layout) -> Result<()> {
    let sub = wide(layout.uninstall_subkey());
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr())) };
    // ERROR_FILE_NOT_FOUND (2): already gone.
    if rc.0 != 0 && rc.0 != 2 {
        return Err(Error::Os(format!("delete uninstall entry failed (error {})", rc.0)));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------------------------

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn process_image(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = [0u16; 32768];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
        Some(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
    }
}

/// PIDs of processes whose image is `exe` (case-insensitive full path), excluding ourselves.
pub fn running_instances(exe: &Path) -> Vec<u32> {
    let me = std::process::id();
    let name = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return pids };
        let snap = OwnedHandle(snap);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap.0, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let exe_name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            let pid = entry.th32ProcessID;
            if pid != me && exe_name == name && process_image(pid).is_some_and(|p| same_path(&p, exe)) {
                pids.push(pid);
            }
            ok = Process32NextW(snap.0, &mut entry).is_ok();
        }
    }
    pids
}

unsafe extern "system" fn close_windows_of(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let pids = unsafe { &*(lparam.0 as *const Vec<u32>) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    BOOL(1)
}

/// Politely asks the given processes to exit by sending `WM_CLOSE` to their visible
/// top-level windows (the app gets a chance to save / prompt).
pub fn request_close(pids: &[u32]) {
    let pids: Vec<u32> = pids.to_vec();
    unsafe {
        let _ = EnumWindows(Some(close_windows_of), LPARAM(&pids as *const Vec<u32> as isize));
    }
}

/// Waits until all `pids` have exited; returns `false` on timeout.
pub fn wait_for_exit(pids: &[u32], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    for &pid in pids {
        let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else { continue };
        let h = OwnedHandle(h);
        let left = deadline.saturating_duration_since(Instant::now());
        if unsafe { WaitForSingleObject(h.0, left.as_millis().min(u32::MAX as u128 - 1) as u32) } != WAIT_OBJECT_0 {
            return false;
        }
    }
    true
}

/// Starts `exe` detached from us, with its own directory as working directory.
pub fn launch(exe: &Path, args: &[&str]) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.spawn().ctx(|| format!("start {}", exe.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Uninstall
// ---------------------------------------------------------------------------------------------

/// Refuses to recursively delete anything that does not look like an MCAP install dir.
fn check_removable(dir: &Path) -> Result<()> {
    let ok = dir.is_absolute()
        // Prefix + root + at least two normal components (never `C:\MCAP` or a drive root).
        && dir.components().count() >= 4
        && dir.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(APP_NAME));
    if ok {
        Ok(())
    } else {
        Err(Error::Os(format!("refusing to remove unexpected directory {}", dir.display())))
    }
}

/// Deletes `dir` from a detached `cmd.exe` once this process has had time to exit
/// (a running image cannot delete its own directory).
pub fn schedule_dir_removal(dir: &Path) -> Result<()> {
    check_removable(dir)?;
    let d = dir.display().to_string();
    if d.contains('"') {
        return Err(Error::Os("invalid path".into()));
    }
    // `ping` as a portable sleep (`timeout` fails without an interactive console); second
    // attempt in case the process took longer to exit.
    let script = format!(
        "/d /s /c \"ping -n 3 127.0.0.1 >nul & rmdir /s /q \"{d}\" & if exist \"{d}\" (ping -n 6 127.0.0.1 >nul & rmdir /s /q \"{d}\")\""
    );
    let sysroot = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    Command::new(sysroot.join("System32").join("cmd.exe"))
        .raw_arg(&script)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ctx(|| "start cleanup helper".into())?;
    log::info!("scheduled removal of {d}");
    Ok(())
}

/// Removes shortcuts, the uninstall entry and the install directory (deferred via
/// [`schedule_dir_removal`] when the current process runs from inside it).
pub fn uninstall(layout: &Layout, opts: &UninstallOptions) -> Result<()> {
    check_removable(&layout.install_dir)?;
    log::info!("uninstalling from {}", layout.install_dir.display());
    for lnk in [&layout.start_menu_shortcut, &layout.desktop_shortcut].into_iter().flatten() {
        match std::fs::remove_file(lnk) {
            Ok(()) => log::info!("removed {}", lnk.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("could not remove {}: {e}", lnk.display()),
        }
    }
    delete_uninstall_key(layout)?;
    if opts.remove_user_data {
        let _ = std::fs::remove_dir_all(data_dir());
    }
    if !layout.install_dir.exists() {
        return Ok(());
    }
    let running_inside = std::env::current_exe().is_ok_and(|me| is_within(&me, &layout.install_dir));
    if !running_inside && std::fs::remove_dir_all(&layout.install_dir).is_ok() {
        log::info!("removed {}", layout.install_dir.display());
        return Ok(());
    }
    schedule_dir_removal(&layout.install_dir)
}

fn message_box(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let (t, c) = (wide(text), wide(APP_NAME));
    unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), PCWSTR(c.as_ptr()), style | MB_SETFOREGROUND).0 }
}

/// Handles `--uninstall [--silent] [--purge]` (the registered `UninstallString`).
///
/// Returns `None` when the flag is absent; otherwise performs the uninstall and returns the
/// process exit code. Call it first thing in `main`.
pub fn handle_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).map(|a| a.to_lowercase()).collect();
    if !args.iter().any(|a| a == "--uninstall") {
        return None;
    }
    let silent = args.iter().any(|a| a == "--silent" || a == "/s" || a == "/silent");
    let opts = UninstallOptions { remove_user_data: args.iter().any(|a| a == "--purge") };
    Some(run_uninstall(&Layout::user(), silent, &opts))
}

fn run_uninstall(layout: &Layout, silent: bool, opts: &UninstallOptions) -> i32 {
    if !silent
        && message_box("Remove MCAP from this computer?\n\nYour worlds and settings are kept.", MB_YESNO | MB_ICONQUESTION)
            != IDYES.0
    {
        return 1;
    }
    let others = layout.running_instances();
    if !others.is_empty() {
        request_close(&others);
        if !wait_for_exit(&others, Duration::from_secs(15)) {
            if !silent {
                message_box("MCAP is still running. Close it and try again.", MB_ICONERROR);
            }
            return 1;
        }
    }
    match uninstall(layout, opts) {
        Ok(()) => {
            if !silent {
                message_box("MCAP was uninstalled.", MB_ICONINFORMATION);
            }
            0
        }
        Err(e) => {
            log::error!("uninstall failed: {e}");
            if !silent {
                message_box(&format!("Uninstall failed: {e}"), MB_ICONERROR);
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers() {
        assert!(same_path(Path::new(r"C:\A\b\MCAP.exe"), Path::new(r"c:/a/B/mcap.EXE")));
        assert!(is_within(Path::new(r"C:\x\MCAP\MCAP.exe"), Path::new(r"C:\x\MCAP\")));
        assert!(!is_within(Path::new(r"C:\x\MCAPS\MCAP.exe"), Path::new(r"C:\x\MCAP")));
        assert!(check_removable(Path::new(r"C:\Users\u\AppData\Local\Programs\MCAP")).is_ok());
        assert!(check_removable(Path::new(r"C:\MCAP")).is_err());
        assert!(check_removable(Path::new(r"C:\Users\u\AppData")).is_err());
        assert!(check_removable(Path::new(r"MCAP")).is_err());
        assert_eq!(today_yyyymmdd().len(), 8);
    }
}
