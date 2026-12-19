//! The upload task: hash, ask the server what is missing, send the blobs.

use super::*;
use std::{
    collections::HashMap,
    path::Path,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::Semaphore, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{ApiClient, Manifest, MissingBlob, UploadInfo},
    error::{storage_backoff, Error, Result},
    fsutil,
    state::AppState,
};

/// Runs an upload task, then reports how it ended.
pub(super) fn spawn(
    app: &AppHandle,
    active: Arc<Active>,
    task: impl std::future::Future<Output = Result<crate::api::UploadFinished>> + Send + 'static,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let emitter = tauri::async_runtime::spawn(emit_progress(app.clone(), active.clone()));
        let result = task.await;
        emitter.abort();
        let id = active.id.lock().clone();
        state.uploads.0.lock().remove(&id);

        let paused = matches!(result, Err(Error::Cancelled));
        if let Err(e) = &result {
            if !paused {
                log::error!("upload {id} failed: {e}");
            }
            // Gone from the server (expired or cancelled elsewhere): forget it.
            if e.is_api("not_found") {
                remove_record(&state, &id);
            }
            if matches!(e, Error::Unauthorized) {
                state.forget_session();
                let _ = app.emit("session:expired", ());
            }
        }
        let (ok, error, game_id, version_id) = match result {
            Ok(f) => (true, None, Some(f.game_id), Some(f.version_id)),
            Err(e) => (false, (!paused).then(|| e.to_string()), None, None),
        };
        let what = format!("{} {}", active.title, active.version_name);
        match (&error, ok) {
            (_, true) => crate::notify::send(
                &app,
                "Upload finished",
                &format!("{what} is ready to download."),
            ),
            (Some(e), false) => crate::notify::send(&app, "Upload failed", &format!("{what}: {e}")),
            (None, false) => {}
        }
        let _ = app.emit(
            "uploads:finished",
            UploadDone {
                id,
                title: active.title.clone(),
                version_name: active.version_name.clone(),
                ok,
                paused,
                error,
                game_id,
                version_id,
            },
        );
        let _ = app.emit("library:changed", ());
    });
}

/// Sends the blobs the server is missing, then finishes.
pub(super) async fn run(
    state: &AppState,
    api: &ApiClient,
    record: &UploadRecord,
    manifest: Arc<Manifest>,
    active: &Arc<Active>,
    mut first: Option<UploadInfo>,
) -> Result<crate::api::UploadFinished> {
    let blobs = Arc::new(blob_index(&manifest));
    // A 409 on finish means blobs are missing: send them and try once more.
    for attempt in 0..2 {
        active.set_phase(UploadPhase::Checking, 0);
        let info = match first.take() {
            Some(i) => i,
            None => api.upload(&record.id).await?,
        };
        let total = info.missing.iter().map(|b| b.size).sum();
        active.set_phase(UploadPhase::Uploading, total);
        send_blobs(
            api,
            &record.id,
            &record.source_dir,
            &manifest,
            &blobs,
            info.missing,
            active,
        )
        .await?;

        active.set_phase(UploadPhase::Finishing, 0);
        match api.upload_finish(&record.id).await {
            Ok(done) => {
                remove_record(state, &record.id);
                return Ok(done);
            }
            Err(e) if e.is_api("conflict") && attempt == 0 => {
                log::warn!(
                    "finishing upload {} said blobs are missing; resending",
                    record.id
                );
            }
            Err(e) if e.is_api("conflict") => {
                return Err(Error::invalid(
                    "The server still reports missing files after resending them. Try again later.",
                ))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns on its last attempt")
}

pub(super) async fn send_blobs(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    manifest: &Arc<Manifest>,
    blobs: &Arc<HashMap<String, Blob>>,
    missing: Vec<MissingBlob>,
    active: &Arc<Active>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(PARALLEL_BLOBS));
    let stop = active.cancel.child_token();
    let mut set = JoinSet::new();
    let mut first_err: Option<Error> = None;

    for m in missing {
        let Some(&blob) = blobs.get(&m.hash) else {
            stop.cancel();
            first_err = Some(Error::invalid(
                "The server asked for data that isn't part of this upload. Cancel it and start again.",
            ));
            break;
        };
        let permit = tokio::select! {
            p = slots.clone().acquire_owned() => p.expect("never closed"),
            _ = stop.cancelled() => break,
        };
        let (api, id, dir, manifest, active, task_stop) = (
            api.clone(),
            id.to_string(),
            dir.to_path_buf(),
            manifest.clone(),
            active.clone(),
            stop.clone(),
        );
        set.spawn(async move {
            let _permit = permit;
            send_blob(
                &api, &id, &dir, &manifest, blob, &m.hash, &active, &task_stop,
            )
            .await
        });
        while let Some(r) = set.try_join_next() {
            if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
                stop.cancel();
                first_err.get_or_insert(e);
            }
        }
    }
    while let Some(r) = set.join_next().await {
        if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
            stop.cancel();
            if first_err
                .as_ref()
                .is_none_or(|f| matches!(f, Error::Cancelled))
            {
                first_err = Some(e);
            }
        }
    }
    if active.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    first_err.map_or(Ok(()), Err)
}

/// Reads one blob, checks it still has its hash, and sends it, with retries.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_blob(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    manifest: &Arc<Manifest>,
    blob: Blob,
    hash: &str,
    active: &Active,
    stop: &CancellationToken,
) -> Result<()> {
    let mut network_failures = 0;
    let mut storage_failures = 0;
    let mut rejected = 0;
    let sleep = |delay| async move {
        tokio::select! {
            _ = tokio::time::sleep(delay) => Ok(()),
            _ = stop.cancelled() => Err(Error::Cancelled),
        }
    };
    loop {
        let data = {
            let (dir, manifest, hash) = (dir.to_path_buf(), manifest.clone(), hash.to_string());
            blocking(move || {
                let path = blob_path(&manifest, blob);
                let data = read_blob(&dir, &manifest, blob).map_err(|_| changed(path))?;
                if fsutil::sha256_hex(&data) != hash {
                    return Err(changed(path));
                }
                Ok(data)
            })
            .await?
        };
        let len = data.len() as u64;
        let result = tokio::select! {
            r = api.upload_blob(id, hash, data) => r,
            _ = stop.cancelled() => return Err(Error::Cancelled),
        };
        match result {
            Ok(()) => {
                active.done.fetch_add(len, Ordering::Relaxed);
                return Ok(());
            }
            // The server got different bytes than the hash says: read and send again.
            Err(e) if e.is_api("bad_request") && rejected < 2 => {
                rejected += 1;
                log::warn!("blob {hash} rejected ({e}); resending");
            }
            Err(e) if e.is_api("bad_request") => {
                return Err(Error::invalid(format!(
                    "The server keeps rejecting {} ({e}). A file may be changing while it uploads.",
                    blob_path(manifest, blob)
                )))
            }
            Err(e) if e.is_storage_unavailable() && storage_failures < MAX_STORAGE_RETRIES => {
                storage_failures += 1;
                let delay = storage_backoff(storage_failures);
                log::warn!("server storage unavailable; retrying blob {hash} in {delay:?}");
                sleep(delay).await?;
            }
            Err(e) if e.is_retryable() && network_failures < MAX_NETWORK_RETRIES => {
                network_failures += 1;
                let delay = Duration::from_secs((1 << network_failures).min(16));
                log::warn!("blob {hash} failed ({e}); retrying in {delay:?}");
                sleep(delay).await?;
            }
            Err(e) => return Err(e),
        }
    }
}
