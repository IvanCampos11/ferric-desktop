//! Settings → "Start with the system", through tauri-plugin-autostart (an
//! XDG autostart entry on Linux, a Run registry value on Windows). The entry
//! passes `tray::AUTOSTART_ARG` so a login start can stay in the tray.

use tauri::{AppHandle, Manager};
use tauri_plugin_autostart::ManagerExt;

use crate::{
    error::{Error, Result},
    state::AppState,
};

/// Adds or removes the login entry.
pub fn set(app: &AppHandle, on: bool) -> Result<()> {
    let launcher = app.autolaunch();
    let result = if on {
        launcher.enable()
    } else if launcher.is_enabled().unwrap_or(true) {
        launcher.disable()
    } else {
        Ok(())
    };
    result.map_err(|e| Error::Internal(format!("Couldn't change the login entry: {e}")))
}

/// On start, makes the login entry match the setting. Re-writing it also
/// keeps its path current after the app (or AppImage) moved.
pub fn sync(app: &AppHandle) {
    let on = app.state::<AppState>().settings().start_with_system;
    if let Err(e) = set(app, on) {
        log::warn!("{e}");
    }
}
