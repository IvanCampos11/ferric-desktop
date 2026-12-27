//! Problem reports: when a game closes right after starting or crashes, the
//! runner fails, an install, update, verify or cloud save sync fails, or the
//! app itself crashed, build a short report, show the player a notice with
//! the likely cause (`hints`), and send it to the server so the admin sees
//! it on their Problems page.
//!
//! Reports hold ids only (no game titles), the exit code or signal, the
//! runner, OS and app version, and the end of the game's log and Ferric's
//! log, with the home folder, user name, host name and secrets removed
//! (`redact`). They are kept in `problems.json` (newest first, shown in
//! Settings) and sent while the setting is on and the server lists the
//! `problem_reports` capability; repeats are joined and sending is rate
//! limited (`store`, `send`).
//!
//! Hooks: the launcher (quick exits, crashes, launch failures), downloads
//! ([`download_failed`]), cloud saves ([`save_sync_failed`]) and a panic hook
//! (reported on the next start).
//!
//! Emits `problem:new` (an [`commands::EntryView`]) and `problems:changed`.

pub mod commands;
pub mod diagnostics;
mod hints;
mod redact;
mod send;
pub(crate) mod store;
mod system;
#[cfg(test)]
mod tests;

use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{downloads, error::Error, fsutil, state::AppState};

pub use system::{classify_exit, runner_info, signal_name};

/// Lines of the game's log sent along.
const GAME_LOG_LINES: usize = 200;
const GAME_LOG_BYTES: u64 = 128 * 1024;
/// Lines of Ferric's own log (warnings, errors, lines naming the game).
const APP_LOG_LINES: usize = 60;
const APP_LOG_BYTES: u64 = 512 * 1024;

static APP: OnceLock<AppHandle> = OnceLock::new();
/// Serializes reading and writing `problems.json`.
static FILE_LOCK: Mutex<()> = Mutex::new(());

fn file_lock() -> MutexGuard<'static, ()> {
    FILE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Closed within `QUICK_EXIT_SECS` of starting.
    GameExit,
    /// Killed by a crash signal or exception code later on.
    GameCrash,
    /// The runner, setup program or game couldn't be started.
    LaunchFailed,
    InstallFailed,
    UpdateFailed,
    VerifyFailed,
    SaveSyncFailed,
    /// Ferric itself crashed (reported on the next start).
    AppPanic,
}

impl Kind {
    pub fn title(self) -> &'static str {
        match self {
            Kind::GameExit => "Game closed right after starting",
            Kind::GameCrash => "Game crashed",
            Kind::LaunchFailed => "Game didn't start",
            Kind::InstallFailed => "Install failed",
            Kind::UpdateFailed => "Update failed",
            Kind::VerifyFailed => "Verify failed",
            Kind::SaveSyncFailed => "Cloud save sync failed",
            Kind::AppPanic => "Ferric crashed",
        }
    }
}

/// What the code that noticed the problem knows.
#[derive(Debug, Clone)]
pub struct Problem {
    pub kind: Kind,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub runtime_seconds: Option<f64>,
    /// Runner name and version (see [`runner_info`]).
    pub runner: Option<(String, Option<String>)>,
    /// Ferric's error message, if there was one.
    pub message: Option<String>,
    /// The game's log file.
    pub game_log: Option<PathBuf>,
}

impl Problem {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            game_id: None,
            version_id: None,
            exit_code: None,
            signal: None,
            runtime_seconds: None,
            runner: None,
            message: None,
            game_log: None,
        }
    }

    pub fn game(mut self, game_id: &str, version_id: Option<&str>) -> Self {
        self.game_id = Some(game_id.to_string());
        self.version_id = version_id.map(str::to_string);
        self
    }

    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

/// A report as sent (`POST /api/v1/client/reports`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub kind: Kind,
    pub occurred_at: String,
    pub count: u32,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub runtime_seconds: Option<f64>,
    pub runner: Option<String>,
    pub runner_version: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub app_version: Option<String>,
    pub hint: Option<String>,
    pub summary: Option<String>,
    pub error_line: Option<String>,
    pub game_log: Option<String>,
    pub app_log: Option<String>,
}

/// This PC, for [`build`].
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub app_version: Option<String>,
}

impl Facts {
    fn of_this_pc() -> Self {
        Self {
            os: Some(system::os_name()),
            kernel: system::kernel(),
            app_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }
    }
}

/// Turns what was noticed into a redacted report. `game_log` and `app_log`
/// are the raw excerpts.
fn build(
    problem: &Problem,
    facts: &Facts,
    game_log: Option<&str>,
    app_log: Option<&str>,
    redactor: &redact::Redactor,
) -> Report {
    let message = problem
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let haystack = format!("{}\n{}", game_log.unwrap_or(""), message.unwrap_or(""));
    let hint = hints::find(&haystack);
    let error_line = game_log
        .and_then(hints::error_line)
        .or_else(|| message.and_then(|m| m.lines().next()).map(str::to_string));
    let summary = hint
        .map(|h| h.summary.to_string())
        .or_else(|| message.map(str::to_string));
    let clean = |text: Option<&str>| {
        text.map(|t| redactor.apply(t))
            .filter(|t| !t.trim().is_empty())
    };
    let (runner, runner_version) = match &problem.runner {
        Some((name, version)) => (Some(name.clone()), version.clone()),
        None => (None, None),
    };
    Report {
        id: uuid::Uuid::new_v4().to_string(),
        kind: problem.kind,
        occurred_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        count: 1,
        game_id: problem.game_id.clone(),
        version_id: problem.version_id.clone(),
        exit_code: problem.exit_code,
        signal: problem.signal.clone(),
        runtime_seconds: problem.runtime_seconds.map(|s| (s * 10.0).round() / 10.0),
        runner,
        runner_version,
        os: facts.os.clone(),
        kernel: facts.kernel.clone(),
        app_version: facts.app_version.clone(),
        hint: hint.map(|h| h.id.to_string()),
        summary: clean(summary.as_deref()),
        error_line: clean(error_line.as_deref()),
        game_log: clean(game_log),
        app_log: clean(app_log),
    }
}

/// Records a problem: builds the report, stores it, tells the window and
/// starts sending. Does nothing before [`start`] ran.
pub fn report(problem: Problem) {
    let Some(app) = APP.get() else {
        log::warn!("problem before start-up: {problem:?}");
        return;
    };
    let state = app.state::<AppState>();
    let settings = state.settings();
    let redactor = redact::Redactor::for_this_pc(&settings.device_name);
    let game_log = problem
        .game_log
        .as_deref()
        .and_then(|p| system::tail(p, GAME_LOG_LINES, GAME_LOG_BYTES));
    let app_log = app_log_path(app)
        .and_then(|p| system::tail(&p, 5000, APP_LOG_BYTES))
        .map(|t| system::app_log_lines(&t, problem.game_id.as_deref(), APP_LOG_LINES));
    let report = build(
        &problem,
        &Facts::of_this_pc(),
        game_log.as_deref(),
        app_log.as_deref(),
        &redactor,
    );
    let game_title = problem.game_id.as_deref().and_then(|id| {
        state
            .installs
            .lock()
            .get(id)
            .map(|r| r.game.display_title().to_string())
    });
    log::warn!(
        "problem: {} ({:?}){}",
        problem.kind.title(),
        report.hint,
        problem
            .game_id
            .as_deref()
            .map(|id| format!(" game {id}"))
            .unwrap_or_default()
    );
    let entry = {
        let _guard = file_lock();
        let path = store_path(&state);
        let mut db: store::Store = fsutil::read_json_or_default(&path);
        let now = Utc::now().timestamp();
        let entry = db.add(report, game_title, settings.problem_reports, now);
        if let Err(e) = fsutil::write_json_atomic(&path, &db) {
            log::error!("could not save problem report: {e}");
        }
        entry
    };
    let _ = app.emit("problem:new", commands::EntryView::from(&entry));
    if entry.status == store::Status::Queued {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { send::flush(&app, None).await });
    }
}

/// Offline moments, sign-outs and cancels are not problems worth a report.
fn worth_reporting(error: &Error) -> bool {
    !(error.is_offline()
        || error.is_retryable()
        || matches!(
            error,
            Error::Cancelled | Error::Unauthorized | Error::NotSignedIn
        ))
}

/// A failed install, update or verify.
pub fn download_failed(req: &downloads::Request, job: downloads::Kind, error: &Error) {
    if !worth_reporting(error) {
        return;
    }
    let kind = match job {
        downloads::Kind::Install => Kind::InstallFailed,
        downloads::Kind::Update => Kind::UpdateFailed,
        downloads::Kind::Verify => Kind::VerifyFailed,
    };
    report(
        Problem::new(kind)
            .game(&req.game.id, Some(&req.target.id))
            .message(error.to_string()),
    );
}

/// Cloud saves couldn't be synced (before or after playing).
pub fn save_sync_failed(game_id: &str, error: &Error) {
    if worth_reporting(error) {
        report(
            Problem::new(Kind::SaveSyncFailed)
                .game(game_id, None)
                .message(error.to_string()),
        );
    }
}

fn store_path(state: &AppState) -> PathBuf {
    state.paths.data.join("problems.json")
}

fn panic_path(data: &Path) -> PathBuf {
    data.join("pending_panic.json")
}

/// Ferric's own log (tauri-plugin-log names it after the app).
fn app_log_path(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_log_dir().ok()?;
    Some(dir.join(format!("{}.log", app.package_info().name)))
}

#[derive(Serialize, Deserialize)]
struct PendingPanic {
    message: String,
}

/// Remembers the app handle, reports a crash from the last run, keeps a
/// crash of this run for the next start, and retries unsent reports now
/// and then.
pub fn start(app: AppHandle) {
    let data = app.state::<AppState>().paths.data.clone();
    if APP.set(app.clone()).is_err() {
        return;
    }
    let pending = panic_path(&data);
    if let Ok(bytes) = std::fs::read(&pending) {
        let _ = std::fs::remove_file(&pending);
        if let Ok(panic) = serde_json::from_slice::<PendingPanic>(&bytes) {
            report(Problem::new(Kind::AppPanic).message(panic.message));
        }
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // Release builds abort right after this: write it down for the
        // next start, nothing more.
        let message = format!("{info}");
        let _ = fsutil::write_json_atomic(&pending, &PendingPanic { message });
        previous(info);
    }));
    tauri::async_runtime::spawn(async move {
        loop {
            send::flush(&app, None).await;
            tokio::time::sleep(send::RETRY_EVERY).await;
        }
    });
}
