//! Tiny opt-in stage profiler (set `MCAP_WG_PROF=1`); used by the verify example.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

pub const STAGES: [&str; 8] = ["biomes", "aquifer_init", "final_density", "column_max", "prefill", "columns", "surface_rules", "other"];
static NS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static ON: OnceLock<bool> = OnceLock::new();
static FORCE: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn enabled() -> bool {
    FORCE.load(Ordering::Relaxed) || *ON.get_or_init(|| std::env::var_os("MCAP_WG_PROF").is_some())
}

pub fn enable() {
    FORCE.store(true, Ordering::Relaxed);
}

pub struct Timer(Option<Instant>);

#[inline]
pub fn start() -> Timer {
    Timer(if enabled() { Some(Instant::now()) } else { None })
}

impl Timer {
    #[inline]
    pub fn lap(&mut self, stage: usize) {
        if let Some(t) = self.0 {
            let now = Instant::now();
            NS[stage].fetch_add((now - t).as_nanos() as u64, Ordering::Relaxed);
            self.0 = Some(now);
        }
    }
}

/// Accumulated nanoseconds per stage (and resets them).
pub fn take() -> Vec<(&'static str, u64)> {
    STAGES.iter().enumerate().map(|(i, n)| (*n, NS[i].swap(0, Ordering::Relaxed))).collect()
}
