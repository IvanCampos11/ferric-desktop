//! Updating Ferric itself from GitHub Releases.
//!
//! The release workflow signs the Windows installer and the Linux AppImage and
//! publishes `latest.json` on every release. The `releases/latest/download`
//! URL always points at the newest **stable** release. People who opt into
//! pre-releases (Settings → Updates) check the `update-channel-prerelease`
//! release instead, whose `latest.json` is replaced by every release, stable
//! or not, so it always names the newest build. The public key in `tauri.conf.json` rejects anything not signed
//! with our release key.
//!
//! Everything runs in Rust; the webview only calls these commands and listens
//! to `update:available` / `update:progress`.

use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{Error, Result};

/// Updates for people who opted into pre-releases.
const PRERELEASE_ENDPOINT: &str =
    "https://github.com/IvanCampos11/ferric-desktop/releases/download/update-channel-prerelease/latest.json";

/// Where people can download a release by hand.
const RELEASES_URL: &str = "https://github.com/IvanCampos11/ferric-desktop/releases/latest";
/// First check shortly after start, then this often while the app runs.
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// The update found by the last check, kept so `update_install` installs
/// exactly what the user was shown.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    current: String,
    available: bool,
    version: Option<String>,
    notes: Option<String>,
    date: Option<String>,
    /// False when this copy can't replace itself (a .deb/.rpm install on
    /// Linux): the UI offers the download page instead.
    can_install: bool,
}

#[derive(Serialize, Clone)]
struct Progress {
    done: u64,
    total: Option<u64>,
}

/// Only Windows installs and AppImages can update in place; packages from
/// .deb/.rpm belong to the system package manager.
fn can_self_install() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("APPIMAGE").is_some()
    } else {
        true
    }
}

async fn check_now(app: &AppHandle) -> Result<UpdateInfo> {
    let prereleases = app
        .state::<crate::state::AppState>()
        .settings()
        .app_prereleases;
    let mut builder = app.updater_builder();
    if prereleases {
        let url = url::Url::parse(PRERELEASE_ENDPOINT).expect("valid constant URL");
        builder = builder
            .endpoints(vec![url])
            .map_err(|e| Error::Internal(format!("updater unavailable: {e}")))?;
    }
    let updater = builder
        .build()
        .map_err(|e| Error::Internal(format!("updater unavailable: {e}")))?;
    let update = updater
        .check()
        .await
        .map_err(|e| Error::Internal(format!("Couldn't check for updates: {e}")))?;
    let info = UpdateInfo {
        current: app.package_info().version.to_string(),
        available: update.is_some(),
        version: update.as_ref().map(|u| u.version.clone()),
        notes: update.as_ref().and_then(|u| u.body.clone()),
        date: update.as_ref().and_then(|u| u.date.map(|d| d.to_string())),
        can_install: can_self_install(),
    };
    *app.state::<Pending>().0.lock() = update;
    Ok(info)
}

/// Checks in the background and tells the UI when an update shows up.
pub fn start_checker(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        let mut notified: Option<String> = None;
        loop {
            match check_now(&app).await {
                Ok(info) if info.available => {
                    // Once per version, not on every check.
                    if info.version.is_some() && info.version != notified {
                        notified = info.version.clone();
                        let version = info.version.as_deref().unwrap_or_default();
                        crate::notify::send(
                            &app,
                            "Ferric update available",
                            &format!("Ferric {version} is ready to install."),
                        );
                    }
                    let _ = app.emit("update:available", info);
                }
                Ok(_) => {}
                // Offline or GitHub unreachable: just try again later.
                Err(e) => log::info!("update check failed: {e}"),
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<UpdateInfo> {
    check_now(&app).await
}

/// Downloads, verifies and installs the update found by the last check, then
/// restarts Ferric. Downloads and uploads in progress resume after restart.
#[tauri::command]
pub async fn update_install(app: AppHandle, pending: State<'_, Pending>) -> Result<()> {
    if !can_self_install() {
        return Err(Error::invalid(
            "This copy of Ferric was installed from a package. Update it with your package manager or download the new version.",
        ));
    }
    let update = pending
        .0
        .lock()
        .take()
        .ok_or_else(|| Error::invalid("No update to install. Check for updates first."))?;
    let mut done: u64 = 0;
    let progress_app = app.clone();
    update
        .download_and_install(
            move |chunk, total| {
                done += chunk as u64;
                let _ = progress_app.emit("update:progress", Progress { done, total });
            },
            || {},
        )
        .await
        .map_err(|e| Error::Internal(format!("Update failed: {e}")))?;
    // On Windows the installer has already closed the app by now.
    app.restart();
}

#[tauri::command]
pub fn update_open_page(app: AppHandle) -> Result<()> {
    app.opener()
        .open_url(RELEASES_URL, None::<&str>)
        .map_err(|e| Error::Internal(e.to_string()))
}
