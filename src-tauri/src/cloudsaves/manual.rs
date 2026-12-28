//! What the player does from the game page: settle a conflict, restore a
//! version or backup, and the status shown there.

use super::*;

/// Settles a conflict the way the player chose.
pub async fn resolve(state: &AppState, game_id: &str, keep: Keep) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let api = state.api()?;
    let sync = load_sync(state, game_id);
    log::info!("cloud saves for {game_id}: the player chose to keep the {keep:?} saves");
    match keep {
        Keep::Local => {
            // `force` replaces the cloud version; the old one stays as a backup.
            let up = upload(
                state,
                &api,
                game_id,
                &ctx.platform,
                locs,
                sync.synced_id,
                true,
                "the player kept this device's saves",
            )
            .await;
            match up {
                Ok(Upload::Done) => Ok(()),
                Ok(Upload::Conflict) => {
                    Err(Error::invalid("The server refused the upload. Try again."))
                }
                Err(e) => {
                    record_failure(state, game_id, &e);
                    Err(e)
                }
            }
        }
        Keep::Cloud => {
            let info = api.saves(game_id).await?;
            let cloud = info
                .cloud
                .ok_or_else(|| Error::invalid("There's no cloud save anymore."))?;
            restore_cloud(
                state,
                &api,
                game_id,
                &ctx.platform,
                locs,
                &cloud,
                info.max_snapshot_bytes,
                true,
                Mark::Synced(cloud.id.clone()),
            )
            .await?;
            Ok(())
        }
    }
}

/// Restores an older cloud backup and makes it the cloud version again. The
/// current local saves are backed up first.
pub async fn restore_snapshot(state: &AppState, game_id: &str, snapshot_id: &str) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let api = state.api()?;
    let info = api.saves(game_id).await?;
    let snapshot = info
        .snapshots
        .iter()
        .chain(&info.cloud)
        .find(|s| s.id == snapshot_id)
        .cloned()
        .ok_or_else(|| Error::invalid("That backup isn't on the server anymore."))?;
    if snapshot.platform != ctx.platform {
        return Err(Error::invalid(format!(
            "That backup is from the {} version of the game, so it can't be restored here.",
            snapshot.platform
        )));
    }
    log::info!("cloud saves for {game_id}: the player restores cloud version {snapshot_id}");
    let current = info.cloud.as_ref().map(|c| c.id.clone());
    let older = current.as_deref().is_some_and(|c| c != snapshot.id);
    let mark = match &current {
        Some(c) if older => Mark::Pending {
            cloud_id: c.clone(),
        },
        _ => Mark::Synced(snapshot.id.clone()),
    };
    restore_cloud(
        state,
        &api,
        game_id,
        &ctx.platform,
        locs.clone(),
        &snapshot,
        info.max_snapshot_bytes,
        true,
        mark,
    )
    .await?;
    // An older backup becomes the cloud version again, so other devices get
    // it. If that fails, it's recorded as a local change still to upload:
    // the newer cloud version won't come back over it.
    if older {
        upload_now(
            state,
            &api,
            game_id,
            &ctx.platform,
            locs,
            current,
            "restored an older version",
        )
        .await?;
    }
    Ok(())
}

/// Uploads right after a restore the player asked for.
pub(super) async fn upload_now(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    why: &str,
) -> Result<()> {
    match upload(state, api, game_id, platform, locs, parent, false, why).await {
        Ok(Upload::Done) => Ok(()),
        Ok(Upload::Conflict) => {
            store_sync(state, game_id, |s| s.conflict = true);
            Err(Error::invalid(
                "Restored here, but the cloud has other saves now. You'll choose which to keep when you play.",
            ))
        }
        Err(e) => {
            record_failure(state, game_id, &e);
            Ok(())
        }
    }
}

/// The local backups of a game's saves, newest first.
pub fn list_backups(state: &AppState, game_id: &str) -> Vec<LocalBackup> {
    backups::list(&backups_dir(state, game_id), count_zip_files)
}

/// The folder holding a game's local backups (created if needed).
pub fn backups_folder(state: &AppState, game_id: &str) -> Result<PathBuf> {
    let dir = backups_dir(state, game_id);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Restores a local backup over the current saves (backed up first). It then
/// uploads like any local change.
pub async fn restore_backup(state: &AppState, game_id: &str, name: &str) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let path = backups::path(&backups_dir(state, game_id), name)?;
    log::info!("cloud saves for {game_id}: the player restores local backup {name}");
    let zip = fs::read(&path)?;
    restore_zip(
        state,
        game_id,
        &ctx.platform,
        locs.clone(),
        zip,
        format!("backup:{name}"),
        true,
        "before-backup-restore",
        Mark::LocalChange,
    )
    .await?;
    if !state.cloud.enabled() {
        return Ok(());
    }
    let Ok(api) = state.api() else {
        return Ok(());
    };
    let sync = load_sync(state, game_id);
    let parent = match decide::baseline(&sync, &bases(&locs)) {
        Baseline::Known => sync.synced_id,
        _ => None,
    };
    upload_now(
        state,
        &api,
        game_id,
        &ctx.platform,
        locs,
        parent,
        "restored a local backup",
    )
    .await
}

/// What the game page shows about cloud saves.
#[derive(Debug, Serialize)]
pub struct Status {
    /// `disabled`, `no_locations`, `offline`, `synced`, `local_changes`,
    /// `cloud_newer`, `first_sync`, `conflict`, `missing`, `interrupted`,
    /// `empty` or `error`.
    pub state: &'static str,
    pub cloud: Option<SaveSnapshot>,
    /// All snapshots on the server, newest first (older ones are backups).
    pub snapshots: Vec<SaveSnapshot>,
    pub synced_at: Option<String>,
    pub message: Option<String>,
    /// The last upload failed and is still to do.
    pub upload_error: Option<String>,
    pub upload_error_at: Option<String>,
    /// Something looks off with where the saves are read from.
    pub warning: Option<String>,
    pub local_files: Option<usize>,
    pub local_bytes: Option<u64>,
    pub local_modified_at: Option<String>,
    /// Local backups kept for this game.
    pub backups: usize,
}

pub async fn status(state: &AppState, game_id: &str) -> Status {
    let backups = list_backups(state, game_id).len();
    let status = |s: &'static str| Status {
        state: s,
        cloud: None,
        snapshots: Vec::new(),
        synced_at: None,
        message: None,
        upload_error: None,
        upload_error_at: None,
        warning: None,
        local_files: None,
        local_bytes: None,
        local_modified_at: None,
        backups,
    };
    if !state.cloud.enabled() || !state.settings().cloud_saves {
        return status("disabled");
    }
    let Ok((_, ctx, locs)) = context(state, game_id) else {
        return status("no_locations");
    };
    if locs.is_empty() {
        return status("no_locations");
    }
    let sync = load_sync(state, game_id);
    let here = bases(&locs);
    let warning = if sync.missing_after_play {
        Some("No save files were found after you last played. If the game keeps its saves somewhere else, they aren't backed up.".to_string())
    } else if sync.played_unchanged_secs >= STALE_PLAY_SECS {
        Some(format!(
            "The save files haven't changed in {} hours of play. If your progress isn't being saved to the cloud, the game may keep its saves somewhere else.",
            sync.played_unchanged_secs / 3600
        ))
    } else {
        None
    };
    let upload_error = sync.last_error.clone().filter(|_| sync.pending_upload);
    let base = Status {
        synced_at: sync.synced_at.clone(),
        upload_error_at: sync
            .last_error_at
            .clone()
            .filter(|_| upload_error.is_some()),
        upload_error,
        warning,
        ..status("error")
    };
    let local = match blocking(move || scan(&locs)).await {
        Ok(l) => l,
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..base
            }
        }
    };
    let base = Status {
        local_files: Some(local.files.len()),
        local_bytes: Some(local.bytes),
        local_modified_at: local.newest(),
        ..base
    };
    let info = match state.api() {
        Ok(api) => api.saves(game_id).await,
        Err(e) => Err(e),
    };
    let info = match info {
        Ok(i) => i,
        Err(e) if e.is_offline() => {
            return Status {
                state: "offline",
                ..base
            }
        }
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..base
            }
        }
    };
    let cloud = info.cloud.as_ref().map(|c| Cloud {
        id: &c.id,
        same_platform: c.platform == ctx.platform,
    });
    let decision = decide::before_launch(&sync, &local.view(&here), cloud);
    let s = match &decision {
        _ if sync.restoring.is_some() => "interrupted",
        Before::Ask(Ask::LocalMissing) => "missing",
        Before::Ask(Ask::FirstSync) => "first_sync",
        Before::Ask(Ask::BothChanged) => "conflict",
        Before::Upload { .. } if sync.conflict => "conflict",
        Before::Upload { .. } => "local_changes",
        Before::Restore(_) | Before::OtherPlatform => "cloud_newer",
        Before::Nothing(_) if info.cloud.is_none() => "empty",
        Before::Nothing(_) => "synced",
    };
    let message = info
        .cloud
        .as_ref()
        .filter(|c| s == "cloud_newer" && c.platform != ctx.platform)
        .map(|c| {
            format!(
                "The cloud save is from the {} version, so it won't be restored here.",
                c.platform
            )
        });
    Status {
        state: s,
        cloud: info.cloud,
        snapshots: info.snapshots,
        message,
        ..base
    }
}
