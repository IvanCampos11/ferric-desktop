//! A job's counters, and the speed limit its fetchers share.

use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};

use parking_lot::Mutex;

use super::{limit, Kind, Phase};

/// Shared progress counters, updated by the engine and read by the UI.
pub struct Progress {
    pub(super) kind: Mutex<Kind>,
    pub(super) phase: Mutex<Phase>,
    pub(super) done: AtomicU64,
    pub(super) total: AtomicU64,
    pub(super) bytes_per_sec: AtomicU64,
    /// Verified bytes by source, for the whole job.
    pub(super) from_lan: AtomicU64,
    pub(super) from_server: AtomicU64,
    /// The job got as far as changing files.
    pub(super) touched: AtomicBool,
    limit: Arc<limit::Limiter>,
}

impl Progress {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::limited(Default::default())
    }

    pub(super) fn limited(limit: Arc<limit::Limiter>) -> Self {
        Self {
            touched: AtomicBool::new(false),
            limit,
            kind: Mutex::new(Kind::Install),
            phase: Mutex::new(Phase::Preparing),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            bytes_per_sec: AtomicU64::new(0),
            from_lan: AtomicU64::new(0),
            from_server: AtomicU64::new(0),
        }
    }

    pub fn touch_files(&self) {
        self.touched.store(true, Ordering::Relaxed);
    }

    pub fn limit(&self) -> &limit::Limiter {
        &self.limit
    }

    /// Counts a verified chunk or pack by where it came from.
    pub fn fetched(&self, n: u64, from_lan: bool) {
        let c = if from_lan {
            &self.from_lan
        } else {
            &self.from_server
        };
        c.fetch_add(n, Ordering::Relaxed);
    }

    pub fn set_phase(&self, phase: Phase, total: u64) {
        *self.phase.lock() = phase;
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn view_done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// (from the network, from the server)
    #[cfg(test)]
    pub fn view_sources(&self) -> (u64, u64) {
        (
            self.from_lan.load(Ordering::Relaxed),
            self.from_server.load(Ordering::Relaxed),
        )
    }

    // `fetch_update` is deprecated in newer Rust in favour of `try_update`,
    // which doesn't exist in our minimum version (1.84).
    #[allow(deprecated)]
    pub fn sub(&self, n: u64) {
        let _ = self
            .done
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |d| {
                Some(d.saturating_sub(n))
            });
    }
}
