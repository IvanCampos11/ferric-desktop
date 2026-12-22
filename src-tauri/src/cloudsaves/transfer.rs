//! Uploading the local saves and restoring a cloud version over them.

use super::*;

pub(super) enum Upload {
    Done,
    Conflict,
}

/// Uploads the local saves; on success they become the synced state.
#[allow(clippy::too_many_arguments)]
pub(super) async fn upload(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    force: bool,
    why: &str,
) -> Result<Upload> {
    let result = upload_inner(state, api, game_id, platform, locs, parent, force, why).await;
    tidy_pending_zip(state, game_id);
    result
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn upload_inner(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    force: bool,
    why: &str,
) -> Result<Upload> {
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let synced_bases = bases(&locs);
    let pending = load_sync(state, game_id).pieces;
    let kept_zip = pending_zip_path(state, game_id);
    let (wanted_parent, kept) = (parent.clone(), pending.clone());
    let (scan, zip, resumed) = blocking(move || {
        let scan = scan(&locs)?;
        // An upload in pieces that broke off goes on with the same zip, if
        // the save files are still the ones in it.
        if let Some(p) =
            kept.filter(|p| p.matches(&scan.fingerprint, wanted_parent.as_deref(), force))
        {
            match fs::read(&kept_zip) {
                Ok(zip) if zip.len() as u64 == p.size && fsutil::sha256_hex(&zip) == p.sha256 => {
                    return Ok((scan, zip, true));
                }
                _ => log::info!(
                    "cloud saves for {id}: the zip of upload {} is gone; zipping again",
                    p.id
                ),
            }
        }
        let zip = build_zip(&id, &plat, &locs, &scan)?;
        Ok((scan, zip, false))
    })
    .await?;
    log::info!(
        "cloud saves for {game_id}: uploading ({why}): {}, {} bytes zipped{}, parent {}, force {force}",
        scan.describe(),
        zip.len(),
        if resumed { " (resuming)" } else { "" },
        parent.as_deref().unwrap_or("none"),
    );
    let max = state.cloud.max_bytes.load(Ordering::Relaxed);
    if max > 0 && zip.len() as u64 > max {
        return Err(Error::invalid(format!(
            "The saves are {} MB, more than the server's limit of {} MB, so they weren't uploaded.",
            zip.len() >> 20,
            max >> 20
        )));
    }
    let size = zip.len() as u64;
    // A large zip on a server not heard from yet: learn whether it takes
    // pieces before choosing.
    if size > chunked::PIECES_ABOVE && !state.cloud.pieces() {
        if let Err(e) = refresh_server(state, api).await {
            log::info!("cloud saves for {game_id}: couldn't recheck the server's features: {e}");
        }
    }
    let mut snapshot = None;
    if chunked::mode(state.cloud.pieces(), size) == chunked::Mode::Pieces {
        let sha = fsutil::sha256_hex(&zip);
        if !resumed {
            let path = pending_zip_path(state, game_id);
            let bytes = zip.clone();
            blocking(move || {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension("zip.tmp");
                fs::write(&tmp, &bytes)?;
                fs::rename(&tmp, &path)?;
                Ok(())
            })
            .await?;
        }
        let started_at = now();
        let job = chunked::Job {
            game_id,
            platform,
            parent: parent.as_deref(),
            force,
            zip: &zip,
            sha256: &sha,
            fingerprint: &scan.fingerprint,
            started_at: &started_at,
        };
        let sent = chunked::send(api, &job, pending, |p| {
            store_sync(state, game_id, |s| s.pieces = p.cloned());
        })
        .await?;
        match sent {
            chunked::Sent::Done(s) => snapshot = Some(s),
            chunked::Sent::Conflict => {
                log::info!(
                    "cloud saves for {game_id}: the server refused the upload, the cloud version moved on from {}",
                    parent.as_deref().unwrap_or("nothing")
                );
                return Ok(Upload::Conflict);
            }
            chunked::Sent::Unsupported => {
                log::info!("cloud saves for {game_id}: the server doesn't take uploads in pieces; sending it in one request");
                store_sync(state, game_id, |s| s.pieces = None);
            }
        }
    }
    let snapshot = match snapshot {
        Some(s) => s,
        None => {
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                match api
                    .upload_save(game_id, platform, parent.as_deref(), force, zip.clone())
                    .await
                {
                    Ok(s) => break s,
                    Err(e) if e.is_api("conflict") => {
                        log::info!(
                            "cloud saves for {game_id}: the server refused the upload, the cloud version moved on from {}",
                            parent.as_deref().unwrap_or("nothing")
                        );
                        return Ok(Upload::Conflict);
                    }
                    Err(Error::Api { status: 413, .. }) => {
                        return Err(Error::invalid(chunked::too_large(
                            size,
                            state.cloud.pieces(),
                        )))
                    }
                    // A 400 can be a corrupted upload (hash mismatch): try once more.
                    Err(Error::Api { status: 400, .. }) if attempt < 2 => continue,
                    Err(e) if e.is_retryable() && attempt < 3 => {
                        log::warn!("cloud saves for {game_id}: upload attempt {attempt} failed: {e}; retrying");
                        tokio::time::sleep(Duration::from_secs(5 * u64::from(attempt))).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    };
    log::info!(
        "cloud saves for {game_id}: uploaded as {} (fingerprint {})",
        snapshot.id,
        short(&scan.fingerprint)
    );
    store_sync(state, game_id, |s| {
        mark_synced(
            s,
            snapshot.id.clone(),
            scan.fingerprint.clone(),
            synced_bases,
        );
    });
    Ok(Upload::Done)
}

/// The record after a successful upload or restore.
pub(super) fn mark_synced(s: &mut GameSync, id: String, fingerprint: String, bases: Vec<String>) {
    s.synced_id = Some(id);
    s.synced_fingerprint = Some(fingerprint);
    s.fingerprint_version = FINGERPRINT_VERSION;
    s.synced_bases = Some(bases);
    s.synced_at = Some(now());
    s.conflict = false;
    s.restoring = None;
    s.pending_upload = false;
    s.last_error = None;
    s.last_error_at = None;
    s.failed_uploads = 0;
    s.played_unchanged_secs = 0;
    s.missing_after_play = false;
    s.pieces = None;
}

pub(super) fn record_failure(state: &AppState, game_id: &str, e: &Error) {
    log::warn!("cloud saves for {game_id}: upload failed: {e}");
    store_sync(state, game_id, |s| {
        s.pending_upload = true;
        s.last_error = Some(e.to_string());
        s.last_error_at = Some(now());
        s.failed_uploads += 1;
    });
}

/// What the sync record says once a restore is done.
pub(super) enum Mark {
    /// The restored snapshot is the synced state.
    Synced(String),
    /// An older version was restored on purpose: it differs from the cloud
    /// version `cloud_id` and still has to be uploaded over it.
    Pending { cloud_id: String },
    /// A local backup was restored: it uploads like any local change.
    LocalChange,
}

pub(super) enum RestoreOutcome {
    Done {
        files: usize,
    },
    /// The archive is empty and would wipe the local saves; not restored.
    WouldEmpty,
}

/// Downloads a cloud version and restores it over the local saves, after
/// backing those up.
#[allow(clippy::too_many_arguments)]
pub(super) async fn restore_cloud(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    cloud: &SaveSnapshot,
    max_bytes: u64,
    allow_empty: bool,
    mark: Mark,
) -> Result<RestoreOutcome> {
    let max = if max_bytes == 0 {
        MAX_UNPACKED
    } else {
        max_bytes
    };
    log::info!(
        "cloud saves for {game_id}: downloading {} ({} bytes, from {}, {})",
        cloud.id,
        cloud.size,
        cloud.device_name.as_deref().unwrap_or("unknown device"),
        cloud.created_at.as_deref().unwrap_or("unknown time")
    );
    let zip = api.download_save(&cloud.id, max).await?;
    restore_zip(
        state,
        game_id,
        platform,
        locs,
        zip,
        cloud.id.clone(),
        allow_empty,
        "before-cloud",
        mark,
    )
    .await
}

/// Backs up the local saves, then restores `zip` over them, staged and
/// marked in the record while files move.
#[allow(clippy::too_many_arguments)]
pub(super) async fn restore_zip(
    state: &AppState,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    zip: Vec<u8>,
    label: String,
    allow_empty: bool,
    reason: &'static str,
    mark: Mark,
) -> Result<RestoreOutcome> {
    let db = state.paths.cloud_saves();
    let backups = backups_dir(state, game_id);
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let outcome = blocking(move || {
        let archive = read_archive(&zip)?;
        let before = scan(&locs)?;
        let incoming = archive.save_files();
        log::info!(
            "cloud saves for {id}: restoring {label}: {incoming} save files ({} bytes); replacing {}; folders {}",
            archive.save_bytes(),
            before.describe(),
            describe_locations(&locs)
        );
        if !allow_empty && incoming == 0 && !before.files.is_empty() {
            log::info!("cloud saves for {id}: {label} holds no save files; not wiping the local ones");
            return Ok(RestoreOutcome::WouldEmpty);
        }
        if !before.files.is_empty() {
            let backup = backups::write(&backups, reason, &build_zip(&id, &plat, &locs, &before)?)?;
            log::info!("cloud saves for {id}: backed up the local saves to {}", backup.display());
        }
        let staged = prepare_restore(&archive, &plat, &locs)?;
        store_sync_at(&db, &id, |s| s.restoring = Some(label.clone()));
        let files = commit_restore(staged, &locs)?;
        let after = scan(&locs)?;
        log::info!("cloud saves for {id}: restored {label}: {}", after.describe());
        let synced_bases = bases(&locs);
        store_sync_at(&db, &id, |s| {
            match mark {
                Mark::Synced(sid) => mark_synced(s, sid, after.fingerprint.clone(), synced_bases),
                Mark::Pending { cloud_id } => {
                    // Never equal to a real fingerprint: counts as changed.
                    mark_synced(s, cloud_id, format!("restored:{label}"), synced_bases);
                    s.pending_upload = true;
                }
                Mark::LocalChange => s.pending_upload = true,
            }
            s.restoring = None;
        });
        Ok(RestoreOutcome::Done { files })
    })
    .await;
    // A restored snapshot replaces an upload of older local saves.
    tidy_pending_zip(state, game_id);
    outcome
}
