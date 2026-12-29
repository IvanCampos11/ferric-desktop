//! Looks for a game to update every minute, and keeps the record of what the
//! queue did with automatic updates.

use std::time::{Duration, Instant};

use chrono::Timelike;
use tauri::{AppHandle, Emitter, Manager};

use super::rules::{self, in_window};
use crate::{
    api::Game,
    cloudsaves,
    downloads::Request,
    error::{Error, Result},
    installs::InstallRecord,
    sessions,
    state::AppState,
};

/// How often to look for a game to update. The first look also waits this
/// long, so games still running from last time are picked up first.
const TICK: Duration = Duration::from_secs(60);
/// How often to ask the server for new versions, and how long to wait after
/// it couldn't be reached.
const SERVER_EVERY: Duration = Duration::from_secs(30 * 60);

pub fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut asked: Option<Instant> = None;
        loop {
            tokio::time::sleep(TICK).await;
            if let Err(e) = step(&app, &mut asked).await {
                if matches!(e, Error::Unauthorized) {
                    app.state::<AppState>().forget_session();
                    let _ = app.emit("session:expired", ());
                }
                log::info!("automatic game updates: {e}");
            }
        }
    });
}

fn time_allows(state: &AppState) -> bool {
    let s = state.settings();
    let now = chrono::Local::now().time();
    let minute = (now.hour() * 60 + now.minute()) as u16;
    !s.update_window || in_window(minute, s.update_window_start, s.update_window_end)
}

/// Whether now is a time to start an automatic update at all.
fn idle(state: &AppState) -> bool {
    let downloads = state.downloads.snapshot();
    (state.settings().game_auto_update || state.auto_update.any_on())
        && time_allows(state)
        && !downloads.paused
        && downloads.active.is_none()
        && downloads.queued.is_empty()
        && !state.uploads.is_busy()
        && !state.running.any()
        && !state.running.any_launching()
}

fn target(state: &AppState, record: &InstallRecord, game: &Game) -> Option<crate::api::Version> {
    let s = state.settings();
    let own = state.auto_update.get(&game.id);
    rules::target(record, game, s.beta, s.game_auto_update, &own)
}

/// Queues at most one update.
async fn step(app: &AppHandle, asked: &mut Option<Instant>) -> Result<()> {
    let state = app.state::<AppState>();
    if !idle(&state) || state.auto_update.failed_within(SERVER_EVERY) || state.api().is_err() {
        return Ok(());
    }
    if asked.is_none_or(|t| t.elapsed() >= SERVER_EVERY) {
        *asked = Some(Instant::now());
        refresh_library(app, &state).await?;
    }
    let records: Vec<InstallRecord> = state.installs.lock().all().cloned().collect();
    for record in records {
        let id = record.game.id.clone();
        // The cached library first, so most games cost no request.
        let cached = state
            .library
            .lock()
            .games
            .iter()
            .find(|g| g.id == id)
            .cloned();
        if cached.and_then(|g| target(&state, &record, &g)).is_none()
            || blocked(&state, &id)
            || cloud_unsettled(&state, &id).await
            || game_processes(&record).await
        {
            continue;
        }
        let game = match crate::commands::fetch_game(&state, &id).await {
            Ok(g) => g,
            Err(e) if e.is_offline() || matches!(e, Error::Unauthorized) => return Err(e),
            Err(e) => {
                log::info!("automatic update of {id} skipped: {e}");
                continue;
            }
        };
        // Things may have changed while we were asking.
        if !idle(&state) || blocked(&state, &id) {
            return Ok(());
        }
        let Some(record) = state.installs.lock().get(&id).cloned() else {
            continue;
        };
        let Some(version) = target(&state, &record, &game) else {
            continue;
        };
        let request = Request {
            game,
            target: version,
            verify: false,
            pin: false,
            auto: true,
        };
        // Held against a launch starting at the same moment.
        let queued = state
            .running
            .unless_in_use(&id, || state.downloads.enqueue(request));
        if let Some(result) = queued {
            result?;
            log::info!("automatic update queued for {id}");
            let _ = app.emit("library:changed", ());
            return Ok(());
        }
    }
    Ok(())
}

async fn refresh_library(app: &AppHandle, state: &AppState) -> Result<()> {
    let games = state.api()?.library().await?;
    state.installs.lock().refresh_metadata(&games)?;
    {
        let mut lib = state.library.lock();
        lib.games = games;
        lib.server_url = state.settings().server_url;
    }
    state.save_library()?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

/// Something on this computer is using the game, or its saves need a
/// decision.
fn blocked(state: &AppState, game_id: &str) -> bool {
    state.running.is_running(game_id)
        || state.running.is_launching(game_id)
        || state.moving.is_moving(game_id)
        || cloudsaves::unsettled(state, game_id)
}

/// Asks the server too: another device may have caused a conflict that this
/// one hasn't run into yet. Not knowing counts as unsettled.
async fn cloud_unsettled(state: &AppState, game_id: &str) -> bool {
    !matches!(
        cloudsaves::status(state, game_id).await.state,
        "disabled" | "no_locations" | "synced" | "local_changes" | "cloud_newer" | "empty"
    )
}

/// The game running without Ferric knowing (started some other way).
async fn game_processes(record: &InstallRecord) -> bool {
    let matcher = sessions::Matcher::new(
        &record.game.id,
        &record.install_dir,
        record.prefix_dir.as_deref(),
    );
    tokio::task::spawn_blocking(move || {
        sysinfo::System::new().map_or(true, |mut s| !matcher.find(&mut s).is_empty())
    })
    .await
    .unwrap_or(true)
}

/// Checked again as the job starts: an automatic update may have waited
/// through "Pause all". `false` drops it without touching anything.
pub fn job_starting(state: &AppState, req: &Request) -> Result<bool> {
    if !req.auto {
        return Ok(true);
    }
    let id = req.game.id.as_str();
    let record = state.installs.lock().get(id).cloned();
    let Some(record) = record else {
        return Ok(false);
    };
    // Files are already mid-update (the player resumed the queue, or it was
    // cut short): finishing is what makes the game playable again.
    let begun = record
        .pending
        .as_ref()
        .is_some_and(|p| p.target.id == req.target.id);
    let wanted = begun
        || (time_allows(state)
            && !state.running.any()
            && target(state, &record, &req.game).is_some_and(|v| v.id == req.target.id));
    if !wanted || blocked(state, id) {
        return Ok(false);
    }
    state
        .auto_update
        .update(id, |g| g.started = Some(req.target.id.clone()))?;
    Ok(true)
}

/// Records how a job ended. `touched`: it got as far as changing files.
pub fn job_finished(state: &AppState, req: &Request, result: &Result<()>, touched: bool) {
    let saved = state.auto_update.update(&req.game.id, |g| match result {
        Ok(()) => {
            g.started = None;
            g.skipped = None;
        }
        // Quitting or signing out: an automatic update carries on next time.
        // Pausing and removing are recorded by `user_stopped`.
        Err(Error::Cancelled) => {}
        Err(e) => {
            if req.auto {
                // Whatever went wrong, leave it a while before another one.
                state.auto_update.failed();
            }
            g.started = None;
            // A server that couldn't be reached says nothing about the
            // version, as long as the game is as it was.
            if req.auto && (touched || !e.is_offline()) {
                g.skipped = Some(req.target.id.clone());
            }
        }
    });
    if let Err(e) = saved {
        log::warn!("could not save the automatic update state: {e}");
    }
}

/// The player paused or removed these downloads: don't start them again.
pub fn user_stopped(state: &AppState, game_id: Option<&str>) {
    let view = state.downloads.snapshot();
    let jobs = view
        .active
        .iter()
        .map(|a| (a.game_id.as_str(), a.version_id.as_str()))
        .chain(
            view.queued
                .iter()
                .map(|q| (q.game_id.as_str(), q.version_id.as_str())),
        );
    for (id, version) in jobs {
        // "Pause all" keeps the queue, so it only has to stop a restart from
        // picking the update up again.
        if game_id.is_some_and(|wanted| wanted != id) {
            continue;
        }
        let saved = state.auto_update.update(id, |g| {
            g.started = None;
            if game_id.is_some() {
                g.skipped = Some(version.to_string());
            }
        });
        if let Err(e) = saved {
            log::warn!("could not save the automatic update state: {e}");
        }
    }
}
