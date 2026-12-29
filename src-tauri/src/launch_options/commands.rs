//! Launch option commands for the game page.

use serde::Serialize;
use tauri::State;
use ts_rs::TS;

use super::LaunchOptions;
use crate::{error::Result, state::AppState};

#[derive(Serialize, TS)]
#[ts(export)]
pub struct LaunchOptionsView {
    options: LaunchOptions,
    // MangoHud and GameMode are only offered on Linux.
    linux: bool,
    mangohud_available: bool,
    gamemode_available: bool,
}

#[tauri::command]
pub fn launch_options_get(state: State<'_, AppState>, game_id: String) -> LaunchOptionsView {
    LaunchOptionsView {
        options: super::load(&state.paths.data, &game_id),
        linux: cfg!(target_os = "linux"),
        mangohud_available: super::find_tool("mangohud").is_some(),
        gamemode_available: super::find_tool("gamemoderun").is_some(),
    }
}

/// Saves a game's options; they apply from the next launch.
#[tauri::command]
pub fn launch_options_set(
    state: State<'_, AppState>,
    game_id: String,
    options: LaunchOptions,
) -> Result<()> {
    super::save(&state.paths.data, &game_id, options)
}
