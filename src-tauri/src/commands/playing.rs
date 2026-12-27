//! Playing games and their saves commands, split out of `commands.rs`.

use super::*;

/// Syncs cloud saves (unless `skip_sync`), then starts the game. When local
/// and cloud saves both changed, returns the conflict instead of launching;
/// call `saves_resolve` and launch again.
// `async` so it runs on the Tokio runtime: spawning a `tokio::process` child
// from a sync command (the GTK main thread) panics and aborts the app.
#[tauri::command]
pub async fn launch_game(
    app: AppHandle,
    game_id: String,
    skip_sync: Option<bool>,
) -> Result<launcher::Launched> {
    launcher::launch(&app, &game_id, !skip_sync.unwrap_or(false)).await
}

/// Cloud save status for the game page. Separate from `game_get` because it
/// asks the server and hashes the save files; the page loads it afterwards.
#[tauri::command]
pub async fn saves_status(state: St<'_>, game_id: String) -> Result<cloudsaves::Status> {
    Ok(cloudsaves::status(&state, &game_id).await)
}

#[tauri::command]
pub async fn saves_restore(state: St<'_>, game_id: String, snapshot_id: String) -> Result<()> {
    cloudsaves::restore_snapshot(&state, &game_id, &snapshot_id).await
}

#[tauri::command]
pub async fn saves_resolve(state: St<'_>, game_id: String, keep: cloudsaves::Keep) -> Result<()> {
    cloudsaves::resolve(&state, &game_id, keep).await
}

/// Local backups of a game's saves, taken before anything replaced them.
#[tauri::command]
pub fn saves_backups(state: St<'_>, game_id: String) -> Vec<cloudsaves::LocalBackup> {
    cloudsaves::list_backups(&state, &game_id)
}

#[tauri::command]
pub async fn saves_restore_backup(state: St<'_>, game_id: String, name: String) -> Result<()> {
    cloudsaves::restore_backup(&state, &game_id, &name).await
}

#[tauri::command]
pub fn open_save_backups(app: AppHandle, state: St<'_>, game_id: String) -> Result<()> {
    let dir = cloudsaves::backups_folder(&state, &game_id)?;
    open_path(&app, &dir.display().to_string())
}

#[tauri::command]
pub fn stop_game(state: St<'_>, game_id: String) -> bool {
    state.running.stop(&game_id)
}

#[tauri::command]
pub fn open_install_dir(app: AppHandle, state: St<'_>, game_id: String) -> Result<()> {
    let dir = state
        .installs
        .lock()
        .get(&game_id)
        .map(|r| r.install_dir.clone())
        .ok_or_else(|| Error::invalid("The game isn't installed."))?;
    open_path(&app, &dir.display().to_string())
}

/// Opens the folder for save location `index` (as listed by `game_get`).
#[tauri::command]
pub fn open_save_location(
    app: AppHandle,
    state: St<'_>,
    game_id: String,
    index: usize,
) -> Result<()> {
    let record = state.installs.lock().get(&game_id).cloned();
    let game = match &record {
        Some(r) => r.game.clone(),
        None => cached_game(&state, &game_id)?,
    };
    let folder = saves::views(&game, &save_context(&state, &game, record.as_ref()))
        .into_iter()
        .nth(index)
        .and_then(|s| s.folder)
        .ok_or_else(|| {
            Error::invalid("That save folder doesn't exist yet. Play the game first.")
        })?;
    open_path(&app, &folder)
}
