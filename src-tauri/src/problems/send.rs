//! Sending queued reports, when the server takes them.

use std::{
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    time::Duration,
};

use chrono::Utc;
use tauri::{AppHandle, Emitter, Manager};

use super::{file_lock, store, store_path};
use crate::{api::cap, error::Error, fsutil, state::AppState};

/// Unsent reports are retried this often (and whenever a new one comes).
pub const RETRY_EVERY: Duration = Duration::from_secs(15 * 60);

pub(super) static FLUSHING: AtomicBool = AtomicBool::new(false);
/// Whether the server took reports when last asked: 0 unknown, 1 yes, 2 no.
static SUPPORTED: AtomicU8 = AtomicU8::new(0);

pub fn server_supports() -> Option<bool> {
    match SUPPORTED.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Answers that won't change when the same report is sent again.
fn is_final(e: &Error) -> bool {
    matches!(
        e,
        Error::Api {
            status: 400 | 404 | 413 | 422,
            ..
        }
    )
}

struct Flushing;

impl Drop for Flushing {
    fn drop(&mut self) {
        FLUSHING.store(false, Ordering::Release);
    }
}

/// Sends queued reports while allowed. `only` sends just that one, also
/// with the setting off (the player asked for it).
pub async fn flush(app: &AppHandle, only: Option<&str>) {
    if FLUSHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let _flushing = Flushing;
    let state = app.state::<AppState>();
    if only.is_none() && !state.settings().problem_reports {
        return;
    }
    let Ok(api) = state.api() else { return };
    let ids = {
        let _guard = file_lock();
        let db: store::Store = fsutil::read_json_or_default(&store_path(&state));
        match only {
            Some(id) => vec![id.to_string()],
            None => db.queued(),
        }
    };
    if ids.is_empty() {
        return;
    }
    let supported = api.compat(None).await.has(cap::PROBLEM_REPORTS);
    SUPPORTED.store(if supported { 1 } else { 2 }, Ordering::Relaxed);
    if !supported {
        return;
    }
    for id in ids {
        let report = {
            let _guard = file_lock();
            let mut db: store::Store = fsutil::read_json_or_default(&store_path(&state));
            if !db.may_send(Utc::now().timestamp()) {
                log::info!("problem reports: hourly limit reached, sending later");
                break;
            }
            match db.get_mut(&id) {
                Some(entry) if entry.status != store::Status::Sent => entry.report.clone(),
                _ => continue,
            }
        };
        let result = api.report_problem(&report).await;
        {
            let _guard = file_lock();
            let path = store_path(&state);
            let mut db: store::Store = fsutil::read_json_or_default(&path);
            match &result {
                Ok(()) => db.mark_sent(&id, Utc::now().timestamp()),
                Err(e) if is_final(e) => db.mark_rejected(&id, e.to_string()),
                Err(_) => {}
            }
            if let Err(e) = fsutil::write_json_atomic(&path, &db) {
                log::error!("could not save problem reports: {e}");
            }
        }
        let _ = app.emit("problems:changed", ());
        match result {
            Ok(()) => log::info!("problem report sent"),
            Err(e) if is_final(&e) => log::warn!("server refused a problem report: {e}"),
            Err(e) => {
                log::info!("problem report kept for later: {e}");
                break;
            }
        }
    }
}
