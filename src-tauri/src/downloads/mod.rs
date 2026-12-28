//! Download queue. Jobs run one at a time (each one already saturates the
//! connection with parallel chunks); the rest wait in line.
//!
//! Events emitted:
//! - `downloads:progress` (`ActiveView`) about twice a second,
//! - `downloads:finished` (`FinishedEvent`) when a job ends,
//! - `library:changed` whenever install state changes.

#[cfg(test)]
mod e2e_tests;
pub(crate) mod engine;
mod journal;
#[cfg(test)]
mod queue_tests;
mod space;
mod transfer;

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{
    api::{Game, Version},
    compat,
    error::{Error, Result},
    installs::{self, InstallRecord, Pending},
    saves,
    state::AppState,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Install,
    Update,
    Verify,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Preparing,
    Verifying,
    Downloading,
    Finalizing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DlState {
    Queued,
    Active,
}

/// Shared progress counters, updated by the engine and read by the UI.
pub struct Progress {
    kind: Mutex<Kind>,
    phase: Mutex<Phase>,
    done: AtomicU64,
    total: AtomicU64,
    bytes_per_sec: AtomicU64,
    /// Verified bytes by source, for the whole job.
    from_lan: AtomicU64,
    from_server: AtomicU64,
}

impl Progress {
    pub(crate) fn new() -> Self {
        Self {
            kind: Mutex::new(Kind::Install),
            phase: Mutex::new(Phase::Preparing),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            bytes_per_sec: AtomicU64::new(0),
            from_lan: AtomicU64::new(0),
            from_server: AtomicU64::new(0),
        }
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

#[derive(Debug, Clone)]
pub struct Request {
    pub game: Game,
    pub target: Version,
    /// Explicit "verify files" from the user.
    pub verify: bool,
    /// The user picked this exact version (rollback); don't offer updates.
    pub pin: bool,
}

struct Active {
    req: Request,
    cancel: CancellationToken,
    progress: Arc<Progress>,
    /// Stopped by "Pause all": goes back to the front of the queue.
    requeue: bool,
}

#[derive(Default)]
struct Inner {
    queue: VecDeque<Request>,
    active: Option<Active>,
    /// "Pause all": nothing new starts until resumed.
    paused: bool,
}

#[derive(Default)]
pub struct Downloads {
    inner: Mutex<Inner>,
    wake: Notify,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveView {
    pub game_id: String,
    pub title: String,
    pub version_name: String,
    pub kind: Kind,
    pub phase: Phase,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
    /// Downloaded from other PCs on the network / from the server.
    pub lan_bytes: u64,
    pub server_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct QueuedView {
    pub game_id: String,
    pub title: String,
    pub version_name: String,
}

#[derive(Debug, Serialize)]
pub struct DownloadsView {
    pub active: Option<ActiveView>,
    pub queued: Vec<QueuedView>,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FinishedEvent {
    pub game_id: String,
    pub title: String,
    pub ok: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

impl Downloads {
    pub fn enqueue(&self, req: Request) -> Result<()> {
        let mut inner = self.inner.lock();
        if inner.state_of(&req.game.id).is_some() {
            return Err(Error::invalid(
                "This game is already in the download queue.",
            ));
        }
        inner.queue.push_back(req);
        drop(inner);
        self.wake.notify_one();
        Ok(())
    }

    /// Cancels an active job (it can be resumed later) or drops a queued one.
    pub fn cancel(&self, game_id: &str) -> bool {
        let mut inner = self.inner.lock();
        if let Some(a) = inner.active.as_mut().filter(|a| a.req.game.id == game_id) {
            a.requeue = false;
            a.cancel.cancel();
            return true;
        }
        let before = inner.queue.len();
        inner.queue.retain(|r| r.game.id != game_id);
        before != inner.queue.len()
    }

    pub fn cancel_all(&self) {
        let mut inner = self.inner.lock();
        inner.queue.clear();
        if let Some(a) = &inner.active {
            a.cancel.cancel();
        }
    }

    /// Stops the active job (it resumes from its journal later) and holds
    /// the queue until `resume_all`.
    pub fn pause_all(&self) {
        let mut inner = self.inner.lock();
        inner.paused = true;
        if let Some(a) = &mut inner.active {
            a.requeue = true;
            a.cancel.cancel();
        }
    }

    pub fn resume_all(&self) {
        self.inner.lock().paused = false;
        self.wake.notify_one();
    }

    /// For quitting: cancels everything, then waits (up to `timeout`) for the
    /// active job to write and journal what it already downloaded.
    pub async fn stop_and_wait(&self, timeout: Duration) {
        self.cancel_all();
        let deadline = Instant::now() + timeout;
        while self.inner.lock().active.is_some() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn state_of(&self, game_id: &str) -> Option<DlState> {
        self.inner.lock().state_of(game_id)
    }

    /// A job is running or waiting to run (not just held by "Pause all").
    pub fn is_busy(&self) -> bool {
        let inner = self.inner.lock();
        inner.active.is_some() || (!inner.paused && !inner.queue.is_empty())
    }

    pub fn snapshot(&self) -> DownloadsView {
        let inner = self.inner.lock();
        DownloadsView {
            active: inner.active.as_ref().map(Active::view),
            queued: inner
                .queue
                .iter()
                .map(|r| QueuedView {
                    game_id: r.game.id.clone(),
                    title: r.game.display_title().to_string(),
                    version_name: r.target.display_name().to_string(),
                })
                .collect(),
            paused: inner.paused,
        }
    }

    async fn next(&self) -> (Request, CancellationToken, Arc<Progress>) {
        loop {
            {
                let mut inner = self.inner.lock();
                let next = if inner.paused {
                    None
                } else {
                    inner.queue.pop_front()
                };
                if let Some(req) = next {
                    let active = Active {
                        req: req.clone(),
                        cancel: CancellationToken::new(),
                        progress: Arc::new(Progress::new()),
                        requeue: false,
                    };
                    let out = (req, active.cancel.clone(), active.progress.clone());
                    inner.active = Some(active);
                    return out;
                }
            }
            self.wake.notified().await;
        }
    }

    /// Ends the active job. A job stopped by `pause_all` goes back in line.
    fn finish(&self, cancelled: bool) {
        let mut inner = self.inner.lock();
        if let Some(a) = inner.active.take().filter(|a| cancelled && a.requeue) {
            inner.queue.push_front(a.req);
        }
    }

    fn active_view(&self) -> Option<ActiveView> {
        self.inner.lock().active.as_ref().map(Active::view)
    }
}

impl Inner {
    fn state_of(&self, game_id: &str) -> Option<DlState> {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.req.game.id == game_id)
        {
            Some(DlState::Active)
        } else if self.queue.iter().any(|r| r.game.id == game_id) {
            Some(DlState::Queued)
        } else {
            None
        }
    }
}

impl Active {
    fn view(&self) -> ActiveView {
        let p = &self.progress;
        ActiveView {
            game_id: self.req.game.id.clone(),
            title: self.req.game.display_title().to_string(),
            version_name: self.req.target.display_name().to_string(),
            kind: *p.kind.lock(),
            phase: *p.phase.lock(),
            done_bytes: p.done.load(Ordering::Relaxed),
            total_bytes: p.total.load(Ordering::Relaxed),
            bytes_per_sec: p.bytes_per_sec.load(Ordering::Relaxed),
            lan_bytes: p.from_lan.load(Ordering::Relaxed),
            server_bytes: p.from_server.load(Ordering::Relaxed),
        }
    }
}

/// Decides how to bring the install to `target`, given what's on disk.
/// Returns the job kind and, for updates, the version the files are on.
pub fn plan_kind(
    record: Option<&InstallRecord>,
    target: &Version,
    verify: bool,
) -> (Kind, Option<String>) {
    let Some(r) = record else {
        return (Kind::Install, None);
    };
    match (&r.version, &r.pending) {
        // Resume exactly what was interrupted.
        (_, Some(p)) if p.target.id == target.id && !verify => (p.kind, p.from.clone()),
        // Files are a mix of versions: only verification is safe.
        (_, Some(_)) | (None, None) => (Kind::Verify, None),
        (Some(v), None) if v.id == target.id || verify => (Kind::Verify, None),
        (Some(v), None) => (Kind::Update, Some(v.id.clone())),
    }
}

/// Starts the background task that works through the queue.
pub fn start_worker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        loop {
            let (req, cancel, progress) = state.downloads.next().await;
            let stop_emitter = CancellationToken::new();
            tauri::async_runtime::spawn(emit_progress(
                app.clone(),
                progress.clone(),
                stop_emitter.clone(),
            ));

            let result = run_job(&app, &state, &req, &cancel, &progress).await;
            stop_emitter.cancel();
            state
                .downloads
                .finish(matches!(result, Err(Error::Cancelled)));
            notify_finished(
                &app,
                req.game.display_title(),
                *progress.kind.lock(),
                &result,
            );

            if let Err(e) = &result {
                if !matches!(e, Error::Cancelled) {
                    log::error!("download of {} failed: {e}", req.game.id);
                    crate::problems::download_failed(&req, *progress.kind.lock(), e);
                }
                if matches!(e, Error::Unauthorized) {
                    state.forget_session();
                    state.downloads.cancel_all();
                    let _ = app.emit("session:expired", ());
                }
            }
            let _ = app.emit(
                "downloads:finished",
                FinishedEvent {
                    game_id: req.game.id.clone(),
                    title: req.game.display_title().to_string(),
                    ok: result.is_ok(),
                    cancelled: matches!(result, Err(Error::Cancelled)),
                    error: result
                        .err()
                        .filter(|e| !matches!(e, Error::Cancelled))
                        .map(|e| e.to_string()),
                },
            );
            let _ = app.emit("library:changed", ());
        }
    });
}

fn notify_finished(app: &AppHandle, title: &str, kind: Kind, result: &Result<()>) {
    let (head, body) = match (result, kind) {
        (Err(Error::Cancelled), _) => return,
        (Ok(()), Kind::Install) => ("Download finished", format!("{title} is ready to play.")),
        (Ok(()), Kind::Update) => ("Update finished", format!("{title} was updated.")),
        (Ok(()), Kind::Verify) => ("Files checked", format!("{title} is ready to play.")),
        (Err(e), Kind::Update) => ("Update failed", format!("{title}: {e}")),
        (Err(e), _) => ("Download failed", format!("{title}: {e}")),
    };
    crate::notify::send(app, head, &body);
}

async fn run_job(
    app: &AppHandle,
    state: &AppState,
    req: &Request,
    cancel: &CancellationToken,
    progress: &Arc<Progress>,
) -> Result<()> {
    let api = state.api()?;
    let settings = state.settings();
    let game_id = req.game.id.as_str();

    // Record the pending operation before touching any files.
    let (kind, from, install_dir, first_install) = {
        let mut db = state.installs.lock();
        let existing = db.get(game_id).cloned();
        let (kind, from) = plan_kind(existing.as_ref(), &req.target, req.verify);
        let mut record = match existing {
            Some(r) => r,
            None => InstallRecord {
                game: req.game.clone(),
                install_dir: installs::allocate_install_dir(&settings.library_dir, &req.game)?,
                version: None,
                pending: None,
                pinned: false,
                needs_setup: false,
                compat_tool: None,
                prefix_dir: None,
            },
        };
        record.game = req.game.clone();
        if compat::needs_compat(&req.target.platform) && record.prefix_dir.is_none() {
            record.prefix_dir = Some(compat::default_prefix(&state.paths.data, &req.game));
        }
        record.pending = Some(Pending {
            target: req.target.clone(),
            kind,
            from: from.clone(),
        });
        let out = (
            kind,
            from,
            record.install_dir.clone(),
            record.version.is_none(),
        );
        db.put(record)?;
        out
    };
    installs::write_marker(&install_dir, game_id)?;
    *progress.kind.lock() = kind;
    let _ = app.emit("library:changed", ());

    let protected = saves::protected_globs(&req.game, &req.target.platform);
    let journal = state.paths.journal(game_id);
    let server_url = api.server().to_string();
    let lan = crate::lan::Finder::for_app(app, &server_url);
    let mut retried = false;
    let manifest = loop {
        let job = engine::Job {
            api: &api,
            version_id: &req.target.id,
            kind,
            from: from.as_deref(),
            dir: &install_dir,
            journal: &journal,
            reset_journal: req.verify && !retried,
            protected: &protected,
            max_parallel: settings.max_parallel_downloads as usize,
            lan: lan.as_ref(),
            cancel,
            progress,
        };
        match engine::run(job).await {
            // The version was re-indexed mid-download: re-fetch the manifest once.
            Err(Error::ManifestChanged) if !retried => {
                retried = true;
                log::warn!("manifest for {} changed; retrying", req.target.id);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                }
            }
            result => break result?,
        }
    };
    crate::lan::remember(app, &server_url, &req.target.id, &manifest);

    state.installs.lock().update(game_id, |r| {
        r.version = Some(req.target.clone());
        r.pending = None;
        r.pinned = req.pin;
        if first_install {
            r.needs_setup = req
                .target
                .setup_command
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        }
    })?;
    Ok(())
}

async fn emit_progress(app: AppHandle, progress: Arc<Progress>, stop: CancellationToken) {
    let state = app.state::<AppState>();
    let mut last = (Instant::now(), 0u64, *progress.phase.lock());
    let mut speed = 0f64;
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let (now, done, phase) = (
            Instant::now(),
            progress.done.load(Ordering::Relaxed),
            *progress.phase.lock(),
        );
        if phase != last.2 {
            speed = 0.0;
        } else {
            let dt = now.duration_since(last.0).as_secs_f64().max(0.001);
            let instant = done.saturating_sub(last.1) as f64 / dt;
            // Exponential smoothing keeps the number readable.
            speed = if speed == 0.0 {
                instant
            } else {
                speed * 0.8 + instant * 0.2
            };
        }
        progress
            .bytes_per_sec
            .store(speed as u64, Ordering::Relaxed);
        last = (now, done, phase);
        if let Some(view) = state.downloads.active_view() {
            let _ = app.emit("downloads:progress", view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(id: &str) -> Version {
        serde_json::from_value(
            serde_json::json!({ "id": id, "platform": "linux", "channel": "stable" }),
        )
        .unwrap()
    }

    fn rec(version: Option<&str>, pending: Option<(&str, Kind)>) -> InstallRecord {
        InstallRecord {
            game: serde_json::from_value(serde_json::json!({ "id": "g" })).unwrap(),
            install_dir: "/x".into(),
            version: version.map(v),
            pending: pending.map(|(t, kind)| Pending {
                target: v(t),
                kind,
                from: Some("v1".into()),
            }),
            pinned: false,
            needs_setup: false,
            compat_tool: None,
            prefix_dir: None,
        }
    }

    #[test]
    fn plans_job_kind() {
        assert_eq!(plan_kind(None, &v("v2"), false), (Kind::Install, None));
        assert_eq!(
            plan_kind(Some(&rec(Some("v1"), None)), &v("v2"), false),
            (Kind::Update, Some("v1".into()))
        );
        assert_eq!(
            plan_kind(Some(&rec(Some("v1"), None)), &v("v1"), true).0,
            Kind::Verify
        );
        // Resume an interrupted update with its original `from`.
        let r = rec(Some("v1"), Some(("v2", Kind::Update)));
        assert_eq!(
            plan_kind(Some(&r), &v("v2"), false),
            (Kind::Update, Some("v1".into()))
        );
        // Interrupted update, but now targeting something else: verify.
        assert_eq!(plan_kind(Some(&r), &v("v3"), false).0, Kind::Verify);
    }
}
