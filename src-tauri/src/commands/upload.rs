//! Upload (admins only; the server answers 403 for everyone else) commands, split out of `commands.rs`.

use super::*;

#[tauri::command]
pub async fn upload_targets(state: St<'_>) -> Result<UploadTargets> {
    state
        .api()?
        .upload_targets()
        .await
        .map_err(|e| unauthorized_guard(&state, e))
}

/// Shows a folder picker for the version to upload, then scans it.
#[tauri::command]
pub async fn upload_pick_dir(app: AppHandle) -> Result<Option<uploads::ScanSummary>> {
    let Some(dir) = pick_folder(&app).await? else {
        return Ok(None);
    };
    upload_scan(dir).await.map(Some)
}

/// Shows a file picker for a single console game image, then summarizes it.
#[tauri::command]
pub async fn upload_pick_file(app: AppHandle) -> Result<Option<uploads::ScanSummary>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_file(move |p| {
        let _ = tx.send(p);
    });
    let picked = rx.await.map_err(|e| Error::Internal(e.to_string()))?;
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || uploads::summarize_file(&path).map(Some)).await?
}

/// Summarizes a folder: file count, size, platform guess, launch candidates.
#[tauri::command]
pub async fn upload_scan(dir: String) -> Result<uploads::ScanSummary> {
    tokio::task::spawn_blocking(move || {
        let dir = PathBuf::from(dir);
        let files = uploads::scan(&dir)?;
        Ok(uploads::summarize(&dir, &files))
    })
    .await?
}

#[tauri::command]
pub async fn upload_start(app: AppHandle, request: uploads::StartRequest) -> Result<String> {
    uploads::start(&app, request).await
}

#[tauri::command]
pub async fn uploads_list(state: St<'_>) -> Result<Vec<uploads::UploadView>> {
    uploads::list(&state)
        .await
        .map_err(|e| unauthorized_guard(&state, e))
}

#[tauri::command]
pub fn upload_resume(app: AppHandle, id: String) -> Result<()> {
    uploads::resume(&app, &id)
}

/// Stops sending; the upload stays on the server and can be resumed.
#[tauri::command]
pub fn upload_pause(state: St<'_>, id: String) {
    state.uploads.pause(&id);
}

#[tauri::command]
pub async fn upload_cancel(app: AppHandle, id: String) -> Result<()> {
    uploads::cancel(&app, &id).await
}
