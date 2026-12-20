//! TV mode: the fullscreen, gamepad-driven library in `src/tv/`.
//!
//! The frontend decides what to show; this module only answers whether to
//! start in TV mode (the `--tv` argument or Settings → "Start in TV mode") and
//! switches the window in and out of fullscreen, which the webview has no
//! permission to do itself. Controllers are read natively while TV mode is on
//! (see `gamepad.rs`).
//!
//! Emits `tv:enter` when another launch asks for TV mode (a `--tv` shortcut
//! started while Ferric is already running).

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{AppHandle, Emitter, Manager, State};

use crate::{error::Result, state::AppState};

/// Starts Ferric in TV mode, e.g. from a Steam or handheld shortcut.
pub const TV_ARG: &str = "--tv";

/// Whether this process was started with [`TV_ARG`].
#[derive(Default)]
pub struct TvLaunch(AtomicBool);

impl TvLaunch {
    pub fn from_env() -> Self {
        Self(AtomicBool::new(wants_tv(std::env::args())))
    }
}

/// Whether the command line asks for TV mode. The first item is the program.
pub fn wants_tv<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .skip(1)
        .take_while(|a| a.as_ref() != "--")
        .any(|a| a.as_ref() == TV_ARG)
}

/// Whether TV mode should open when the window first loads.
fn start_in_tv(launched_with_arg: bool, setting: bool) -> bool {
    launched_with_arg || setting
}

/// A second launch with `--tv` (single instance): show the window in TV mode.
pub fn on_second_launch(app: &AppHandle, args: &[String]) {
    if wants_tv(args) {
        let _ = app.emit("tv:enter", ());
    }
}

#[tauri::command]
pub fn tv_start(state: State<'_, AppState>, launch: State<'_, TvLaunch>) -> bool {
    start_in_tv(
        launch.0.load(Ordering::Relaxed),
        state.settings().start_in_tv,
    )
}

/// Fullscreen on entering TV mode, back to a normal window on leaving it. The
/// controllers are read natively for as long as TV mode is on.
#[tauri::command]
pub fn tv_fullscreen(app: AppHandle, on: bool) -> Result<()> {
    crate::gamepad::set_enabled(&app, on);
    if let Some(w) = app.get_webview_window("main") {
        w.set_fullscreen(on)?;
        if on {
            let _ = w.set_focus();
        }
    }
    Ok(())
}

/// What the native controller reader last reported (also sent as `tv:pads`),
/// for a frontend that started listening after it did.
#[tauri::command]
pub fn tv_pads() -> crate::gamepad::Snapshot {
    crate::gamepad::latest()
}

/// Puts a controller problem the webview noticed into the log file.
#[tauri::command]
pub fn tv_log(message: String) {
    log::warn!("TV mode: {}", message.chars().take(300).collect::<String>());
}

/// Brings the window back to the front after a game exits.
#[tauri::command]
pub fn tv_focus(app: AppHandle) {
    crate::tray::show_window(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_tv_argument() {
        assert!(wants_tv(["ferric", "--tv"]));
        assert!(wants_tv(["ferric", "--autostart", "--tv"]));
        assert!(wants_tv(vec![
            "/usr/bin/ferric".to_string(),
            "--tv".to_string()
        ]));
    }

    #[test]
    fn ignores_other_arguments() {
        assert!(!wants_tv(["ferric"]));
        assert!(!wants_tv::<[&str; 0], &str>([]));
        assert!(!wants_tv(["ferric", "--autostart"]));
        assert!(!wants_tv(["ferric", "--tv=1"]));
        assert!(!wants_tv(["ferric", "--TV"]));
        assert!(!wants_tv(["ferric", "tv"]));
    }

    #[test]
    fn the_program_path_is_not_an_argument() {
        assert!(!wants_tv(["--tv"]));
    }

    #[test]
    fn stops_at_double_dash() {
        assert!(!wants_tv(["ferric", "--", "--tv"]));
    }

    #[test]
    fn argument_or_setting_starts_in_tv() {
        assert!(!start_in_tv(false, false));
        assert!(start_in_tv(true, false));
        assert!(start_in_tv(false, true));
        assert!(start_in_tv(true, true));
    }

    #[test]
    fn start_in_tv_setting_is_off_by_default_and_patchable() {
        use crate::settings::{Settings, SettingsPatch};
        let mut s = Settings::default();
        assert!(!s.start_in_tv);
        // Older settings files don't have the field.
        let old: Settings = serde_json::from_str(r#"{"beta": true}"#).unwrap();
        assert!(!old.start_in_tv);
        let patch: SettingsPatch = serde_json::from_str(r#"{"start_in_tv": true}"#).unwrap();
        s.apply(patch).unwrap();
        assert!(s.start_in_tv);
        let other: SettingsPatch = serde_json::from_str(r#"{"beta": true}"#).unwrap();
        s.apply(other).unwrap();
        assert!(s.start_in_tv);
    }
}
