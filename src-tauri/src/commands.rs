//! Every function the frontend can call. Keep these thin: validate input, call
//! into the modules, shape the result. `src/lib/ipc.ts` mirrors this file.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

use crate::{
    api::{cap, Compat, Game, Me, UploadTargets, Version},
    cloudsaves, compat,
    downloads::{self, DownloadsView},
    error::{Error, Result},
    fsutil,
    installs::{self, InstallRecord},
    launcher,
    library::{self, GameEntry},
    pairing::{self, PairInfo},
    saves::{self, SaveContext, SaveEnv, SaveView},
    settings::{Settings, SettingsPatch},
    state::AppState,
    uploads,
};

type St<'a> = State<'a, AppState>;

// ---- App & session ----

#[derive(Serialize)]
pub struct AppInfo {
    version: &'static str,
    platform: &'static str,
    /// Prefix for artwork URLs (the custom protocol differs on Windows).
    asset_base: &'static str,
    /// A tray icon is up (Linux needs libayatana-appindicator).
    tray: bool,
}

#[tauri::command]
pub fn app_info(app: AppHandle) -> AppInfo {
    AppInfo {
        tray: crate::tray::available(&app),
        version: env!("CARGO_PKG_VERSION"),
        platform: library::host_platform(),
        asset_base: if cfg!(windows) {
            "http://ferric.localhost"
        } else {
            "ferric://localhost"
        },
    }
}

#[derive(Serialize)]
pub struct Session {
    server_url: Option<String>,
    signed_in: bool,
    /// Signed in, but the server can't be reached right now.
    offline: bool,
    me: Option<Me>,
    /// Whether this app and the server work together, and what it offers.
    /// Missing while signed out or offline.
    compat: Option<Compat>,
}

#[tauri::command]
pub async fn session_get(app: AppHandle, state: St<'_>) -> Result<Session> {
    let server_url = state.settings().server_url;
    let Ok(api) = state.api() else {
        return Ok(Session {
            server_url,
            signed_in: false,
            offline: false,
            me: None,
            compat: None,
        });
    };
    match api.me().await {
        Ok(me) => {
            let server = me.server.clone().unwrap_or_default();
            let compat = api.compat(Some(&server)).await;
            if let Some(message) = &compat.message {
                log::warn!("server compatibility: {message}");
            }
            state.cloud.set_server(
                &state,
                compat.has(cap::CLOUD_SAVES),
                server.max_save_snapshot_bytes,
                compat.has(cap::SAVE_CHUNKS),
            );
            tauri::async_runtime::spawn(async move {
                use tauri::Manager;
                launcher::flush_playtime(&app.state::<AppState>()).await;
                cloudsaves::upload_pending(&app).await;
            });
            Ok(Session {
                server_url,
                signed_in: true,
                offline: false,
                me: Some(me),
                compat: Some(compat),
            })
        }
        Err(Error::Unauthorized) => {
            state.forget_session();
            Ok(Session {
                server_url,
                signed_in: false,
                offline: false,
                me: None,
                compat: None,
            })
        }
        Err(e) if e.is_offline() => Ok(Session {
            server_url,
            signed_in: true,
            offline: true,
            me: None,
            compat: None,
        }),
        Err(e) => Err(e),
    }
}

#[tauri::command]
pub async fn pair_start(
    app: AppHandle,
    server_url: String,
    device_name: String,
) -> Result<PairInfo> {
    let name = device_name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err(Error::invalid("Device name must be 1–64 characters."));
    }
    pairing::start(app, &server_url, name).await
}

#[tauri::command]
pub fn pair_cancel(state: St<'_>) {
    pairing::cancel(&state);
}

/// Opens the approval page. The URL comes from the server via Rust, never from JS.
#[tauri::command]
pub fn pair_open_browser(app: AppHandle, state: St<'_>) -> Result<()> {
    let url = state
        .pairing
        .lock()
        .as_ref()
        .map(|p| p.open_url.clone())
        .ok_or_else(|| Error::invalid("No pairing in progress."))?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| Error::Internal(e.to_string()))
}

#[tauri::command]
pub async fn sign_out(app: AppHandle, state: St<'_>) -> Result<()> {
    state.downloads.cancel_all();
    state.uploads.pause_all();
    if let Ok(api) = state.api() {
        // Best effort: the token is forgotten locally either way.
        if let Err(e) = api.sign_out().await {
            log::warn!("server sign-out failed: {e}");
        }
    }
    state.forget_session();
    let _ = app.emit("library:changed", ());
    Ok(())
}

// ---- Library ----

#[derive(Serialize)]
pub struct LibraryView {
    games: Vec<GameEntry>,
    offline: bool,
}

/// Library entries. With `refresh`, asks the server; otherwise uses the cache
/// (cheap, used after every state change).
#[tauri::command]
pub async fn library_get(state: St<'_>, refresh: bool) -> Result<LibraryView> {
    let server = state.settings().server_url;
    let stale = {
        let lib = state.library.lock();
        lib.games.is_empty() || lib.server_url != server
    };
    let mut offline = false;
    if refresh || stale {
        match state.api()?.library().await {
            Ok(games) => {
                state.installs.lock().refresh_metadata(&games)?;
                {
                    let mut lib = state.library.lock();
                    lib.games = games;
                    lib.server_url = server;
                }
                state.save_library()?;
            }
            Err(e) if e.is_offline() => offline = true,
            Err(e) => return Err(unauthorized_guard(&state, e)),
        }
    }

    let mut games: Vec<Game> = state.library.lock().games.clone();
    // Installed games the server no longer lists still show (and still play).
    for r in state.installs.lock().all() {
        if !games.iter().any(|g| g.id == r.game.id) {
            games.push(r.game.clone());
        }
    }
    let mut entries: Vec<GameEntry> = games.into_iter().map(|g| entry(&state, g)).collect();
    entries.sort_by_cached_key(|e| e.game.display_title().to_lowercase());
    Ok(LibraryView {
        games: entries,
        offline,
    })
}

#[derive(Serialize)]
pub struct GameDetail {
    entry: GameEntry,
    /// Versions this computer can run, newest first (for rollback).
    versions: Vec<Version>,
    saves: Vec<SaveView>,
    /// Set when the build runs through Proton/Wine.
    compat: Option<CompatInfo>,
}

#[derive(Serialize)]
pub struct CompatInfo {
    /// This game's own tool choice (`None` = the default from Settings).
    tool: Option<String>,
    /// What will actually run it, e.g. "GE-Proton10-4 (via umu-launcher)".
    runner: Option<String>,
    /// Why it can't run, if nothing suitable is installed.
    error: Option<String>,
    prefix_dir: String,
}

#[tauri::command]
pub async fn game_get(state: St<'_>, game_id: String) -> Result<GameDetail> {
    let game = match fetch_game(&state, &game_id).await {
        Ok(g) => g,
        Err(e) if e.is_offline() => cached_game(&state, &game_id)?,
        Err(e) => return Err(unauthorized_guard(&state, e)),
    };
    let record = state.installs.lock().get(&game_id).cloned();
    let entry = entry(&state, game);
    let game = &entry.game;
    let compat = entry.compat.then(|| {
        let tool = record.as_ref().and_then(|r| r.compat_tool.clone());
        let runner = runner_for(&state, record.as_ref());
        CompatInfo {
            tool,
            runner: runner.as_ref().ok().map(|r| r.describe()),
            error: runner.err().map(|e| e.to_string()),
            prefix_dir: prefix_root(&state, game, record.as_ref())
                .display()
                .to_string(),
        }
    });
    Ok(GameDetail {
        versions: library::host_versions(game),
        saves: saves::views(game, &save_context(&state, game, record.as_ref())),
        compat,
        entry,
    })
}

// ---- Downloads ----

/// Installs, updates, resumes or rolls back. `version_id: None` means "the
/// current version for my channel".
#[tauri::command]
pub async fn install_game(
    app: AppHandle,
    state: St<'_>,
    game_id: String,
    version_id: Option<String>,
) -> Result<()> {
    if state.running.is_running(&game_id) {
        return Err(Error::invalid("Close the game before updating it."));
    }
    crate::moves::ensure_not_moving(&state, &game_id)?;
    let game = fetch_game(&state, &game_id)
        .await
        .map_err(|e| unauthorized_guard(&state, e))?;
    let beta = state.settings().beta;
    let installed = state.installs.lock().get(&game_id).cloned();
    let platform = library::installed_platform(installed.as_ref());
    let current = library::target_version(&game.versions, platform, beta).cloned();
    let target = match &version_id {
        Some(id) => game
            .versions
            .iter()
            .find(|v| &v.id == id && library::is_runnable(&v.platform))
            .cloned()
            .ok_or_else(|| Error::invalid("That version isn't available for this computer."))?,
        None => current.clone().ok_or_else(|| {
            Error::invalid("There's no version of this game for this computer yet.")
        })?,
    };
    // Choosing another platform's current build (e.g. the Windows build over
    // the Linux one) switches platform without pinning; older builds pin.
    let pin = library::current_version(&game.versions, &target.platform, beta)
        .is_none_or(|c| c.id != target.id);
    state.downloads.enqueue(downloads::Request {
        game,
        target,
        verify: false,
        pin,
    })?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

/// Re-hashes every file and repairs anything that doesn't match.
#[tauri::command]
pub fn verify_game(app: AppHandle, state: St<'_>, game_id: String) -> Result<()> {
    if state.running.is_running(&game_id) {
        return Err(Error::invalid("Close the game before verifying it."));
    }
    crate::moves::ensure_not_moving(&state, &game_id)?;
    let record = state
        .installs
        .lock()
        .get(&game_id)
        .cloned()
        .ok_or_else(|| Error::invalid("The game isn't installed."))?;
    let target = record
        .pending
        .map(|p| p.target)
        .or(record.version)
        .ok_or_else(|| Error::invalid("The game isn't installed."))?;
    state.downloads.enqueue(downloads::Request {
        game: record.game,
        target,
        verify: true,
        pin: record.pinned,
    })?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

/// Pauses the active download (resumable) or removes a queued one.
#[tauri::command]
pub fn cancel_download(app: AppHandle, state: St<'_>, game_id: String) {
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
    state.downloads.pause_all();
    let _ = app.emit("library:changed", ());
}

#[tauri::command]
pub fn downloads_resume_all(app: AppHandle, state: St<'_>) {
    state.downloads.resume_all();
    let _ = app.emit("library:changed", ());
}

/// Quits even when closing the window would only hide it.
#[tauri::command]
pub async fn quit_app(app: AppHandle) {
    crate::tray::quit(&app).await;
}

#[tauri::command]
pub async fn uninstall_game(app: AppHandle, state: St<'_>, game_id: String) -> Result<()> {
    crate::moves::ensure_not_moving(&state, &game_id)?;
    if state.running.is_running(&game_id) {
        return Err(Error::invalid("Close the game before uninstalling it."));
    }
    if state.downloads.state_of(&game_id).is_some() {
        return Err(Error::invalid("Cancel the download before uninstalling."));
    }
    let Some(record) = state.installs.lock().get(&game_id).cloned() else {
        return Ok(());
    };
    let (dir, id) = (record.install_dir.clone(), game_id.clone());
    tokio::task::spawn_blocking(move || installs::remove_install_dir(&dir, &id)).await??;
    fsutil::remove_file_if_exists(&state.paths.journal(&game_id))?;
    state.installs.lock().remove(&game_id)?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

// ---- Playing ----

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

// ---- Windows games on Linux ----

#[derive(Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CompatToolsView {
    /// False on Windows/macOS, where games only run natively.
    supported: bool,
    umu: Option<String>,
    tools: Vec<compat::Tool>,
    /// What "Automatic" resolves to right now.
    automatic: Option<String>,
    error: Option<String>,
}

#[tauri::command]
pub fn compat_tools(state: St<'_>) -> CompatToolsView {
    let tools = compat::detect(&state.paths.compat_tools());
    let auto = compat::resolve(&tools, None);
    CompatToolsView {
        supported: compat::needs_compat("windows"),
        umu: tools.umu.as_ref().map(|p| p.display().to_string()),
        automatic: auto.as_ref().ok().map(|r| r.describe()),
        error: auto.err().map(|e| e.to_string()),
        tools: tools.tools,
    }
}

/// Sets this game's compatibility tool. `None` or `""` = use the default.
#[tauri::command]
pub fn set_game_compat_tool(
    app: AppHandle,
    state: St<'_>,
    game_id: String,
    tool: Option<String>,
) -> Result<()> {
    if state.installs.lock().get(&game_id).is_none() {
        return Err(Error::invalid("Install the game first."));
    }
    let tool = tool.filter(|t| !t.is_empty());
    state
        .installs
        .lock()
        .update(&game_id, |r| r.compat_tool = tool)?;
    let _ = app.emit("library:changed", ());
    Ok(())
}

/// Opens the game's Wine prefix (its `drive_c`, where Windows saves live).
#[tauri::command]
pub fn open_prefix_dir(app: AppHandle, state: St<'_>, game_id: String) -> Result<()> {
    let record = state.installs.lock().get(&game_id).cloned();
    let game = match &record {
        Some(r) => r.game.clone(),
        None => cached_game(&state, &game_id)?,
    };
    let root = prefix_root(&state, &game, record.as_ref());
    let drive_c = compat::wine_prefix(&root).join("drive_c");
    let target = [drive_c, root]
        .into_iter()
        .find(|p| p.is_dir())
        .ok_or_else(|| {
            Error::invalid("The Wine prefix is created the first time you play the game.")
        })?;
    open_path(&app, &target.display().to_string())
}

// ---- Settings ----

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

/// Shows a native folder picker. Returns `None` if the user cancelled.
#[tauri::command]
pub async fn pick_library_dir(app: AppHandle) -> Result<Option<String>> {
    pick_folder(&app).await
}

// ---- Uploads (admins only; the server answers 403 for everyone else) ----

#[tauri::command]
pub async fn upload_targets(state: St<'_>) -> Result<UploadTargets> {
    state
        .api()?
        .upload_targets()
        .await
        .map_err(|e| unauthorized_guard(&state, e))
}

/// Shows a folder picker for the version to upload, then scans it.
#[tauri::command]
pub async fn upload_pick_dir(app: AppHandle) -> Result<Option<uploads::ScanSummary>> {
    let Some(dir) = pick_folder(&app).await? else {
        return Ok(None);
    };
    upload_scan(dir).await.map(Some)
}

/// Shows a file picker for a single console game image, then summarizes it.
#[tauri::command]
pub async fn upload_pick_file(app: AppHandle) -> Result<Option<uploads::ScanSummary>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_file(move |p| {
        let _ = tx.send(p);
    });
    let picked = rx.await.map_err(|e| Error::Internal(e.to_string()))?;
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || uploads::summarize_file(&path).map(Some)).await?
}

/// Summarizes a folder: file count, size, platform guess, launch candidates.
#[tauri::command]
pub async fn upload_scan(dir: String) -> Result<uploads::ScanSummary> {
    tokio::task::spawn_blocking(move || {
        let dir = PathBuf::from(dir);
        let files = uploads::scan(&dir)?;
        Ok(uploads::summarize(&dir, &files))
    })
    .await?
}

#[tauri::command]
pub async fn upload_start(app: AppHandle, request: uploads::StartRequest) -> Result<String> {
    uploads::start(&app, request).await
}

#[tauri::command]
pub async fn uploads_list(state: St<'_>) -> Result<Vec<uploads::UploadView>> {
    uploads::list(&state)
        .await
        .map_err(|e| unauthorized_guard(&state, e))
}

#[tauri::command]
pub fn upload_resume(app: AppHandle, id: String) -> Result<()> {
    uploads::resume(&app, &id)
}

/// Stops sending; the upload stays on the server and can be resumed.
#[tauri::command]
pub fn upload_pause(state: St<'_>, id: String) {
    state.uploads.pause(&id);
}

#[tauri::command]
pub async fn upload_cancel(app: AppHandle, id: String) -> Result<()> {
    uploads::cancel(&app, &id).await
}

// ---- Helpers ----

/// Shows a native folder picker. `None` if the user cancelled.
pub(crate) async fn pick_folder(app: &AppHandle) -> Result<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |p| {
        let _ = tx.send(p);
    });
    let picked = rx.await.map_err(|e| Error::Internal(e.to_string()))?;
    Ok(picked
        .and_then(|p| p.into_path().ok())
        .map(|p| p.display().to_string()))
}

fn entry(state: &AppState, game: Game) -> GameEntry {
    let record = state.installs.lock().get(&game.id).cloned();
    let download = state.downloads.state_of(&game.id);
    let running = state.running.is_running(&game.id);
    library::build_entry(
        game,
        record.as_ref(),
        state.settings().beta,
        download,
        running,
    )
}

/// The runner a game would use right now (its own choice, else the default).
fn runner_for(state: &AppState, record: Option<&InstallRecord>) -> Result<compat::Runner> {
    let tools = compat::detect(&state.paths.compat_tools());
    let choice = record
        .and_then(|r| r.compat_tool.clone())
        .or(state.settings().compat_tool);
    compat::resolve(&tools, choice.as_deref())
}

fn prefix_root(state: &AppState, game: &Game, record: Option<&InstallRecord>) -> PathBuf {
    // The launcher names a new prefix after the installed copy's game
    // record; use the same one so saves and the game agree.
    record
        .and_then(|r| r.prefix_dir.clone())
        .unwrap_or_else(|| {
            compat::default_prefix(&state.paths.data, record.map_or(game, |r| &r.game))
        })
}

/// Which save entries apply and where their variables point: Windows builds
/// running through Proton/Wine resolve Windows paths inside the prefix.
pub(crate) fn save_context(
    state: &AppState,
    game: &Game,
    record: Option<&InstallRecord>,
) -> SaveContext {
    let platform = library::installed_platform(record)
        .map(str::to_string)
        .or_else(|| {
            library::target_version(&game.versions, None, state.settings().beta)
                .map(|v| v.platform.clone())
        })
        .unwrap_or_else(|| library::host_platform().to_string());
    let env = if compat::needs_compat(&platform) {
        let root = prefix_root(state, game, record);
        let proton = runner_for(state, record).map_or(true, |r| r.is_proton());
        SaveEnv::Prefix {
            user: compat::prefix_user(&root, proton),
            root,
        }
    } else {
        SaveEnv::Native
    };
    SaveContext {
        platform,
        install_dir: record.map(|r| r.install_dir.clone()),
        env,
    }
}

/// Fetches a game fresh from the server and updates the caches.
pub(crate) async fn fetch_game(state: &AppState, game_id: &str) -> Result<Game> {
    let game = state.api()?.game(game_id).await?;
    {
        let mut lib = state.library.lock();
        match lib.games.iter_mut().find(|g| g.id == game.id) {
            Some(g) => *g = game.clone(),
            None => lib.games.push(game.clone()),
        }
    }
    state.save_library()?;
    state
        .installs
        .lock()
        .refresh_metadata(std::slice::from_ref(&game))?;
    Ok(game)
}

fn cached_game(state: &AppState, game_id: &str) -> Result<Game> {
    let from_lib = state
        .library
        .lock()
        .games
        .iter()
        .find(|g| g.id == game_id)
        .cloned();
    from_lib
        .or_else(|| state.installs.lock().get(game_id).map(|r| r.game.clone()))
        .ok_or_else(|| Error::invalid("This game isn't available offline."))
}

/// Forgets a revoked token so the UI drops back to the pairing screen.
pub(crate) fn unauthorized_guard(state: &AppState, e: Error) -> Error {
    if matches!(e, Error::Unauthorized) {
        state.forget_session();
    }
    e
}

fn open_path(app: &AppHandle, path: &str) -> Result<()> {
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| Error::Internal(e.to_string()))
}
