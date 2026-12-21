//! Running uploads: phases, progress counters and the progress events.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UploadPhase {
    /// Reading and hashing the files to build the manifest.
    Hashing,
    /// Checking files are unchanged / asking the server what it's missing.
    Checking,
    Uploading,
    Finishing,
}

pub(super) struct Active {
    /// `PREPARING` until the server assigns the real id.
    pub(super) id: Mutex<String>,
    pub(super) title: String,
    pub(super) version_name: String,
    pub(super) source_dir: PathBuf,
    pub(super) cancel: CancellationToken,
    pub(super) phase: Mutex<UploadPhase>,
    /// Bytes hashed (while hashing) or sent (while uploading).
    pub(super) done: AtomicU64,
    /// What `done` counts towards in the current phase.
    pub(super) total: AtomicU64,
    pub(super) bytes_per_sec: AtomicU64,
}

impl Active {
    pub(super) fn new(
        id: &str,
        title: &str,
        version_name: &str,
        source_dir: &Path,
        phase: UploadPhase,
    ) -> Self {
        Self {
            id: Mutex::new(id.to_string()),
            title: title.to_string(),
            version_name: version_name.to_string(),
            source_dir: source_dir.to_path_buf(),
            cancel: CancellationToken::new(),
            phase: Mutex::new(phase),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            bytes_per_sec: AtomicU64::new(0),
        }
    }

    pub(super) fn set_phase(&self, phase: UploadPhase, total: u64) {
        *self.phase.lock() = phase;
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        self.bytes_per_sec.store(0, Ordering::Relaxed);
    }

    pub(super) fn progress(&self) -> UploadProgress {
        UploadProgress {
            id: self.id.lock().clone(),
            phase: *self.phase.lock(),
            sent_bytes: self.done.load(Ordering::Relaxed),
            total_bytes: self.total.load(Ordering::Relaxed),
            bytes_per_sec: self.bytes_per_sec.load(Ordering::Relaxed),
        }
    }
}

/// Uploads running in this app, keyed by upload id (or `PREPARING`).
#[derive(Default)]
pub struct Uploads(pub(super) Mutex<HashMap<String, Arc<Active>>>);

#[derive(Debug, Clone, Serialize)]
pub struct UploadProgress {
    pub id: String,
    pub phase: UploadPhase,
    pub sent_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadDone {
    pub id: String,
    pub title: String,
    pub version_name: String,
    pub ok: bool,
    /// Paused or cancelled by the user.
    pub paused: bool,
    pub error: Option<String>,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
}

impl Uploads {
    /// An upload is preparing or sending.
    pub fn is_busy(&self) -> bool {
        !self.0.lock().is_empty()
    }

    pub(super) fn progress(&self, id: &str) -> Option<UploadProgress> {
        let a = self.0.lock().get(id)?.clone();
        Some(a.progress())
    }

    pub fn pause(&self, id: &str) -> bool {
        self.0.lock().get(id).map(|a| a.cancel.cancel()).is_some()
    }

    pub fn pause_all(&self) {
        for a in self.0.lock().values() {
            a.cancel.cancel();
        }
    }
}

pub(super) async fn emit_progress(app: AppHandle, active: Arc<Active>) {
    let mut last = (Instant::now(), 0u64, *active.phase.lock());
    let mut speed = 0f64;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let done = active.done.load(Ordering::Relaxed);
        let phase = *active.phase.lock();
        let now = Instant::now();
        if phase != last.2 || done < last.1 {
            speed = 0.0;
            last = (now, done, phase);
        }
        // Blobs complete in steps of up to 64 MiB; smooth heavily.
        let instant = done.saturating_sub(last.1) as f64
            / now.duration_since(last.0).as_secs_f64().max(0.001);
        speed = if speed == 0.0 {
            instant
        } else {
            speed * 0.9 + instant * 0.1
        };
        active.bytes_per_sec.store(speed as u64, Ordering::Relaxed);
        last = (now, done, phase);
        let _ = app.emit("uploads:progress", active.progress());
    }
}
