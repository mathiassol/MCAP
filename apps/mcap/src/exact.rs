//! Bridge between the real-game server session (mcap-exact) and the map / 3D view.
//!
//! Finished real-game chunks are summarised on a background thread and persisted in the
//! world store, so the map can show them forever after (even without the server running).

use crate::store::WorldStore;
use crate::summary::{Colorizer, summarize};
use crate::world_view::ExactChunks;
use mcap_core::ChunkColumn;
use mcap_exact::{ExactEvent, ExactOptions, ExactSession, ServerSpec};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

pub struct ExactBridge {
    pub session: ExactSession,
    dim: RwLock<String>,
    store: RwLock<Arc<WorldStore>>,
    scan_from: RwLock<Option<i32>>,
    requested: Mutex<HashSet<(i32, i32)>>,
    ready: Mutex<HashSet<(i32, i32)>>,
    chunks: Mutex<HashMap<(i32, i32), Arc<ChunkColumn>>>,
    new_ready: Mutex<Vec<(i32, i32)>>,
    ingested: Mutex<Vec<(i32, i32)>>,
    ingest_tx: crossbeam_channel::Sender<(String, Vec<(i32, i32)>)>,
    colorize: Arc<Colorizer>,
    pub status: Mutex<Status>,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub line: String,
    pub ready: bool,
    pub failed: Option<String>,
    pub excluded: Vec<String>,
    pub fallback: Option<String>,
    pub chunks_ready: usize,
    pub busy: bool,
}

pub fn spec_for(profile: Option<&mcap_profiles::Profile>, mc_version: &str, world: Option<&mcap_profiles::WorldInfo>) -> ServerSpec {
    let Some(p) = profile else { return ServerSpec::vanilla(mc_version) };
    let loader = match p.loader {
        mcap_profiles::Loader::Vanilla => mcap_exact::Loader::Vanilla,
        mcap_profiles::Loader::Fabric => mcap_exact::Loader::Fabric,
        mcap_profiles::Loader::Quilt => mcap_exact::Loader::Quilt,
        mcap_profiles::Loader::Forge => mcap_exact::Loader::Forge,
        mcap_profiles::Loader::NeoForge => mcap_exact::Loader::NeoForge,
    };
    let mut datapacks = p.datapacks.clone();
    if let Some(w) = world {
        datapacks.extend(w.datapacks.iter().cloned());
    }
    let cfg = p.game_dir.join("config");
    ServerSpec {
        mc_version: p.mc_version.clone(),
        loader,
        loader_version: p.loader_version.clone(),
        mod_jars: p.mods.iter().filter(|m| m.enabled && m.nested.is_none()).map(|m| m.path.clone()).collect(),
        datapacks,
        config_dir: cfg.is_dir().then_some(cfg),
        java: None,
    }
}

impl ExactBridge {
    pub fn start(
        spec: ServerSpec,
        seed: i64,
        colorize: Arc<Colorizer>,
        dim: &str,
        store: Arc<WorldStore>,
        scan_from: Option<i32>,
    ) -> anyhow::Result<Arc<ExactBridge>> {
        let session = ExactSession::start(spec, seed, ExactOptions::default())?;
        let (ingest_tx, ingest_rx) = crossbeam_channel::unbounded::<(String, Vec<(i32, i32)>)>();
        let b = Arc::new(ExactBridge {
            session,
            dim: RwLock::new(dim.to_string()),
            store: RwLock::new(store),
            scan_from: RwLock::new(scan_from),
            requested: Mutex::new(HashSet::new()),
            ready: Mutex::new(HashSet::new()),
            chunks: Mutex::new(HashMap::new()),
            new_ready: Mutex::new(Vec::new()),
            ingested: Mutex::new(Vec::new()),
            ingest_tx,
            colorize,
            status: Mutex::new(Status { line: "Starting the game server…".into(), busy: true, ..Default::default() }),
        });
        let weak: Weak<ExactBridge> = Arc::downgrade(&b);
        std::thread::Builder::new()
            .name("exact-ingest".into())
            .spawn(move || {
                while let Ok((dim, list)) = ingest_rx.recv() {
                    let Some(b) = weak.upgrade() else { break };
                    b.ingest(&dim, list);
                }
            })
            .expect("spawn ingest");
        Ok(b)
    }

    /// Switch the dimension the bridge serves (the server keeps running).
    pub fn set_dimension(&self, dim: &str, store: Arc<WorldStore>, scan_from: Option<i32>) {
        *self.dim.write() = dim.to_string();
        *self.store.write() = store;
        *self.scan_from.write() = scan_from;
        self.requested.lock().clear();
        self.ready.lock().clear();
        self.chunks.lock().clear();
        self.new_ready.lock().clear();
    }

    fn ingest(&self, dim: &str, list: Vec<(i32, i32)>) {
        if *self.dim.read() != dim {
            return;
        }
        let scan = *self.scan_from.read();
        let mut sums = Vec::with_capacity(list.len());
        let mut done = Vec::with_capacity(list.len());
        for (cx, cz) in list {
            let Some(c) = self.session.read_chunk_in(dim, cx, cz) else { continue };
            sums.push(((cx, cz), Arc::new(summarize(&c, &*self.colorize, scan))));
            let mut m = self.chunks.lock();
            if m.len() > 4096 {
                m.clear();
            }
            m.insert((cx, cz), Arc::new(c));
            done.push((cx, cz));
        }
        if sums.is_empty() {
            return;
        }
        self.store.read().exact.put_many(sums);
        self.ready.lock().extend(done.iter().copied());
        self.new_ready.lock().extend(done.iter().copied());
        self.ingested.lock().extend(done);
    }

    /// Drain session events (UI thread). Cheap: chunk decoding happens on the ingest thread.
    pub fn pump(&self) {
        let mut st = self.status.lock();
        for e in self.session.poll_events() {
            match e {
                ExactEvent::Downloading { what, pct } => st.line = format!("Downloading {what} {:.0}%", pct * 100.0),
                ExactEvent::Installing(w) => st.line = format!("Installing {w}"),
                ExactEvent::Starting { attempt } => {
                    st.line = if attempt > 1 { format!("Starting server (attempt {attempt})") } else { "Starting the game server…".into() }
                }
                ExactEvent::Ready => {
                    st.ready = true;
                    st.busy = false;
                    st.line = "Server ready".into();
                }
                ExactEvent::Generating { done, total } => {
                    st.busy = done < total;
                    st.line = format!("Generating {done}/{total} chunks");
                }
                ExactEvent::ChunksReady(v) => {
                    st.chunks_ready += v.len();
                    st.line = format!("{} real chunks", st.chunks_ready);
                    let _ = self.ingest_tx.send((self.dim.read().clone(), v));
                }
                ExactEvent::ModsExcluded(m) => st.excluded.extend(m),
                ExactEvent::Fallback(r) => st.fallback = Some(r),
                ExactEvent::Failed(e) => {
                    st.failed = Some(e);
                    st.busy = false;
                    st.line = "Exact mode failed".into();
                }
                ExactEvent::Stopped => st.line = "Server stopped".into(),
                _ => {}
            }
        }
    }

    /// Chunks whose summaries were persisted since the last call (for map refresh).
    pub fn take_ingested(&self) -> Vec<(i32, i32)> {
        std::mem::take(&mut *self.ingested.lock())
    }

    /// Leaving 3D: stop generating anything not yet started.
    pub fn stop_generating(&self) {
        self.session.cancel_pending();
        self.requested.lock().clear();
    }

    pub fn request_rect(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        let mut req = self.requested.lock();
        let mut missing = false;
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                if req.insert((cx, cz)) {
                    missing = true;
                }
            }
        }
        drop(req);
        if missing {
            let dim = self.dim.read().clone();
            self.session.request_area_in(&dim, cx0, cz0, cx1, cz1);
        }
    }
}

impl ExactChunks for ExactBridge {
    fn chunk(&self, cx: i32, cz: i32) -> Option<Arc<ChunkColumn>> {
        if let Some(c) = self.chunks.lock().get(&(cx, cz)) {
            return Some(c.clone());
        }
        if !self.ready.lock().contains(&(cx, cz)) {
            return None;
        }
        let dim = self.dim.read().clone();
        let c = Arc::new(self.session.read_chunk_in(&dim, cx, cz)?);
        self.chunks.lock().insert((cx, cz), c.clone());
        Some(c)
    }

    fn request(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        self.request_rect(cx0, cz0, cx1, cz1);
    }

    fn drain_new(&self) -> Vec<(i32, i32)> {
        std::mem::take(&mut *self.new_ready.lock())
    }
}
