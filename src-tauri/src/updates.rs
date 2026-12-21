//! Updating Ferric itself from GitHub Releases.
//!
//! The release workflow signs the Windows installer, the Linux AppImage, the
//! .deb and the .rpm, and publishes `latest.json` on every release with one
//! entry per kind of install (`linux-x86_64-appimage`, `linux-x86_64-deb`, …).
//! The updater plugin knows which kind this copy was built into, so an install
//! only ever gets its own kind of file. The `releases/latest/download` URL
//! always points at the newest **stable** release. People who opt into
//! pre-releases (Settings → Updates) check the `update-channel-prerelease`
//! release instead, whose `latest.json` is replaced by every release, stable
//! or not, so it always names the newest build. The public key in
//! `tauri.conf.json` rejects anything not signed with our release key.
//!
//! How an update is applied depends on the install (see `updates_policy`):
//! - Windows, macOS and AppImage replace themselves. With automatic updates
//!   on, they download in the background and install once no game is running
//!   and no download or upload is in progress and the window isn't in use.
//! - A .deb or .rpm is installed with `dpkg -i` / `rpm -U` through `pkexec`,
//!   which shows the system password prompt. That never happens unasked: the
//!   update downloads in the background, then waits for the user to choose
//!   "Restart to update".
//! - Anything else (Arch/AUR, Flatpak, a build from source) keeps the package
//!   manager's updates and gets a link to the download page.
//!
//! Everything runs in Rust; the webview only calls these commands and listens
//! to `update:available` / `update:progress` / `update:note`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::Serialize;
use tauri::utils::config::BundleType;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{Error, Result};
use crate::state::AppState;
use crate::updates_policy::{
    artifact_fits, classify, install_on_quit as install_on_quit_allowed, next_step, strip_deleted,
    unsupported_message, Bundle, Facts, InstallKind, Probe, Step, NO_FILE_MESSAGE,
};

/// Updates for people who opted into pre-releases.
const PRERELEASE_ENDPOINT: &str =
    "https://github.com/IvanCampos11/ferric-desktop/releases/download/update-channel-prerelease/latest.json";

/// Where people can download a release by hand.
const RELEASES_URL: &str = "https://github.com/IvanCampos11/ferric-desktop/releases/latest";
/// First check shortly after start, then this often while the app runs.
const FIRST_CHECK: Duration = Duration::from_secs(15);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How often the background updater looks at what to do with a pending update.
const TICK: Duration = Duration::from_secs(60);
/// After a failed background download or install, wait this long before trying again.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(30 * 60);
/// Between telling the user about an automatic install and doing it.
const INSTALL_DELAY: Duration = Duration::from_secs(5);
/// How long quitting waits for an update to install.
const QUIT_INSTALL_LIMIT: Duration = Duration::from_secs(120);

/// A downloaded, signature-checked update waiting in memory.
struct Ready {
    version: String,
    bytes: Arc<Vec<u8>>,
}

/// The update found by the last check, kept so `update_install` installs
/// exactly what the user was shown, and the file once it's downloaded.
#[derive(Default)]
pub struct Pending {
    update: Mutex<Option<Update>>,
    ready: Mutex<Option<Ready>>,
    /// Held while downloading or installing, so the background updater and a
    /// click on "Update" never do it twice.
    work: tokio::sync::Mutex<()>,
}

impl Pending {
    fn is_downloaded(&self) -> bool {
        let update = self.update.lock();
        let ready = self.ready.lock();
        matches!((update.as_ref(), ready.as_ref()), (Some(u), Some(r)) if u.version == r.version)
    }
}

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    current: String,
    available: bool,
    version: Option<String>,
    notes: Option<String>,
    date: Option<String>,
    /// False when this copy can't replace itself: the UI offers the download
    /// page instead (`blocked` says why).
    can_install: bool,
    /// `in_place`, `deb`, `rpm` or `unsupported`.
    kind: &'static str,
    /// Installing shows the system password prompt (`.deb` / `.rpm`).
    needs_password: bool,
    /// The update is already downloaded; installing it is quick.
    ready: bool,
    /// Why `can_install` is false.
    blocked: Option<String>,
}

#[derive(Serialize, Clone)]
struct Progress {
    done: u64,
    total: Option<u64>,
}

/// A message for the toasts (the webview shows it while it's open).
#[derive(Serialize, Clone)]
struct Note {
    text: String,
    error: bool,
}

fn tell(app: &AppHandle, text: impl Into<String>, error: bool) {
    let _ = app.emit(
        "update:note",
        Note {
            text: text.into(),
            error,
        },
    );
}

// ---- How this copy was installed ----

fn exe_path() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        PathBuf::from(strip_deleted(&exe.to_string_lossy()))
    })
}

fn in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
        .unwrap_or(false)
}

/// Whether `program args… exe` succeeds (the package database knows the file).
fn package_owns(program: &str, args: &[&str], exe: &Path) -> bool {
    Command::new(program)
        .args(args)
        .arg(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn bundle() -> Bundle {
    match tauri::utils::platform::bundle_type() {
        Some(BundleType::Deb) => Bundle::Deb,
        Some(BundleType::Rpm) => Bundle::Rpm,
        _ => Bundle::Other,
    }
}

fn probe() -> Probe {
    let mut p = Probe {
        linux: cfg!(target_os = "linux"),
        appimage: std::env::var_os("APPIMAGE").is_some(),
        sandboxed: std::env::var_os("FLATPAK_ID").is_some()
            || Path::new("/.flatpak-info").exists()
            || std::env::var_os("SNAP").is_some(),
        bundle: bundle(),
        owned_by_dpkg: false,
        owned_by_rpm: false,
        has_pkexec: false,
    };
    if p.linux && !p.appimage && !p.sandboxed {
        let exe = exe_path();
        match p.bundle {
            Bundle::Deb => p.owned_by_dpkg = package_owns("dpkg-query", &["-S"], exe),
            Bundle::Rpm => p.owned_by_rpm = package_owns("rpm", &["-qf"], exe),
            Bundle::Other => {}
        }
        p.has_pkexec = in_path("pkexec");
    }
    p
}

/// How this copy can be updated. Looked up once; it can't change while running.
fn install_kind() -> InstallKind {
    static KIND: OnceLock<InstallKind> = OnceLock::new();
    *KIND.get_or_init(|| {
        let kind = classify(&probe());
        log::info!("updates: this copy is {kind:?}");
        kind
    })
}

// ---- What the UI is told ----

fn update_fits(update: &Update) -> bool {
    artifact_fits(install_kind(), update.download_url.path())
}

fn describe(app: &AppHandle) -> UpdateInfo {
    let pending = app.state::<Pending>();
    let kind = install_kind();
    let update = pending.update.lock().clone();
    let fits = update.as_ref().map(update_fits).unwrap_or(true);
    let blocked = match kind {
        InstallKind::Unsupported(why) => Some(unsupported_message(why).to_string()),
        _ if !fits => Some(NO_FILE_MESSAGE.to_string()),
        _ => None,
    };
    UpdateInfo {
        current: app.package_info().version.to_string(),
        available: update.is_some(),
        version: update.as_ref().map(|u| u.version.clone()),
        notes: update.as_ref().and_then(|u| u.body.clone()),
        date: update.as_ref().and_then(|u| u.date.map(|d| d.to_string())),
        can_install: blocked.is_none(),
        kind: kind.name(),
        needs_password: kind.needs_password(),
        ready: pending.is_downloaded(),
        blocked,
    }
}

async fn check_now(app: &AppHandle) -> Result<UpdateInfo> {
    let prereleases = app.state::<AppState>().settings().app_prereleases;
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
    let pending = app.state::<Pending>();
    {
        // A download of an older version is no use for the new one.
        let mut ready = pending.ready.lock();
        let keep =
            matches!((&update, ready.as_ref()), (Some(u), Some(r)) if u.version == r.version);
        if !keep {
            *ready = None;
        }
    }
    *pending.update.lock() = update;
    Ok(describe(app))
}

// ---- Background updater ----

/// Checks in the background, tells the UI when an update shows up and, with
/// Settings → "Install updates automatically", downloads and installs it.
pub fn start_checker(app: AppHandle) {
    // Find out how this copy was installed now, while the executable is
    // certainly the one that was started.
    let _ = install_kind();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        let mut notified: Option<String> = None;
        let mut told_ready: Option<String> = None;
        let mut last_check: Option<Instant> = None;
        let mut hold_until: Option<Instant> = None;
        loop {
            if last_check.is_none_or(|t| t.elapsed() >= CHECK_EVERY) {
                last_check = Some(Instant::now());
                match check_now(&app).await {
                    Ok(info) if info.available => {
                        // Once per version, not on every check.
                        if info.version.is_some() && info.version != notified {
                            notified = info.version.clone();
                            // With automatic updates the user hears about it
                            // when it's downloaded or installing instead.
                            let auto = app.state::<AppState>().settings().auto_update;
                            if !(auto && info.can_install) {
                                let version = info.version.as_deref().unwrap_or_default();
                                crate::notify::send(
                                    &app,
                                    "Ferric update available",
                                    &format!("Ferric {version} is ready to install."),
                                );
                            }
                        }
                        let _ = app.emit("update:available", info);
                    }
                    Ok(_) => {}
                    // Offline or GitHub unreachable: just try again later.
                    Err(e) => log::info!("update check failed: {e}"),
                }
            }
            if hold_until.is_none_or(|t| Instant::now() >= t) {
                hold_until = auto_step(&app, &mut told_ready).await;
            }
            tokio::time::sleep(TICK).await;
        }
    });
}

fn window_focused(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .and_then(|w| w.is_focused().ok())
        .unwrap_or(false)
}

/// What the background updater looks at; `None` without a pending update.
fn facts(app: &AppHandle) -> Option<Facts> {
    let pending = app.state::<Pending>();
    let state = app.state::<AppState>();
    let fits = update_fits(pending.update.lock().as_ref()?);
    Some(Facts {
        auto: state.settings().auto_update,
        kind: install_kind(),
        fits,
        downloaded: pending.is_downloaded(),
        game_running: state.running.any(),
        transfers: state.downloads.is_busy() || state.uploads.is_busy(),
        window_focused: window_focused(app),
    })
}

/// One pass of the automatic updater. Returns when to try again after a failure.
async fn auto_step(app: &AppHandle, told_ready: &mut Option<String>) -> Option<Instant> {
    let f = facts(app)?;
    match next_step(&f) {
        Step::Nothing | Step::Wait => {}
        Step::Download => match download_in_background(app).await {
            Ok(()) => {
                // The bar can now say the update is ready.
                let _ = app.emit("update:available", describe(app));
            }
            Err(e) => {
                log::info!("background update download failed: {e}");
                return Some(Instant::now() + RETRY_AFTER_FAILURE);
            }
        },
        Step::TellReady => {
            let info = describe(app);
            if info.version.is_some() && info.version != *told_ready {
                *told_ready = info.version.clone();
                let version = info.version.clone().unwrap_or_default();
                let text = format!("Ferric {version} is ready. Restart to install it.");
                crate::notify::send(app, "Ferric update ready", &text);
                tell(app, text, false);
                let _ = app.emit("update:available", info);
            }
        }
        Step::InstallNow => {
            let version = describe(app).version.unwrap_or_default();
            let text = format!("Updating Ferric to {version} and restarting…");
            crate::notify::send(app, "Ferric is updating", &text);
            tell(app, text, false);
            tokio::time::sleep(INSTALL_DELAY).await;
            // Look again: a game may have started in the meantime.
            if facts(app).map(|f| next_step(&f)) != Some(Step::InstallNow) {
                return None;
            }
            match install_ready(app, false).await {
                Ok(()) => restart(app),
                Err(e) => {
                    log::warn!("automatic update failed: {e}");
                    tell(app, format!("The automatic update failed: {e}"), true);
                    return Some(Instant::now() + RETRY_AFTER_FAILURE);
                }
            }
        }
    }
    None
}

async fn download_in_background(app: &AppHandle) -> Result<()> {
    let pending = app.state::<Pending>();
    // Busy with a download or install already.
    let Ok(_guard) = pending.work.try_lock() else {
        return Ok(());
    };
    let Some(update) = pending.update.lock().clone() else {
        return Ok(());
    };
    if pending.is_downloaded() {
        return Ok(());
    }
    download(&pending, &update, |_, _| {}).await
}

/// Downloads and verifies an update into memory. The caller holds `work`.
async fn download(
    pending: &Pending,
    update: &Update,
    on_chunk: impl FnMut(usize, Option<u64>),
) -> Result<()> {
    let bytes = update
        .download(on_chunk, || {})
        .await
        .map_err(|e| Error::Internal(format!("Couldn't download the update: {e}")))?;
    // A newer check may have replaced the update meanwhile.
    let still_wanted = pending
        .update
        .lock()
        .as_ref()
        .is_some_and(|u| u.version == update.version);
    if still_wanted {
        *pending.ready.lock() = Some(Ready {
            version: update.version.clone(),
            bytes: Arc::new(bytes),
        });
    }
    Ok(())
}

/// Downloads (unless it already is) and installs the pending update. Does not
/// restart. For a package this is where the password prompt appears.
async fn install_ready(app: &AppHandle, with_progress: bool) -> Result<()> {
    let pending = app.state::<Pending>();
    let _guard = pending.work.lock().await;
    let update = pending
        .update
        .lock()
        .clone()
        .ok_or_else(|| Error::invalid("No update to install. Check for updates first."))?;
    let kind = install_kind();
    if let InstallKind::Unsupported(why) = kind {
        return Err(Error::invalid(unsupported_message(why)));
    }
    if !update_fits(&update) {
        return Err(Error::invalid(NO_FILE_MESSAGE));
    }
    if !pending.is_downloaded() {
        let mut done: u64 = 0;
        let progress_app = app.clone();
        download(&pending, &update, move |chunk, total| {
            done += chunk as u64;
            if with_progress {
                let _ = progress_app.emit("update:progress", Progress { done, total });
            }
        })
        .await?;
    }
    let bytes = pending
        .ready
        .lock()
        .as_ref()
        .filter(|r| r.version == update.version)
        .map(|r| r.bytes.clone())
        .ok_or_else(|| Error::invalid("The update changed while downloading. Try again."))?;
    let installing = update.clone();
    // A package install waits for the password prompt and the package manager.
    tokio::task::spawn_blocking(move || installing.install(bytes.as_slice()))
        .await
        .map_err(|e| Error::Internal(format!("Update failed: {e}")))?
        .map_err(|e| install_error(&e))
}

fn install_error(e: &tauri_plugin_updater::Error) -> Error {
    use tauri_plugin_updater::Error as E;
    match e {
        E::AuthenticationFailed => Error::invalid(
            "The password prompt was closed or the password wasn't accepted, so nothing was installed. Choose update again, or download the new version.",
        ),
        E::DebInstallFailed | E::PackageInstallFailed => Error::invalid(
            "The package manager couldn't install the update (or the password prompt was closed). Choose update again, or download the new version.",
        ),
        e => Error::Internal(format!("Update failed: {e}")),
    }
}

/// Starts the new version. A package install replaced our executable while it
/// ran, so `restart()` would look for a file that's gone; start the path
/// instead, a moment later so the single-instance check sees us gone.
fn restart(app: &AppHandle) {
    if install_kind().needs_password() {
        let _ = Command::new("sh")
            .arg("-c")
            .arg("sleep 1; exec \"$0\" \"$@\"")
            .arg(exe_path())
            .args(std::env::args_os().skip(1))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        app.exit(0);
        return;
    }
    // On Windows the installer has already closed the app by now.
    app.restart();
}

/// Called when quitting: installs a downloaded update that needs no password,
/// so the next start is already the new version.
pub async fn install_on_quit(app: &AppHandle) {
    let Some(f) = facts(app) else { return };
    if !install_on_quit_allowed(&f) {
        return;
    }
    log::info!("installing the downloaded update before quitting");
    match tokio::time::timeout(QUIT_INSTALL_LIMIT, install_ready(app, false)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => log::warn!("couldn't install the update while quitting: {e}"),
        Err(_) => log::warn!("installing the update while quitting took too long"),
    }
}

// ---- Commands ----

#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<UpdateInfo> {
    check_now(&app).await
}

/// Downloads (if the background updater hasn't), verifies and installs the
/// update found by the last check, then restarts Ferric. Downloads and uploads
/// in progress resume after restart. For a .deb/.rpm the system asks for the
/// password here.
#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<()> {
    install_ready(&app, true).await?;
    restart(&app);
    Ok(())
}

#[tauri::command]
pub fn update_open_page(app: AppHandle) -> Result<()> {
    app.opener()
        .open_url(RELEASES_URL, None::<&str>)
        .map_err(|e| Error::Internal(e.to_string()))
}
