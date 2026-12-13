//! Bridge between the real-game server session (mcap-exact) and the map / 3D view.

use crate::summary::{ChunkSummary, Colorizer, summarize};
use crate::tiles::ExactProvider;
use crate::world_view::ExactChunks;
use mcap_core::ChunkColumn;
use mcap_exact::{ExactEvent, ExactOptions, ExactSession, ServerSpec};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct ExactBridge {
    pub session: ExactSession,
    requested: Mutex<HashSet<(i32, i32)>>,
    summaries: Mutex<HashMap<(i32, i32), Arc<ChunkSummary>>>,
    chunks: Mutex<HashMap<(i32, i32), Arc<ChunkColumn>>>,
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
    pub fn start(spec: ServerSpec, seed: i64, colorize: Arc<Colorizer>) -> anyhow::Result<Arc<ExactBridge>> {
        let session = ExactSession::start(spec, seed, ExactOptions::default())?;
        Ok(Arc::new(ExactBridge {
            session,
            requested: Mutex::new(HashSet::new()),
            summaries: Mutex::new(HashMap::new()),
            chunks: Mutex::new(HashMap::new()),
            colorize,
            status: Mutex::new(Status { line: "Preparing server…".into(), ..Default::default() }),
        }))
    }

    /// Drain session events; returns newly completed chunks.
    pub fn pump(&self) -> Vec<(i32, i32)> {
        let mut ready = Vec::new();
        let mut st = self.status.lock();
        for e in self.session.poll_events() {
            match e {
                ExactEvent::Downloading { what, pct } => st.line = format!("Downloading {what} {:.0}%", pct * 100.0),
                ExactEvent::Installing(w) => st.line = format!("Installing {w}"),
                ExactEvent::Starting { attempt } => {
                    st.line = if attempt > 1 { format!("Starting server (attempt {attempt})") } else { "Starting server".into() }
                }
                ExactEvent::Ready => {
                    st.ready = true;
                    st.line = "Server ready".into();
                }
                ExactEvent::Generating { done, total } => st.line = format!("Generating {done}/{total} chunks"),
                ExactEvent::ChunksReady(v) => {
                    st.chunks_ready += v.len();
                    st.line = format!("{} exact chunks", st.chunks_ready);
                    ready.extend(v);
                }
                ExactEvent::ModsExcluded(m) => st.excluded.extend(m),
                ExactEvent::Fallback(r) => st.fallback = Some(r),
                ExactEvent::Warning(_) => {}
                ExactEvent::Failed(e) => {
                    st.failed = Some(e.clone());
                    st.line = "Exact mode failed".into();
                }
                ExactEvent::Stopped => st.line = "Server stopped".into(),
                #[allow(unreachable_patterns)]
                _ => {}
            }
        }
        ready
    }

    fn request_rect(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        let mut req = self.requested.lock();
        let mut missing = false;
        'outer: for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                if !req.contains(&(cx, cz)) {
                    missing = true;
                    break 'outer;
                }
            }
        }
        if !missing {
            return;
        }
        for cz in cz0..=cz1 {
            for cx in cx0..=cx1 {
                req.insert((cx, cz));
            }
        }
        drop(req);
        self.session.request_area(cx0, cz0, cx1, cz1);
    }

    fn full_chunk(&self, cx: i32, cz: i32) -> Option<Arc<ChunkColumn>> {
        if let Some(c) = self.chunks.lock().get(&(cx, cz)) {
            return Some(c.clone());
        }
        if !self.session.is_chunk_full(cx, cz) {
            return None;
        }
        let c = Arc::new(self.session.read_chunk(cx, cz)?);
        let mut m = self.chunks.lock();
        if m.len() > 6000 {
            m.clear();
        }
        m.insert((cx, cz), c.clone());
        Some(c)
    }
}

impl ExactProvider for ExactBridge {
    fn summary(&self, cx: i32, cz: i32) -> Option<Arc<ChunkSummary>> {
        if let Some(s) = self.summaries.lock().get(&(cx, cz)) {
            return Some(s.clone());
        }
        if !self.session.is_chunk_full(cx, cz) {
            return None;
        }
        let c = self.session.read_chunk(cx, cz)?;
        let s = Arc::new(summarize(&c, &*self.colorize));
        self.summaries.lock().insert((cx, cz), s.clone());
        Some(s)
    }

    fn request(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        self.request_rect(cx0, cz0, cx1, cz1);
    }
}

impl ExactChunks for ExactBridge {
    fn chunk(&self, cx: i32, cz: i32) -> Option<Arc<ChunkColumn>> {
        self.full_chunk(cx, cz)
    }

    fn request(&self, cx0: i32, cz0: i32, cx1: i32, cz1: i32) {
        self.request_rect(cx0, cz0, cx1, cz1);
    }
}
