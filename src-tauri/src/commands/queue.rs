//! Download queue commands, split out of `commands.rs`.

use super::*;

/// Pauses the active download (resumable) or removes a queued one.
#[tauri::command]
pub fn cancel_download(app: AppHandle, state: St<'_>, game_id: String) {
    crate::auto_update::user_stopped(&state, Some(&game_id));
    if state.downloads.cancel(&game_id) {
        let _ = app.emit("library:changed", ());
    }
}

#[tauri::command]
pub fn downloads_get(state: St<'_>) -> DownloadsView {
    state.downloads.snapshot()
}

/// Pauses the active download and holds the queue.
#[tauri::command]
pub fn downloads_pause_all(app: AppHandle, state: St<'_>) {
    crate::auto_update::user_stopped(&state, None);
    state.downloads.pause_all();
    let _ = app.emit("library:changed", ());
}

#[tauri::command]
pub fn downloads_resume_all(app: AppHandle, state: St<'_>) {
    state.downloads.resume_all();
    let _ = app.emit("library:changed", ());
}
