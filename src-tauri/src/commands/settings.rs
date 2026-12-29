//! Settings commands, split out of `commands.rs`.

use super::*;

#[tauri::command]
pub fn settings_get(state: St<'_>) -> Settings {
    state.settings()
}

#[tauri::command]
pub fn settings_update(app: AppHandle, state: St<'_>, patch: SettingsPatch) -> Result<Settings> {
    let before = state.settings();
    if let Some(on) = patch.start_with_system {
        crate::autostart::set(&app, on)?;
    }
    let s = state.update_settings(|s| s.apply(patch))?;
    state.downloads.limit.set(s.download_limit);
    if s.beta != before.beta {
        let _ = app.emit("library:changed", ());
    }
    if (s.lan_share, s.lan_port) != (before.lan_share, before.lan_port) {
        crate::lan::apply(&app);
    }
    if s.lan_share && !before.lan_share {
        crate::lan::start_backfill(app.clone());
    }
    Ok(s)
}

/// Whether this PC is sharing games on the network, and on which port.
#[tauri::command]
pub fn lan_status(app: AppHandle) -> crate::lan::Status {
    crate::lan::status(&app)
}
