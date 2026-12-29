//! The game page's automatic update choice.

use serde::Serialize;
use tauri::State;

use crate::{error::Result, state::AppState};

#[derive(Serialize)]
pub struct AutoUpdateView {
    /// This game's own choice; `None` follows Settings.
    enabled: Option<bool>,
    /// What Settings says.
    default_on: bool,
}

#[tauri::command]
pub fn auto_update_get(state: State<'_, AppState>, game_id: String) -> AutoUpdateView {
    AutoUpdateView {
        enabled: state.auto_update.get(&game_id).enabled,
        default_on: state.settings().game_auto_update,
    }
}

/// Choosing again also forgets a version that was skipped.
#[tauri::command]
pub fn auto_update_set(
    state: State<'_, AppState>,
    game_id: String,
    enabled: Option<bool>,
) -> Result<()> {
    state.auto_update.update(&game_id, |g| {
        g.enabled = enabled;
        g.skipped = None;
    })
}
