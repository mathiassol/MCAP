//! The long-lived server session: install, start (with the mod crash-retry loop),
//! chunk generation requests, shutdown.

use crate::install::{self, LaunchPlan};
use crate::java::{self, JavaInstall};
use crate::mods::{self, ModJar};
use crate::mojang::{self, VersionInfo};
use crate::process::{self, Proc};
use crate::util::{self, fwd};
use crate::world::WorldReader;
use crate::{EventCallback, ExactEvent, ExactOptions, Loader, ServerSpec, eula_accepted};
use anyhow::{Context, Result, anyhow, bail};
use mcap_core::ChunkColumn;
use std::collections::{HashMap, BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub enum SessionState {
    Preparing,
    Starting,
    Ready,
    Failed(String),
    Stopped,
}

/// What happened during the session (for diagnostics / UI).
#[derive(Clone, Debug, Default)]
pub struct SessionReport {
    pub java: Option<String>,
    /// e.g. `fabric 0.20.1`, `vanilla (fallback)`.
    pub server: Option<String>,
    pub instance_dir: Option<PathBuf>,
    pub world_dir: Option<PathBuf>,
    pub log_path: Option<PathBuf>,
    pub mods_total: usize,
    pub mods_loaded: usize,
    /// `"id (file): reason"` for every mod left out.
    pub excluded_mods: Vec<String>,
    pub missing_dependencies: Vec<String>,
    pub fallback: Option<String>,
    pub attempts: u32,
    pub xmx_mb: u32,
    /// Download/install/instance preparation time.
    pub prepare_time: Option<Duration>,
    /// Wall time of the successful server launch (process start -> "Done").
    pub launch_time: Option<Duration>,
    /// From `start()` to Ready.
    pub time_to_ready: Option<Duration>,
    pub chunks_generated: usize,
    pub generation_time: Duration,
}

enum Cmd {
    Area(String, i32, i32, i32, i32),
    Stop,
    /// Drop all queued (not yet started) chunk work.
    Clear,
}

struct Shared {
    state: Mutex<SessionState>,
    report: Mutex<SessionReport>,
    world: Mutex<Option<Arc<WorldReader>>>,
    ev_tx: Sender<ExactEvent>,
    callback: Option<EventCallback>,
}

impl Shared {
    fn emit(&self, e: ExactEvent) {
        if let Some(cb) = &self.callback {
            cb(&e);
        }
        let _ = self.ev_tx.send(e);
    }
    fn set_state(&self, s: SessionState) {
        *self.state.lock().unwrap() = s;
    }
    fn report(&self, f: impl FnOnce(&mut SessionReport)) {
        f(&mut self.report.lock().unwrap());
    }
}

/// One running (or starting) server for a `(ServerSpec, seed)`.
pub struct ExactSession {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    events: Mutex<Receiver<ExactEvent>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    spec: ServerSpec,
    seed: i64,
}

impl ExactSession {
    /// Start a session. Returns immediately; progress arrives as [`ExactEvent`]s.
    /// Fails fast if the EULA has not been accepted.
    pub fn start(spec: ServerSpec, seed: i64, opts: ExactOptions) -> Result<ExactSession> {
        if !eula_accepted(&opts.cache_root) {
            bail!("the Minecraft EULA has not been accepted (call accept_eula after the user agrees)");
        }
        mojang::ensure_known(&spec.mc_version)?;
        let (ev_tx, ev_rx) = channel();
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(SessionState::Preparing),
            report: Mutex::new(SessionReport::default()),
            world: Mutex::new(None),
            ev_tx,
            callback: opts.on_event.clone(),
        });
        let mut w = Worker {
            sh: shared.clone(),
            spec: spec.clone(),
            seed,
            opts,
            rx,
            pending: VecDeque::new(),
            stop: false,
            clear: false,
            t0: Instant::now(),
            proc: None,
        };
        let h = std::thread::Builder::new().name("mcap-exact-session".into()).spawn(move || w.run())?;
        Ok(ExactSession { shared, tx, events: Mutex::new(ev_rx), worker: Mutex::new(Some(h)), spec, seed })
    }

    pub fn spec(&self) -> &ServerSpec {
        &self.spec
    }
    pub fn seed(&self) -> i64 {
        self.seed
    }

    /// Queue generation of the inclusive chunk rectangle. Chunks already fully generated on
    /// disk are reported immediately via `ChunksReady`.
    pub fn request_area(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        self.request_area_in(crate::world::OVERWORLD, cx0, cz0, cx1, cz1);
    }

    /// Like [`Self::request_area`] for any dimension (e.g. `minecraft:the_nether`).
    pub fn request_area_in(&self, dim: &str, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        let _ = self.tx.send(Cmd::Area(dim.to_string(), cx0.min(cx1), cz0.min(cz1), cx0.max(cx1), cz0.max(cz1)));
    }

    /// Fully generated chunk of any dimension.
    pub fn read_chunk_in(&self, dim: &str, cx: i32, cz: i32) -> Option<ChunkColumn> {
        let w = self.shared.world.lock().unwrap().clone()?;
        w.read_full_chunk_in(dim, cx, cz)
    }

    pub fn is_chunk_full_in(&self, dim: &str, cx: i32, cz: i32) -> bool {
        self.shared.world.lock().unwrap().clone().is_some_and(|w| w.is_full_in(dim, cx, cz))
    }

    /// A fully generated chunk (`GenLevel::Full`) from the server's region files.
    pub fn read_chunk(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        let w = self.shared.world.lock().unwrap().clone()?;
        w.read_full_chunk(cx, cz)
    }

    /// Any chunk present on disk, including partially generated proto-chunks.
    pub fn read_chunk_any(&self, cx: i32, cz: i32) -> Option<ChunkColumn> {
        let w = self.shared.world.lock().unwrap().clone()?;
        w.read_chunk(cx, cz)
    }

    pub fn is_chunk_full(&self, cx: i32, cz: i32) -> bool {
        self.shared.world.lock().unwrap().clone().is_some_and(|w| w.is_full(cx, cz))
    }

    pub fn state(&self) -> SessionState {
        self.shared.state.lock().unwrap().clone()
    }

    pub fn report(&self) -> SessionReport {
        self.shared.report.lock().unwrap().clone()
    }

    /// Next event, waiting up to `timeout`. `None` on timeout or after the session ended
    /// and all events were consumed.
    pub fn recv_event(&self, timeout: Duration) -> Option<ExactEvent> {
        self.events.lock().unwrap().recv_timeout(timeout).ok()
    }

    pub fn poll_events(&self) -> Vec<ExactEvent> {
        self.events.lock().unwrap().try_iter().collect()
    }

    /// Stop the server (graceful `stop`, killed after a timeout) and wait for the worker.
    /// Stop generating: drop every queued chunk (batches already running finish).
    pub fn cancel_pending(&self) {
        let _ = self.tx.send(Cmd::Clear);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(h) = self.worker.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

impl Drop for ExactSession {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------------------------------

struct StartFailure {
    reason: String,
    text: String,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct InstanceState {
    /// file name -> reason
    excluded: BTreeMap<String, String>,
    fallback: Option<String>,
}

struct Worker {
    sh: Arc<Shared>,
    spec: ServerSpec,
    seed: i64,
    opts: ExactOptions,
    rx: Receiver<Cmd>,
    pending: VecDeque<(String, i32, i32, i32, i32)>,
    stop: bool,
    clear: bool,
    t0: Instant,
    proc: Option<Proc>,
}

struct Ctx {
    v: VersionInfo,
    java: JavaInstall,
    instance: PathBuf,
    world_name: String,
    world_dir: PathBuf,
    mods: Vec<ModJar>,
    enabled: Vec<bool>,
    xmx: u32,
    attempt: u32,
    _lock: std::fs::File,
}

const FATAL_MARKERS: &[&str] = &[
    "Failed to start the minecraft server",
    "This crash report has been saved to",
    "Encountered an unexpected exception",
    "Incompatible mods found!",
    "Mod resolution failed",
    "Failed to load datapacks, can't proceed with server load",
    "Loading errors encountered",
];

impl Worker {
    fn emit(&self, e: ExactEvent) {
        self.sh.emit(e);
    }

    fn run(&mut self) {
        let r = self.run_inner();
        if let Some(mut p) = self.proc.take() {
            let _ = p.send("stop");
            p.wait_or_kill(Duration::from_secs(90));
        }
        match r {
            Ok(()) => {
                self.sh.set_state(SessionState::Stopped);
                self.emit(ExactEvent::Stopped);
            }
            Err(e) => {
                let msg = format!("{e:#}");
                log::error!("exact session failed: {msg}");
                self.sh.set_state(SessionState::Failed(msg.clone()));
                self.emit(ExactEvent::Failed(msg));
            }
        }
    }

    /// Handle queued commands without blocking. Returns true when a stop was requested.
    fn pump_cmds(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(Cmd::Area(dim, a, b, c, d)) => self.pending.push_back((dim, a, b, c, d)),
                Ok(Cmd::Clear) => {
                    self.pending.clear();
                    self.clear = true;
                }
                Ok(Cmd::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.stop = true;
                    return true;
                }
                Err(_) => return self.stop,
            }
        }
    }

    fn run_inner(&mut self) -> Result<()> {
        let cache = self.opts.cache_root.clone();
        std::fs::create_dir_all(&cache)?;
        let sh = self.sh.clone();
        let emit = move |e: ExactEvent| sh.emit(e);

        // 1. Version + Java.
        let v = mojang::version_info(&cache, &self.spec.mc_version)?;
        let java = {
            let mut last = -1i32;
            java::ensure(&cache, v.java_major, self.spec.java.as_deref(), &mut |what, d, t| {
                let pct = t.filter(|t| *t > 0).map(|t| d as f32 / t as f32 * 100.0).unwrap_or(0.0);
                if pct as i32 != last {
                    last = pct as i32;
                    emit(ExactEvent::Downloading { what: what.to_string(), pct });
                }
            })?
        };
        self.sh.report(|r| r.java = Some(format!("Java {} ({}) {}", java.version, java.source, java.exe.display())));
        if self.pump_cmds() {
            return Ok(());
        }

        // 2. Mods: scan + static filter.
        let modded = self.spec.loader != Loader::Vanilla;
        let mods = if modded { mods::scan_all(&self.spec.mod_jars) } else { Vec::new() };

        // 3. Instance directory (per spec), world per seed.
        let key = spec_key(&self.spec, &mods);
        let name = format!("{}-{}-{:016x}", self.spec.mc_version, self.spec.loader.name(), key);
        let (instance, lock) = lock_instance(&cache.join("instances"), &name)?;
        let world_name = format!("world_{}", self.seed);
        let world_dir = instance.join(&world_name);
        let mut st: InstanceState = std::fs::read(instance.join("mcap_state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        let mut enabled = vec![true; mods.len()];
        let mut excluded_msgs = Vec::new();
        for (i, why) in mods::prefilter(&mods, self.spec.loader, &self.spec.mc_version) {
            // Wrong-loader jars are always dropped; client-only heuristics are optional.
            if !self.opts.static_filter && !why.starts_with("not a ") && !why.ends_with("-only mod") {
                continue;
            }
            enabled[i] = false;
            excluded_msgs.push(format!("{}: {why}", mods[i].label()));
        }
        for (i, m) in mods.iter().enumerate() {
            if enabled[i] {
                if let Some(why) = st.excluded.get(&m.file) {
                    enabled[i] = false;
                    excluded_msgs.push(format!("{}: {why} (remembered)", m.label()));
                }
            }
        }
        for (i, why) in mods::cascade(&mods, &enabled) {
            enabled[i] = false;
            excluded_msgs.push(format!("{}: {why}", mods[i].label()));
        }
        if !excluded_msgs.is_empty() {
            self.emit(ExactEvent::ModsExcluded(excluded_msgs.clone()));
        }
        let missing = mods::missing_deps(&mods, &enabled);
        let ram = process::total_ram_mb() as u32;
        let n_enabled = enabled.iter().filter(|e| **e).count();
        let xmx = self.opts.xmx_mb.unwrap_or_else(|| {
            let want = if n_enabled > 100 {
                8192
            } else if n_enabled > 0 {
                6144
            } else {
                4096
            };
            if ram == 0 { want } else { want.min((ram / 2).max(2048)) }
        });
        self.sh.report(|r| {
            r.instance_dir = Some(instance.clone());
            r.world_dir = Some(world_dir.clone());
            r.mods_total = mods.len();
            r.excluded_mods = excluded_msgs.clone();
            r.missing_dependencies = missing.clone();
            r.xmx_mb = xmx;
        });
        *self.sh.world.lock().unwrap() = Some(Arc::new(WorldReader::new(world_dir.clone())));

        let mut cx = Ctx { v, java, instance, world_name, world_dir, mods, enabled, xmx, attempt: 0, _lock: lock };

        // 4. Install the server.
        let mut fallback = st.fallback.clone().filter(|_| modded);
        let mut plan = if fallback.is_some() {
            install::install(&cache, &cx.v, Loader::Vanilla, None, &cx.java, &emit)?
        } else {
            match install::install(&cache, &cx.v, self.spec.loader, self.spec.loader_version.as_deref(), &cx.java, &emit) {
                Ok(p) => p,
                Err(e) if modded && self.opts.allow_vanilla_fallback => {
                    fallback = Some(format!("{} install failed: {e:#}", self.spec.loader.name()));
                    install::install(&cache, &cx.v, Loader::Vanilla, None, &cx.java, &emit)?
                }
                Err(e) => return Err(e),
            }
        };
        if let Some(f) = &fallback {
            self.emit(ExactEvent::Fallback(f.clone()));
        }
        let mut mod_packs = fallback.is_some();
        let mut vanilla_failures = 0;
        let mut dropped_packs: HashSet<String> = HashSet::new();
        self.sh.report(|r| {
            r.prepare_time = Some(self.t0.elapsed());
            r.fallback = fallback.clone();
        });

        // 5. Start, with the crash-retry loop.
        let proc = loop {
            if self.pump_cmds() {
                return Ok(());
            }
            cx.attempt += 1;
            let use_mods = fallback.is_none() && modded;
            self.prepare_instance(&cx, &plan, use_mods, mod_packs.then_some(&dropped_packs))?;
            self.sh.set_state(SessionState::Starting);
            self.emit(ExactEvent::Starting { attempt: cx.attempt });
            let loaded = if use_mods { cx.enabled.iter().filter(|e| **e).count() } else { 0 };
            self.sh.report(|r| {
                r.attempts = cx.attempt;
                r.mods_loaded = loaded;
                r.server = Some(match (&fallback, &plan.loader_version) {
                    (Some(_), _) => "vanilla (fallback)".to_string(),
                    (None, Some(lv)) => format!("{} {lv}", plan.loader.name()),
                    (None, None) => plan.loader.name().to_string(),
                });
            });
            match self.launch(&cx, &plan) {
                Ok(p) => break p,
                Err(f) => {
                    if self.stop {
                        return Ok(());
                    }
                    log::warn!("server start attempt {} failed: {}", cx.attempt, f.reason);
                    if plan.loader == Loader::Vanilla {
                        vanilla_failures += 1;
                        if mod_packs {
                            // Drop the extracted packs the registry errors point at; after a few
                            // rounds (or when nothing specific is named) drop them all.
                            let packs_dir = cx.world_dir.join("datapacks");
                            let ns: std::collections::HashMap<String, Vec<String>> = std::fs::read_dir(&packs_dir)
                                .map(|r| {
                                    r.flatten()
                                        .map(|e| e.file_name().to_string_lossy().into_owned())
                                        .filter(|n| n.starts_with("mcap_mod_"))
                                        .map(|n| {
                                            let v = mods::pack_namespaces(&packs_dir.join(&n));
                                            (n, v)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let bad = mods::bad_datapacks(&f.text, &ns);
                            if !bad.is_empty() && vanilla_failures < 6 && bad.len() < ns.len() {
                                self.emit(ExactEvent::Warning(format!(
                                    "vanilla server rejected extracted datapacks {bad:?}; retrying without them"
                                )));
                                dropped_packs.extend(bad);
                            } else {
                                mod_packs = false;
                                self.emit(ExactEvent::Warning(format!(
                                    "vanilla server rejected datapacks extracted from mods ({}); retrying without any",
                                    f.reason
                                )));
                            }
                            continue;
                        }
                        bail!("server failed to start: {}\n{}", f.reason, tail(&f.text, 30));
                    }
                    let culprits = mods::find_culprits(&f.text, &cx.mods, &cx.enabled);
                    if !culprits.is_empty() && cx.attempt < self.opts.max_attempts {
                        let mut msgs = Vec::new();
                        for (i, why) in &culprits {
                            cx.enabled[*i] = false;
                            let reason = format!("crashed the server: {why}");
                            st.excluded.insert(cx.mods[*i].file.clone(), reason.clone());
                            msgs.push(format!("{}: {reason}", cx.mods[*i].label()));
                        }
                        for (i, why) in mods::cascade(&cx.mods, &cx.enabled) {
                            cx.enabled[i] = false;
                            st.excluded.insert(cx.mods[i].file.clone(), why.clone());
                            msgs.push(format!("{}: {why}", cx.mods[i].label()));
                        }
                        save_state(&cx.instance, &st);
                        self.sh.report(|r| r.excluded_mods.extend(msgs.iter().cloned()));
                        self.emit(ExactEvent::ModsExcluded(msgs));
                        continue;
                    }
                    if !self.opts.allow_vanilla_fallback {
                        bail!("modded server failed to start: {}\n{}", f.reason, tail(&f.text, 30));
                    }
                    let why = if culprits.is_empty() {
                        format!("modded server failed and no culprit mod could be identified ({})", f.reason)
                    } else {
                        format!("modded server still failing after {} attempts ({})", cx.attempt, f.reason)
                    };
                    st.fallback = Some(why.clone());
                    save_state(&cx.instance, &st);
                    self.emit(ExactEvent::Fallback(why.clone()));
                    self.sh.report(|r| r.fallback = Some(why.clone()));
                    fallback = Some(why);
                    mod_packs = true;
                    plan = install::install(&cache, &cx.v, Loader::Vanilla, None, &cx.java, &emit)?;
                }
            }
        };
        self.proc = Some(proc);
        let _ = std::fs::write(cx.world_dir.join("mcap_ready"), "ok");
        self.after_ready(&cx)?;
        self.sh.set_state(SessionState::Ready);
        self.sh.report(|r| r.time_to_ready = Some(self.t0.elapsed()));
        self.emit(ExactEvent::Ready);

        // 6. Serve requests (nearest-to-latest-request first, small batches).
        self.serve(&cx)
    }

    fn check_alive(&mut self) -> Result<()> {
        let p = self.proc.as_mut().context("no server")?;
        while p.try_recv().is_some() {}
        if let Some(s) = p.exited() {
            let t = p.tail_text();
            self.proc = None;
            bail!("server exited unexpectedly ({s})\n{}", tail(&t, 20));
        }
        Ok(())
    }

    /// `mod_packs`: extract worldgen datapacks from mods, except the listed pack dir names.
    fn prepare_instance(&self, cx: &Ctx, plan: &LaunchPlan, use_mods: bool, mod_packs: Option<&HashSet<String>>) -> Result<()> {
        let inst = &cx.instance;
        // mods/
        let mods_dir = inst.join("mods");
        std::fs::create_dir_all(&mods_dir)?;
        let want: HashSet<String> = if use_mods && plan.loader != Loader::Vanilla {
            cx.mods.iter().zip(&cx.enabled).filter(|(_, e)| **e).map(|(m, _)| m.file.clone()).collect()
        } else {
            HashSet::new()
        };
        for e in std::fs::read_dir(&mods_dir)?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.file_type().map(|t| t.is_file()).unwrap_or(false) && !want.contains(&n) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        for (m, en) in cx.mods.iter().zip(&cx.enabled) {
            if *en && want.contains(&m.file) {
                util::sync_file(&m.path, &mods_dir.join(&m.file))?;
            }
        }
        // config/ (+ defaultconfigs/, kubejs/ next to it)
        if use_mods {
            if let Some(c) = &self.spec.config_dir {
                if c.is_dir() {
                    util::sync_dir(c, &inst.join("config"))?;
                    if let Some(root) = c.parent() {
                        for extra in ["defaultconfigs", "kubejs"] {
                            let d = root.join(extra);
                            if d.is_dir() {
                                util::sync_dir(&d, &inst.join(extra))?;
                            }
                        }
                    }
                }
            }
        }
        // A world left behind by a failed start (possibly with a different mod set) is discarded.
        if cx.world_dir.exists() && !cx.world_dir.join("mcap_ready").exists() {
            std::fs::remove_dir_all(&cx.world_dir).with_context(|| format!("remove {}", cx.world_dir.display()))?;
        }
        let packs = cx.world_dir.join("datapacks");
        std::fs::create_dir_all(&packs)?;
        for dp in &self.spec.datapacks {
            let Some(fname) = dp.file_name() else { continue };
            if dp.is_dir() {
                util::sync_dir(dp, &packs.join(fname))?;
            } else if dp.is_file() {
                util::sync_file(dp, &packs.join(fname))?;
            }
        }
        // Remove stale extracted mod packs, re-extract if requested.
        for e in std::fs::read_dir(&packs)?.flatten() {
            if e.file_name().to_string_lossy().starts_with("mcap_mod_") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        if let Some(dropped) = mod_packs {
            let fmt = mojang::data_pack_format(&plan.vanilla_jar).unwrap_or(48);
            for m in cx.mods.iter().filter(|m| m.worldgen_data) {
                let id = m.ids.first().cloned().unwrap_or_else(|| m.file.trim_end_matches(".jar").to_string());
                let id: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
                let name = format!("mcap_mod_{id}");
                if !dropped.contains(&name) {
                    let _ = mods::extract_worldgen_pack(m, &packs.join(name), fmt);
                }
            }
        }
        std::fs::write(inst.join("eula.txt"), "# Accepted by the user in MCAP (https://aka.ms/MinecraftEULA)\neula=true\n")?;
        Ok(())
    }

    fn write_properties(&self, cx: &Ctx, port: u16) -> Result<()> {
        let props = format!(
            "#Minecraft server properties (written by MCAP exact mode)\n\
             level-name={}\nlevel-seed={}\nlevel-type=minecraft\\:normal\ngenerate-structures=true\n\
             online-mode=false\nenforce-secure-profile=false\nprevent-proxy-connections=false\n\
             server-ip=127.0.0.1\nserver-port={port}\nmax-players=1\nview-distance=2\nsimulation-distance=2\n\
             spawn-protection=0\nsync-chunk-writes=false\nmax-tick-time=-1\npause-when-empty-seconds=-1\n\
             enable-status=false\nenable-query=false\nenable-rcon=false\nwhite-list=false\nlog-ips=false\n\
             enable-command-block=false\nmotd=MCAP exact generator\n",
            cx.world_name, self.seed
        );
        std::fs::write(cx.instance.join("server.properties"), props)?;
        Ok(())
    }

    fn launch(&mut self, cx: &Ctx, plan: &LaunchPlan) -> std::result::Result<Proc, StartFailure> {
        let fail = |reason: String, text: String| StartFailure { reason, text };
        let port = free_port().unwrap_or(25565);
        if let Err(e) = self.write_properties(cx, port) {
            return Err(fail(format!("{e:#}"), String::new()));
        }
        let mut args = vec![
            format!("-Xmx{}M", cx.xmx),
            format!("-Xms{}M", cx.xmx.min(1024)),
            "-XX:+UseG1GC".into(),
            "-XX:+ParallelRefProcEnabled".into(),
            "-XX:MaxGCPauseMillis=200".into(),
            "-Djava.awt.headless=true".into(),
            "-Dfile.encoding=UTF-8".into(),
            "-Dstdout.encoding=UTF-8".into(),
            "-Dstderr.encoding=UTF-8".into(),
            "-Dlog4j2.formatMsgNoLookups=true".into(),
            "-Dterminal.jline=false".into(),
            "-Dterminal.ansi=false".into(),
        ];
        args.extend(plan.args.iter().cloned());
        args.push("nogui".into());
        let logs = cx.instance.join("mcap-logs");
        let log_path = logs.join(format!("server-attempt-{}.log", cx.attempt));
        if cx.attempt == 1 {
            let _ = std::fs::remove_dir_all(&logs);
        }
        let _ = std::fs::write(
            cx.instance.join("mcap-launch.txt"),
            format!("{}\n{}", cx.java.exe.display(), args.join("\n")),
        );
        let crash_dir = cx.instance.join("crash-reports");
        let started_at = std::time::SystemTime::now();
        let t = Instant::now();
        let mut p = match Proc::spawn(&cx.java.exe, &args, &cx.instance, &log_path) {
            Ok(p) => p,
            Err(e) => return Err(fail(format!("{e:#}"), String::new())),
        };
        self.sh.report(|r| r.log_path = Some(log_path.clone()));
        let mut last_out = Instant::now();
        let mut fatal_at: Option<Instant> = None;
        let collect = |p: &Proc| {
            let mut s = p.tail_text();
            if let Some(cr) = newest_since(&crash_dir, started_at) {
                s.push_str("\n---- crash report ----\n");
                s.push_str(&std::fs::read_to_string(cr).unwrap_or_default());
            }
            s
        };
        loop {
            if self.pump_cmds() {
                let _ = p.send("stop");
                p.wait_or_kill(Duration::from_secs(30));
                return Err(fail("stopped".into(), String::new()));
            }
            if let Some(line) = p.recv(Duration::from_millis(200)) {
                last_out = Instant::now();
                if line.contains("Done (") && line.contains("help") {
                    self.sh.report(|r| r.launch_time = Some(t.elapsed()));
                    return Ok(p);
                }
                if fatal_at.is_none() && FATAL_MARKERS.iter().any(|m| line.contains(m)) {
                    fatal_at = Some(Instant::now());
                }
                while let Some(l) = p.try_recv() {
                    if l.contains("Done (") && l.contains("help") {
                        self.sh.report(|r| r.launch_time = Some(t.elapsed()));
                        return Ok(p);
                    }
                    if fatal_at.is_none() && FATAL_MARKERS.iter().any(|m| l.contains(m)) {
                        fatal_at = Some(Instant::now());
                    }
                }
            }
            if let Some(s) = p.exited() {
                std::thread::sleep(Duration::from_millis(300));
                while p.try_recv().is_some() {}
                return Err(fail(format!("server process exited ({s})"), collect(&p)));
            }
            if fatal_at.is_some_and(|f| f.elapsed() > Duration::from_secs(45)) {
                let text = collect(&p);
                p.kill();
                return Err(fail("server reported a fatal error and did not exit".into(), text));
            }
            if t.elapsed() > self.opts.start_timeout || last_out.elapsed() > Duration::from_secs(600) {
                let text = collect(&p);
                p.kill();
                return Err(fail(format!("server did not become ready within {:?}", t.elapsed()), text));
            }
        }
    }

    fn after_ready(&mut self, cx: &Ctx) -> Result<()> {
        let mut cmds: Vec<String> = Vec::new();
        let mc = &cx.v.id;
        if mojang::at_least(mc, (1, 20, 5)) {
            cmds.push("gamerule spawnChunkRadius 0".into());
        }
        for (k, val) in [
            ("randomTickSpeed", "0"),
            ("doDaylightCycle", "false"),
            ("doWeatherCycle", "false"),
            ("doMobSpawning", "false"),
            ("doFireTick", "false"),
            ("doPatrolSpawning", "false"),
            ("doTraderSpawning", "false"),
        ] {
            cmds.push(format!("gamerule {k} {val}"));
        }
        // Newer releases renamed game rules to snake_case ids.
        if mojang::at_least(mc, (1, 21, 11)) {
            for (k, val) in [
                ("spawn_chunk_radius", "0"),
                ("random_tick_speed", "0"),
                ("advance_time", "false"),
                ("advance_weather", "false"),
                ("spawn_mobs", "false"),
                ("fire_spread_radius_around_player", "0"),
            ] {
                cmds.push(format!("gamerule {k} {val}"));
            }
        }
        let p = self.proc.as_mut().context("no server")?;
        p.send_many(&cmds)?;
        Ok(())
    }

    /// Send `save-all flush` and wait until the server reports it saved.
    fn save_all(&mut self) -> Result<()> {
        let p = self.proc.as_mut().context("no server")?;
        p.send("save-all flush")?;
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(600) {
            if let Some(l) = p.recv(Duration::from_millis(200)) {
                if l.contains("Saved the game") {
                    return Ok(());
                }
            } else if let Some(s) = p.exited() {
                bail!("server exited during save ({s})");
            }
        }
        bail!("save-all flush timed out")
    }

    /// Generation scheduler. All requested chunks go into one pool of 4x4-chunk batches; the
    /// batch nearest to the most recent request is always forced next, so whatever the user is
    /// looking at right now generates first. Chunks already on disk are reported immediately.
    fn serve(&mut self, cx: &Ctx) -> Result<()> {
        const GROUP: i32 = 4;
        struct Group {
            dim: String,
            chunks: Vec<(i32, i32)>,
            bbox: (i32, i32, i32, i32),
            loaded: HashSet<(i32, i32)>,
            last_progress: Instant,
        }
        fn prefix(dim: &str) -> (String, String) {
            if dim == crate::world::OVERWORLD {
                (String::new(), "execute".to_string())
            } else {
                (format!("execute in {dim} run "), format!("execute in {dim}"))
            }
        }
        let w = self.sh.world.lock().unwrap().clone().context("no world")?;
        let use_execute = mojang::at_least(&cx.v.id, (1, 19, 4));
        let parallel = self.opts.parallel_batches.max(1);
        let mut queued: HashMap<(String, i32, i32), Vec<(i32, i32)>> = HashMap::new();
        let mut seen: HashSet<(String, i32, i32)> = HashSet::new();
        let mut focus: (String, f64, f64) = (crate::world::OVERWORLD.to_string(), 0.0, 0.0);
        let mut inflight: Vec<Group> = Vec::new();
        let mut poll_round = 0u64;
        let (mut done, mut total) = (0usize, 0usize);
        loop {
            if self.pump_cmds() {
                return Ok(());
            }
            if std::mem::take(&mut self.clear) {
                for chunks in queued.values() {
                    for &(x, z) in chunks {
                        seen.retain(|k| !(k.1 == x && k.2 == z));
                    }
                }
                queued.clear();
                total = done + inflight.iter().map(|g| g.chunks.len()).sum::<usize>();
            }
            // Absorb new requests; the newest one becomes the focus.
            while let Some((dim, x0, z0, x1, z1)) = self.pending.pop_front() {
                focus = (dim.clone(), (x0 + x1) as f64 / 2.0, (z0 + z1) as f64 / 2.0);
                let mut ready = Vec::new();
                for cz in z0..=z1 {
                    for cxx in x0..=x1 {
                        if seen.contains(&(dim.clone(), cxx, cz)) {
                            continue;
                        }
                        if w.is_full_in(&dim, cxx, cz) {
                            ready.push((cxx, cz));
                        } else {
                            seen.insert((dim.clone(), cxx, cz));
                            queued.entry((dim.clone(), cxx.div_euclid(GROUP), cz.div_euclid(GROUP))).or_default().push((cxx, cz));
                            total += 1;
                        }
                    }
                }
                if !ready.is_empty() {
                    self.emit(ExactEvent::ChunksReady(ready));
                }
            }
            // Force the batches nearest to the focus.
            while inflight.len() < parallel && !queued.is_empty() {
                let key = queued
                    .keys()
                    .min_by(|a, b| {
                        let d = |k: &(String, i32, i32)| {
                            let cxf = (k.1 * GROUP) as f64 + GROUP as f64 / 2.0;
                            let czf = (k.2 * GROUP) as f64 + GROUP as f64 / 2.0;
                            let dd = (cxf - focus.1).powi(2) + (czf - focus.2).powi(2);
                            if k.0 == focus.0 { dd } else { dd + 1e12 }
                        };
                        d(a).total_cmp(&d(b))
                    })
                    .cloned()
                    .unwrap();
                let chunks = queued.remove(&key).unwrap();
                let bbox = chunks.iter().fold((i32::MAX, i32::MAX, i32::MIN, i32::MIN), |b, &(x, z)| {
                    (b.0.min(x), b.1.min(z), b.2.max(x), b.3.max(z))
                });
                let (ex, _) = prefix(&key.0);
                self.proc.as_mut().context("no server")?.send(&format!(
                    "{ex}forceload add {} {} {} {}",
                    bbox.0 * 16,
                    bbox.1 * 16,
                    bbox.2 * 16 + 15,
                    bbox.3 * 16 + 15
                ))?;
                inflight.push(Group { dim: key.0, chunks, bbox, loaded: HashSet::new(), last_progress: Instant::now() });
            }
            if inflight.is_empty() {
                // Idle: wait for the next request.
                match self.rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(Cmd::Area(dim, a, b, c, d)) => self.pending.push_back((dim, a, b, c, d)),
                    Ok(Cmd::Clear) => self.pending.clear(),
                    Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        self.stop = true;
                        return Ok(());
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                self.check_alive()?;
                continue;
            }
            // Poll which forced chunks are fully loaded (entity-ticking == status full).
            poll_round += 1;
            let before: usize = inflight.iter().map(|g| g.loaded.len()).sum();
            if use_execute {
                let mut cmds = Vec::new();
                for g in &inflight {
                    let (_, ex_if) = prefix(&g.dim);
                    for &(x, z) in &g.chunks {
                        if !g.loaded.contains(&(x, z)) {
                            cmds.push(format!("{ex_if} if loaded {} 0 {} run say MCAPL {} {x} {z}", x * 16 + 8, z * 16 + 8, g.dim));
                        }
                    }
                }
                cmds.push(format!("say MCAPS {poll_round}"));
                let p = self.proc.as_mut().context("no server")?;
                p.send_many(&cmds)?;
                let t = Instant::now();
                let sentinel = format!("MCAPS {poll_round}");
                loop {
                    let Some(l) = p.recv(Duration::from_millis(200)) else {
                        if let Some(s) = p.exited() {
                            bail!("server exited during generation ({s})\n{}", tail(&p.tail_text(), 20));
                        }
                        if t.elapsed() > Duration::from_secs(120) {
                            break;
                        }
                        continue;
                    };
                    if l.contains(&sentinel) {
                        break;
                    }
                    if let Some(i) = l.find("MCAPL ") {
                        let mut it = l[i + 6..].split_whitespace();
                        let dim = it.next().unwrap_or("");
                        if let (Some(Ok(x)), Some(Ok(z))) = (it.next().map(str::parse::<i32>), it.next().map(str::parse::<i32>)) {
                            for g in inflight.iter_mut() {
                                if g.dim == dim && g.chunks.contains(&(x, z)) {
                                    g.loaded.insert((x, z));
                                }
                            }
                        }
                    }
                }
            } else {
                // Pre-1.19.4: no `execute if loaded`; poll the region files after saving.
                std::thread::sleep(Duration::from_secs(2));
                self.save_all()?;
                for g in inflight.iter_mut() {
                    for &(x, z) in &g.chunks {
                        if w.is_full_in(&g.dim, x, z) {
                            g.loaded.insert((x, z));
                        }
                    }
                }
            }
            let after: usize = inflight.iter().map(|g| g.loaded.len()).sum();
            if after != before {
                for g in inflight.iter_mut() {
                    g.last_progress = Instant::now();
                }
            }
            let stalled = inflight.iter().any(|g| g.last_progress.elapsed() > Duration::from_secs(300));
            let (complete, rest): (Vec<Group>, Vec<Group>) =
                inflight.into_iter().partition(|g| g.loaded.len() == g.chunks.len() || stalled);
            inflight = rest;
            if complete.is_empty() {
                std::thread::sleep(Duration::from_millis(if after == before { 80 } else { 20 }));
                continue;
            }
            self.save_all()?;
            let mut ready = Vec::new();
            for g in &complete {
                let (ex, _) = prefix(&g.dim);
                let (a, b, c, d) = g.bbox;
                self.proc.as_mut().context("no server")?.send(&format!(
                    "{ex}forceload remove {} {} {} {}",
                    a * 16,
                    b * 16,
                    c * 16 + 15,
                    d * 16 + 15
                ))?;
                for &(x, z) in &g.chunks {
                    if w.is_full_in(&g.dim, x, z) {
                        ready.push((x, z));
                    } else {
                        // Let a later request retry it.
                        seen.remove(&(g.dim.clone(), x, z));
                    }
                }
                done += g.chunks.len();
            }
            self.sh.report(|r| r.chunks_generated += ready.len());
            if !ready.is_empty() {
                self.emit(ExactEvent::ChunksReady(ready));
            }
            self.emit(ExactEvent::Generating { done: done.min(total), total });
        }
    }
}

fn tail(s: &str, n: usize) -> String {
    let v: Vec<&str> = s.lines().collect();
    v[v.len().saturating_sub(n)..].join("\n")
}

fn newest_since(dir: &Path, since: std::time::SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?.modified().ok()?;
            (m >= since).then(|| (m, e.path()))
        })
        .max_by_key(|(m, _)| *m)
        .map(|(_, p)| p)
}

fn free_port() -> Option<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    l.local_addr().ok().map(|a| a.port())
}

fn save_state(instance: &Path, st: &InstanceState) {
    if let Ok(b) = serde_json::to_vec_pretty(st) {
        let _ = std::fs::write(instance.join("mcap_state.json"), b);
    }
}

/// Hash of everything that changes what the server loads (not the seed: worlds are per seed).
fn spec_key(spec: &ServerSpec, mods: &[ModJar]) -> u64 {
    let mut s = format!("{}|{}|{:?}|", spec.mc_version, spec.loader.name(), spec.loader_version);
    let meta = |p: &Path| {
        std::fs::metadata(p)
            .map(|m| {
                let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
                format!("{}:{t}", m.len())
            })
            .unwrap_or_default()
    };
    let mut files: Vec<String> = mods.iter().map(|m| format!("{}={}", m.file, meta(&m.path))).collect();
    files.sort();
    s += &files.join(",");
    s += "|";
    for d in &spec.datapacks {
        s += &format!("{}={};", fwd(d), meta(d));
    }
    if let Some(c) = &spec.config_dir {
        s += &fwd(c);
    }
    util::fnv64(s.as_bytes())
}

/// Lock an instance dir for exclusive use (a second concurrent session with the same spec
/// gets its own sibling dir).
fn lock_instance(base: &Path, name: &str) -> Result<(PathBuf, std::fs::File)> {
    for k in 0..8 {
        let dir = if k == 0 { base.join(name) } else { base.join(format!("{name}-{k}")) };
        std::fs::create_dir_all(&dir)?;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            o.share_mode(0);
        }
        if let Ok(f) = o.open(dir.join(".lock")) {
            return Ok((dir, f));
        }
    }
    Err(anyhow!("could not lock an instance directory under {}", base.display()))
}
