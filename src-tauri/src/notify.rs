//! Desktop notifications for things that happen in the background: downloads,
//! uploads, cloud save conflicts and new Ferric versions. Sent from Rust only;
//! the webview has no permission to show notifications itself.
//!
//! Only shown while Ferric's window isn't focused (the in-app toasts cover the
//! rest) and when Settings → Notifications is on.

use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::state::AppState;

/// Whether a notification should be shown at all.
pub fn wanted(enabled: bool, window_focused: bool) -> bool {
    enabled && !window_focused
}

pub fn send(app: &AppHandle, title: &str, body: &str) {
    let enabled = app.state::<AppState>().settings().notifications;
    // No window (or an error asking) counts as not focused.
    let focused = app
        .get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(false);
    if !wanted(enabled, focused) {
        return;
    }
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        log::info!("couldn't show a notification: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_when_enabled_and_in_the_background() {
        assert!(wanted(true, false));
        assert!(!wanted(true, true));
        assert!(!wanted(false, false));
        assert!(!wanted(false, true));
    }
}
