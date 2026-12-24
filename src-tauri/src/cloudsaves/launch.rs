//! Before a launch: compare both sides with the server and upload,
//! restore or ask the player.

use super::*;

/// Brings local saves and the cloud version in line before a launch.
pub async fn before_launch(state: &AppState, game_id: &str) -> Result<Prepared> {
    let ready = |notice: Option<String>| Ok(Prepared::Ready { notice });
    match ensure_enabled(state).await {
        Enabled::Yes => {}
        Enabled::No | Enabled::SignedOut => return ready(None),
        Enabled::Unknown(e) => {
            log::warn!("cloud saves for {game_id}: can't tell whether the server keeps saves: {e}");
            return Ok(Prepared::Failed {
                message: format!(
                    "Couldn't reach the server to check for cloud saves ({e}). If you play now and this computer doesn't have your latest saves, you'll have to pick a version later."
                ),
            });
        }
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    if locs.is_empty() {
        log::info!("cloud saves for {game_id}: no save location resolves here; not syncing");
        return ready(None);
    }
    let sync = load_sync(state, game_id);
    let here = bases(&locs);
    let l = locs.clone();
    let local = blocking(move || scan(&l)).await?;
    log::info!(
        "cloud saves for {game_id}: before launch; {:?}; locations {}; local {}; synced {} (fingerprint {}, v{})",
        ctx.env,
        describe_locations(&locs),
        local.describe(),
        sync.synced_id.as_deref().unwrap_or("never"),
        sync.synced_fingerprint.as_deref().map_or("-", short),
        sync.fingerprint_version,
    );
    let api = state.api()?;
    let info = match api.saves(game_id).await {
        Ok(i) => i,
        Err(Error::Unauthorized) => return Err(Error::Unauthorized),
        Err(e) => {
            let base = decide::baseline(&sync, &here);
            log::warn!("cloud saves for {game_id}: couldn't get the cloud version: {e} ({base:?})");
            crate::problems::save_sync_failed(game_id, &e);
            if base != Baseline::Known {
                return Ok(Prepared::Failed {
                    message: format!(
                        "Couldn't check the cloud saves ({e}). This computer hasn't synced this game yet, so the cloud may have newer saves."
                    ),
                });
            }
            let what = if e.is_storage_unavailable() {
                "The server's storage is unavailable right now"
            } else if e.is_offline() {
                "Couldn't reach the server"
            } else {
                "Couldn't check the cloud saves"
            };
            return ready(Some(format!(
                "{what}, so saves weren't synced. They'll upload after you play once it's back."
            )));
        }
    };
    if let Some(c) = &info.cloud {
        log::info!(
            "cloud saves for {game_id}: cloud version {} ({}, {} bytes, from {}, {}); {} in history",
            c.id,
            c.platform,
            c.size,
            c.device_name.as_deref().unwrap_or("unknown device"),
            c.created_at.as_deref().unwrap_or("unknown time"),
            info.snapshots.len()
        );
    } else {
        log::info!("cloud saves for {game_id}: nothing in the cloud");
    }
    let cloud = info.cloud.as_ref().map(|c| Cloud {
        id: &c.id,
        same_platform: c.platform == ctx.platform,
    });
    let decision = decide::before_launch(&sync, &local.view(&here), cloud);
    log::info!("cloud saves for {game_id}: decision before launch: {decision:?}");
    let platform = ctx.platform.as_str();
    match decision {
        Before::Nothing(_) => ready(None),
        Before::OtherPlatform => ready(info.cloud.map(|c| {
            format!(
                "The cloud save is from the {} version of the game, so it wasn't restored.",
                c.platform
            )
        })),
        Before::Upload { parent, why } => {
            match upload(
                state,
                &api,
                game_id,
                platform,
                locs.clone(),
                parent,
                false,
                why,
            )
            .await
            {
                Ok(Upload::Done) => ready(None),
                Ok(Upload::Conflict) => {
                    let info = api.saves(game_id).await?;
                    ask(
                        state,
                        &api,
                        game_id,
                        platform,
                        locs,
                        &local,
                        Ask::BothChanged,
                        &info,
                    )
                    .await
                }
                Err(e) => {
                    record_failure(state, game_id, &e);
                    ready(Some(format!(
                        "Couldn't upload your saves ({e}). Ferric will try again after you play."
                    )))
                }
            }
        }
        Before::Restore(_) => {
            let Some(cloud) = info.cloud.clone() else {
                return ready(None);
            };
            let result = restore_cloud(
                state,
                &api,
                game_id,
                platform,
                locs.clone(),
                &cloud,
                info.max_snapshot_bytes,
                false,
                Mark::Synced(cloud.id.clone()),
            )
            .await;
            match result {
                // Another device's saves were all deleted: ask before
                // wiping this one's.
                Ok(RestoreOutcome::WouldEmpty) => {
                    ask(
                        state,
                        &api,
                        game_id,
                        platform,
                        locs,
                        &local,
                        Ask::BothChanged,
                        &info,
                    )
                    .await
                }
                Ok(RestoreOutcome::Done { files }) => ready(Some(format!(
                    "Restored your saves from {} ({files} files).",
                    cloud.device_name.as_deref().unwrap_or("the cloud")
                ))),
                Err(e) => {
                    log::error!("cloud saves for {game_id}: restore failed: {e}");
                    crate::problems::save_sync_failed(game_id, &e);
                    Ok(Prepared::Failed {
                        message: format!("Couldn't restore your cloud saves: {e}"),
                    })
                }
            }
        }
        Before::Ask(kind) => ask(state, &api, game_id, platform, locs, &local, kind, &info).await,
    }
}

/// What a cloud version holds, for the conflict dialog.
#[derive(Default)]
pub(super) struct CloudDetail {
    pub(super) files: Option<usize>,
    pub(super) bytes: Option<u64>,
    pub(super) modified_at: Option<String>,
}

/// Settles what needs no question (the same files on both sides, or an
/// empty cloud version against saves this device never synced), else
/// returns the conflict for the player.
#[allow(clippy::too_many_arguments)]
pub(super) async fn ask(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    local: &Scan,
    kind: Ask,
    info: &crate::api::SavesInfo,
) -> Result<Prepared> {
    let Some(cloud) = info.cloud.clone() else {
        return Ok(Prepared::Ready { notice: None });
    };
    let same_platform = cloud.platform == platform;
    let mut detail = CloudDetail::default();
    if same_platform && kind != Ask::LocalMissing {
        let max = if info.max_snapshot_bytes == 0 {
            MAX_UNPACKED
        } else {
            info.max_snapshot_bytes
        };
        let looked = match api.download_save(&cloud.id, max).await {
            Ok(zip) => {
                let l = locs.clone();
                blocking(move || {
                    let a = read_archive(&zip)?;
                    Ok((
                        archive_fingerprint(&a, &l),
                        a.save_files(),
                        a.save_bytes(),
                        a.manifest.newest_modified_at.clone(),
                    ))
                })
                .await
            }
            Err(e) => Err(e),
        };
        match looked {
            Ok((fp, files, bytes, modified_at)) => {
                if fp == local.fingerprint {
                    log::info!(
                        "cloud saves for {game_id}: the local saves are the same as cloud version {}; marking them synced",
                        cloud.id
                    );
                    let synced_bases = bases(&locs);
                    store_sync(state, game_id, |s| {
                        mark_synced(s, cloud.id.clone(), fp, synced_bases)
                    });
                    return Ok(Prepared::Ready { notice: None });
                }
                if files == 0 && kind == Ask::FirstSync {
                    log::info!(
                        "cloud saves for {game_id}: cloud version {} holds no save files; uploading this device's",
                        cloud.id
                    );
                    match upload(
                        state,
                        api,
                        game_id,
                        platform,
                        locs.clone(),
                        Some(cloud.id.clone()),
                        false,
                        "the cloud version is empty",
                    )
                    .await
                    {
                        Ok(Upload::Done) => return Ok(Prepared::Ready { notice: None }),
                        Ok(Upload::Conflict) => {}
                        Err(e) => {
                            record_failure(state, game_id, &e);
                            return Ok(Prepared::Ready {
                                notice: Some(format!(
                                    "Couldn't upload your saves ({e}). Ferric will try again after you play."
                                )),
                            });
                        }
                    }
                }
                detail = CloudDetail {
                    files: Some(files),
                    bytes: Some(bytes),
                    modified_at,
                };
            }
            Err(e) => log::warn!(
                "cloud saves for {game_id}: couldn't look inside {}: {e}",
                cloud.id
            ),
        }
    }
    let cloud_empty = detail.files == Some(0);
    let conflict = Conflict {
        kind,
        local_modified_at: local.newest(),
        local_device: state.settings().device_name,
        local_files: local.files.len(),
        local_bytes: local.bytes,
        cloud_files: detail.files,
        cloud_bytes: detail.bytes,
        cloud_modified_at: detail.modified_at,
        platform_mismatch: !same_platform,
        local_missing: local.files.is_empty(),
        cloud_empty,
        suggested: decide::suggestion(kind, cloud_empty, same_platform),
        cloud,
    };
    log::info!(
        "cloud saves for {game_id}: asking the player ({:?}): local {} vs cloud {} ({:?} files, {:?} bytes, newest change {:?}, from {:?}); suggesting {:?}",
        conflict.kind,
        local.describe(),
        conflict.cloud.id,
        conflict.cloud_files,
        conflict.cloud_bytes,
        conflict.cloud_modified_at,
        conflict.cloud.device_name,
        conflict.suggested
    );
    Ok(Prepared::Conflict(Box::new(conflict)))
}
