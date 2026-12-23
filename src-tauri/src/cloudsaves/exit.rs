//! After the game exits (and on retry): upload the saves if they changed.

use super::*;

/// The result of syncing after play, for the player.
#[derive(Default)]
pub(super) struct Outcome {
    pub(super) message: Option<String>,
    /// Worth a desktop notification (the player may not be looking).
    pub(super) notify: bool,
}

/// Uploads the saves after a play session, if they changed.
pub async fn after_exit(app: &AppHandle, game_id: &str, played_secs: Option<u64>) {
    let state = app.state::<AppState>();
    let outcome = sync_after_play(&state, game_id, played_secs).await;
    report(app, game_id, outcome);
    let _ = app.emit("library:changed", ());
}

pub(super) fn report(app: &AppHandle, game_id: &str, outcome: Outcome) {
    let Some(message) = outcome.message else {
        return;
    };
    let state = app.state::<AppState>();
    if outcome.notify {
        let title = context(&state, game_id)
            .map(|(game, _, _)| game.display_title().to_string())
            .unwrap_or_else(|_| "A game".into());
        crate::notify::send(app, &format!("{title}: cloud saves"), &message);
    }
    let _ = app.emit(
        "game:error",
        serde_json::json!({ "game_id": game_id, "message": message }),
    );
}

pub(super) async fn sync_after_play(
    state: &AppState,
    game_id: &str,
    played_secs: Option<u64>,
) -> Outcome {
    match ensure_enabled(state).await {
        Enabled::Yes => {}
        Enabled::No | Enabled::SignedOut => return Outcome::default(),
        Enabled::Unknown(e) => {
            log::warn!(
                "cloud saves for {game_id}: not syncing after play, can't reach the server: {e}"
            );
            return Outcome::default();
        }
    }
    let result: Result<Outcome> = async {
        let _guard = state.cloud.lock.lock().await;
        let (_, ctx, locs) = context(state, game_id)?;
        if locs.is_empty() {
            log::info!("cloud saves for {game_id}: no save location resolves here; nothing to upload");
            return Ok(Outcome::default());
        }
        let sync = load_sync(state, game_id);
        let here = bases(&locs);
        let l = locs.clone();
        let local = blocking(move || scan(&l)).await?;
        let decision = decide::after_exit(&sync, &local.view(&here));
        log::info!(
            "cloud saves for {game_id}: after play ({}); locations {}; local {}; synced {} (fingerprint {}); decision {decision:?}",
            played_secs.map_or("unknown time".into(), |s| format!("{s} s")),
            describe_locations(&locs),
            local.describe(),
            sync.synced_id.as_deref().unwrap_or("never"),
            sync.synced_fingerprint.as_deref().map_or("-", short),
        );
        match decision {
            After::Nothing(_) if local.files.is_empty() => {
                log::warn!(
                    "cloud saves for {game_id}: no save files found after playing, in {}. If the game saves somewhere else, its save locations need fixing.",
                    describe_locations(&locs)
                );
                store_sync(state, game_id, |s| s.missing_after_play = true);
                let long_session = played_secs.is_some_and(|s| s >= 10 * 60);
                if !sync.missing_after_play && long_session {
                    return Ok(Outcome {
                        message: Some(
                            "No save files were found where this game keeps them, so nothing was backed up. If you saved, the game may keep its saves somewhere else.".into(),
                        ),
                        notify: true,
                    });
                }
                Ok(Outcome::default())
            }
            After::Nothing(_) => {
                let before = sync.played_unchanged_secs;
                let after = before.saturating_add(played_secs.unwrap_or(0));
                store_sync(state, game_id, |s| {
                    s.played_unchanged_secs = after;
                    s.missing_after_play = false;
                });
                if before < STALE_PLAY_SECS && after >= STALE_PLAY_SECS {
                    log::warn!(
                        "cloud saves for {game_id}: the save files haven't changed in {} minutes of play; the game may keep its saves elsewhere ({})",
                        after / 60,
                        describe_locations(&locs)
                    );
                }
                Ok(Outcome::default())
            }
            After::Blocked(why) => {
                log::warn!("cloud saves for {game_id}: not uploading: {why}");
                Ok(Outcome {
                    message: Some(
                        "An earlier restore of your saves didn't finish, so nothing was uploaded. It will be finished before you next play.".into(),
                    ),
                    notify: true,
                })
            }
            After::SavesGone => {
                store_sync(state, game_id, |s| s.conflict = true);
                Ok(Outcome {
                    message: Some(
                        "All the save files are gone, so they weren't synced. Next time you play, you can restore them from the cloud.".into(),
                    ),
                    notify: true,
                })
            }
            After::Upload { parent, why } => {
                let api = state.api()?;
                match upload(state, &api, game_id, &ctx.platform, locs, parent, false, why).await {
                    Ok(Upload::Done) => Ok(Outcome::default()),
                    Ok(Upload::Conflict) => {
                        store_sync(state, game_id, |s| {
                            s.conflict = true;
                            s.pending_upload = false;
                        });
                        Ok(Outcome {
                            message: Some(
                                "The cloud has other saves for this game. You'll choose which to keep the next time you play; both are kept until then.".into(),
                            ),
                            notify: true,
                        })
                    }
                    Err(e) => {
                        record_failure(state, game_id, &e);
                        let failures = load_sync(state, game_id).failed_uploads;
                        // A single offline moment isn't worth a pop-up; it
                        // retries when the server is back.
                        let quiet = e.is_offline() && failures < 2;
                        crate::problems::save_sync_failed(game_id, &e);
                        Ok(Outcome {
                            message: (!quiet).then(|| {
                                format!("Couldn't upload your saves: {e}. They stay on this computer and upload once that's fixed.")
                            }),
                            notify: !quiet,
                        })
                    }
                }
            }
        }
    }
    .await;
    result.unwrap_or_else(|e| {
        log::warn!("cloud saves for {game_id}: sync after play failed: {e}");
        crate::problems::save_sync_failed(game_id, &e);
        Outcome {
            message: Some(format!("Couldn't sync your saves: {e}")),
            notify: false,
        }
    })
}

/// Retries uploads that failed earlier (call when the server is reachable).
pub async fn upload_pending(app: &AppHandle) {
    let state = app.state::<AppState>();
    let db: SyncDb = fsutil::read_json_or_default(&state.paths.cloud_saves());
    for (game_id, g) in db.games {
        if !g.pending_upload || state.running.is_running(&game_id) {
            continue;
        }
        log::info!("cloud saves for {game_id}: retrying the upload that failed earlier");
        let outcome = sync_after_play(&state, &game_id, None).await;
        // Only what needs the player; the game page shows the rest.
        if outcome.notify && outcome.message.is_some() {
            report(app, &game_id, outcome);
        }
    }
}
