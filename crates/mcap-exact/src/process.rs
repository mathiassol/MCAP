//! Child process plumbing: hidden console, kill-on-close job object, line capture.

use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// `CREATE_NO_WINDOW`: never flash a console window for java.exe.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// A Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: every process
/// assigned to it dies when the job handle is closed (including when our process crashes).
pub struct Job {
    #[cfg(windows)]
    h: windows_sys::Win32::Foundation::HANDLE,
}

unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new() -> Result<Job> {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::JobObjects::*;
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                anyhow::bail!("CreateJobObjectW failed: {}", std::io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let e = std::io::Error::last_os_error();
                windows_sys::Win32::Foundation::CloseHandle(h);
                anyhow::bail!("SetInformationJobObject failed: {e}");
            }
            Ok(Job { h })
        }
        #[cfg(not(windows))]
        Ok(Job {})
    }

    pub fn assign(&self, child: &Child) -> Result<()> {
        #[cfg(windows)]
        unsafe {
            use std::os::windows::io::AsRawHandle;
            let ok = windows_sys::Win32::System::JobObjects::AssignProcessToJobObject(
                self.h,
                child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            );
            if ok == 0 {
                anyhow::bail!("AssignProcessToJobObject failed: {}", std::io::Error::last_os_error());
            }
        }
        #[cfg(not(windows))]
        let _ = child;
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.h);
        }
    }
}

/// Total physical memory in MiB (0 if unknown).
pub fn total_ram_mb() -> u64 {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m: MEMORYSTATUSEX = std::mem::zeroed();
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) != 0 {
            return m.ullTotalPhys / (1024 * 1024);
        }
    }
    0
}

/// A running child process whose stdout+stderr lines are captured into a channel and a log file.
pub struct Proc {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    pub tail: Arc<Mutex<VecDeque<String>>>,
    _job: Job,
    pub log_path: PathBuf,
    pub started: Instant,
}

const TAIL_LINES: usize = 4000;

impl Proc {
    pub fn spawn(exe: &Path, args: &[String], cwd: &Path, log_path: &Path) -> Result<Proc> {
        let job = Job::new()?;
        let mut cmd = Command::new(exe);
        cmd.args(args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_window(&mut cmd);
        let mut child = cmd.spawn().with_context(|| format!("spawn {}", exe.display()))?;
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            return Err(e);
        }
        if let Some(p) = log_path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let log = Arc::new(Mutex::new(std::fs::File::create(log_path).ok()));
        let tail = Arc::new(Mutex::new(VecDeque::with_capacity(TAIL_LINES)));
        let (tx, rx) = channel();
        let out = child.stdout.take().unwrap();
        let err = child.stderr.take().unwrap();
        pump(out, tx.clone(), log.clone(), tail.clone());
        pump(err, tx, log, tail.clone());
        Ok(Proc {
            stdin: child.stdin.take(),
            child,
            lines: rx,
            tail,
            _job: job,
            log_path: log_path.to_path_buf(),
            started: Instant::now(),
        })
    }

    pub fn send(&mut self, line: &str) -> Result<()> {
        let s = self.stdin.as_mut().context("stdin closed")?;
        s.write_all(line.as_bytes())?;
        s.write_all(b"\n")?;
        s.flush()?;
        Ok(())
    }

    pub fn send_many(&mut self, lines: &[String]) -> Result<()> {
        let s = self.stdin.as_mut().context("stdin closed")?;
        let mut buf = String::new();
        for l in lines {
            buf.push_str(l);
            buf.push('\n');
        }
        s.write_all(buf.as_bytes())?;
        s.flush()?;
        Ok(())
    }

    /// Next output line, waiting at most `d`.
    pub fn recv(&self, d: Duration) -> Option<String> {
        self.lines.recv_timeout(d).ok()
    }

    pub fn try_recv(&self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Wait up to `d` for exit; kill afterwards.
    pub fn wait_or_kill(&mut self, d: Duration) -> Option<ExitStatus> {
        let t = Instant::now();
        while t.elapsed() < d {
            while self.lines.try_recv().is_ok() {}
            if let Some(s) = self.exited() {
                return Some(s);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        self.child.wait().ok()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn tail_text(&self) -> String {
        let t = self.tail.lock().unwrap();
        let mut s = String::new();
        for l in t.iter() {
            s.push_str(l);
            s.push('\n');
        }
        s
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if self.exited().is_none() {
            self.kill();
        }
    }
}

fn pump(
    r: impl std::io::Read + Send + 'static,
    tx: Sender<String>,
    log: Arc<Mutex<Option<std::fs::File>>>,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    std::thread::Builder::new()
        .name("mcap-exact-pipe".into())
        .spawn(move || {
            let mut r = BufReader::new(r);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string();
                if let Some(f) = log.lock().unwrap().as_mut() {
                    let _ = writeln!(f, "{line}");
                }
                {
                    let mut t = tail.lock().unwrap();
                    if t.len() >= TAIL_LINES {
                        t.pop_front();
                    }
                    t.push_back(line.clone());
                }
                let _ = tx.send(line);
            }
        })
        .expect("spawn pipe thread");
}

/// Run a command to completion (hidden, in a kill-on-close job), capturing output to `log_path`.
pub fn run_to_end(exe: &Path, args: &[String], cwd: &Path, log_path: &Path, timeout: Duration) -> Result<(bool, String)> {
    let mut p = Proc::spawn(exe, args, cwd, log_path)?;
    let t = Instant::now();
    loop {
        while p.try_recv().is_some() {}
        if let Some(s) = p.exited() {
            // let pipes drain
            std::thread::sleep(Duration::from_millis(200));
            return Ok((s.success(), p.tail_text()));
        }
        if t.elapsed() > timeout {
            p.kill();
            return Ok((false, format!("timed out after {:?}\n{}", timeout, p.tail_text())));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
