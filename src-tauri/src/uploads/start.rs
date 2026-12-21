//! Starting, resuming and cancelling uploads.

use super::*;
use std::{collections::HashSet, fs, path::PathBuf, sync::Arc};

use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    api::{Manifest, NewGame, StartUpload, UploadLayout, UploadVersion},
    error::{Error, Result},
    fsutil,
    state::AppState,
};

/// What the user filled in to start an upload.
#[derive(Debug, Deserialize)]
pub struct StartRequest {
    pub source_dir: String,
    /// Add a version to this existing game...
    pub game_id: Option<String>,
    /// ...or create a new game.
    pub new_game: Option<NewGame>,
    pub version: UploadVersion,
    /// Upload only these files (relative to `source_dir`); empty = all.
    #[serde(default)]
    pub only: Vec<String>,
    /// Console title ID to set on the game.
    #[serde(default)]
    pub title_id: Option<String>,
}

/// A plain folder name: not empty, no separators, not starting with `.`.
pub(super) fn check_folder_name(what: &str, name: &str) -> Result<()> {
    let ok = !name.trim().is_empty()
        && name == name.trim()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
        && name.len() <= 255;
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "{what} must be a plain folder name: no slashes, and it can't start with a dot."
        )))
    }
}

/// The program a launch/setup command starts must be one of the uploaded files.
pub(super) fn check_command(what: &str, command: &str, files: &HashSet<&str>) -> Result<()> {
    if command.trim().is_empty() {
        return Err(Error::invalid(format!("Enter a {what}.")));
    }
    let Some((program, _)) = crate::launcher::split_command(command, |p| files.contains(p)) else {
        return Err(Error::invalid(format!(
            "The {what} has an unclosed quote or no program."
        )));
    };
    if !files.contains(program.as_str()) {
        return Err(Error::invalid(format!(
            "The {what} starts {program:?}, which isn't in the folder. Pick a program from the list."
        )));
    }
    Ok(())
}

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

/// Validates the request and scans the folder, then builds the manifest,
/// registers the upload and sends it, all in the background. Returns
/// `PREPARING`; `uploads:changed` fires once the server has assigned an id.
pub async fn start(app: &AppHandle, req: StartRequest) -> Result<String> {
    let state = app.state::<AppState>();
    let api = state.api()?;
    if !state.uploads.0.lock().is_empty() {
        return Err(Error::invalid(
            "Another upload is running. Pause it or wait for it to finish.",
        ));
    }
    let game_id = req.game_id.filter(|g| !g.is_empty());
    let new_game = req.new_game.filter(|_| game_id.is_none());
    match (&game_id, &new_game) {
        (Some(_), _) => {}
        (None, Some(g)) => check_folder_name("The game folder", &g.folder)?,
        (None, None) => return Err(Error::invalid("Choose a game, or create a new one.")),
    }
    let mut version = req.version;
    check_folder_name("The version name", &version.name)?;
    if !matches!(version.platform.as_str(), "windows" | "linux" | "macos")
        && !crate::emulators::is_emulated(&version.platform)
    {
        return Err(Error::invalid("Choose a platform."));
    }
    version.launch = version.launch.trim().to_string();
    version.setup = version
        .setup
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if version.channel.is_empty() {
        version.channel = "stable".into();
    }

    let source_dir = PathBuf::from(req.source_dir.trim());
    let files = {
        let dir = source_dir.clone();
        let only = req.only.clone();
        if only.is_empty() {
            blocking(move || scan(&dir)).await?
        } else {
            blocking(move || scan_only(&dir, &only)).await?
        }
    };
    if files.iter().all(|f| f.size == 0) {
        return Err(Error::invalid("That folder has no files to upload."));
    }
    let names: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    check_command("launch command", &version.launch, &names)?;
    if let Some(setup) = &version.setup {
        check_command("setup command", setup, &names)?;
    }
    let layout = api.upload_targets().await?.layout;
    if layout.chunk_size == 0 {
        return Err(Error::invalid(
            "The server sent an invalid upload layout. Is it up to date?",
        ));
    }

    let title = new_game
        .as_ref()
        .map(|g| g.title.clone().unwrap_or_else(|| g.folder.clone()))
        .unwrap_or_else(|| "Game".into());
    let active = Arc::new(Active::new(
        PREPARING,
        &title,
        &version.name,
        &source_dir,
        UploadPhase::Hashing,
    ));
    {
        let mut map = state.uploads.0.lock();
        if !map.is_empty() {
            return Err(Error::invalid(
                "Another upload is running. Pause it or wait for it to finish.",
            ));
        }
        map.insert(PREPARING.to_string(), active.clone());
    }
    let body = StartUpload {
        game_id,
        new_game,
        version,
        title_id: req
            .title_id
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
        manifest: Manifest {
            format: 2,
            chunk_size: layout.chunk_size,
            total_size: 0,
            files: Vec::new(),
            packs: Vec::new(),
        },
    };
    let app2 = app.clone();
    spawn(app, active.clone(), async move {
        let state = app2.state::<AppState>();
        prepare(&app2, &state, &active, body, files, layout).await
    });
    Ok(PREPARING.to_string())
}

/// Hashes the files, registers the upload, then sends what's missing.
pub(super) async fn prepare(
    app: &AppHandle,
    state: &AppState,
    active: &Arc<Active>,
    mut body: StartUpload,
    files: Vec<LocalFile>,
    layout: UploadLayout,
) -> Result<crate::api::UploadFinished> {
    let api = state.api()?;
    active.set_phase(UploadPhase::Hashing, files.iter().map(|f| f.size).sum());
    let manifest = {
        let (dir, files, active) = (active.source_dir.clone(), files.clone(), active.clone());
        blocking(move || generate(&dir, &files, layout, &active.done, &active.cancel)).await?
    };
    if active.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    active.set_phase(UploadPhase::Checking, 0);
    body.manifest = manifest.clone();
    let info = tokio::select! {
        r = api.upload_start(&body) => r.map_err(|e| match e {
            Error::Api { status: 409, message, .. } => Error::invalid(format!(
                "{message}. The version may already exist, or another upload of it is running."
            )),
            e => e,
        })?,
        _ = active.cancel.cancelled() => return Err(Error::Cancelled),
    };
    drop(body);

    let record = UploadRecord {
        id: info.id.clone(),
        server_url: api.server().to_string(),
        source_dir: active.source_dir.clone(),
        title: info
            .game_folder
            .clone()
            .filter(|_| active.title == "Game")
            .unwrap_or_else(|| active.title.clone()),
        version_name: active.version_name.clone(),
        total_size: info.total_size,
    };
    let sidecar = Sidecar {
        mtimes: files.iter().map(|f| f.mtime).collect(),
        manifest,
    };
    fsutil::write_json_atomic(&sidecar_path(state, &record.id), &sidecar)?;
    fsutil::write_json_atomic(&record_path(state, &record.id), &record)?;

    // From now on the upload is known by the server's id.
    {
        let mut map = state.uploads.0.lock();
        map.remove(PREPARING);
        *active.id.lock() = record.id.clone();
        map.insert(record.id.clone(), active.clone());
    }
    let _ = app.emit("uploads:changed", ());

    run(
        state,
        &api,
        &record,
        Arc::new(sidecar.manifest),
        active,
        Some(info),
    )
    .await
}

/// Resumes an upload saved on this computer.
pub fn resume(app: &AppHandle, id: &str) -> Result<()> {
    let state = app.state::<AppState>();
    if state.uploads.0.lock().contains_key(id) {
        return Ok(());
    }
    let record = find_record(&state, id).ok_or_else(|| {
        Error::invalid(
            "This upload was started on another computer, so it can only be cancelled here.",
        )
    })?;
    let active = Arc::new(Active::new(
        &record.id,
        &record.title,
        &record.version_name,
        &record.source_dir,
        UploadPhase::Checking,
    ));
    {
        let mut map = state.uploads.0.lock();
        if !map.is_empty() {
            return Err(Error::invalid(
                "Another upload is running. Pause it or wait for it to finish.",
            ));
        }
        map.insert(record.id.clone(), active.clone());
    }
    let app2 = app.clone();
    spawn(app, active.clone(), async move {
        let state = app2.state::<AppState>();
        let api = state.api()?;
        if api.server().as_str() != record.server_url {
            return Err(Error::invalid("This upload belongs to a different server."));
        }
        let path = sidecar_path(&state, &record.id);
        let dir = record.source_dir.clone();
        let sidecar = blocking(move || {
            let sidecar: Sidecar = serde_json::from_slice(&fs::read(&path)?).map_err(|_| {
                Error::invalid(
                    "This upload's saved file list is unreadable. Cancel it and start again.",
                )
            })?;
            check_unchanged(&dir, &sidecar)?;
            Ok(sidecar)
        })
        .await?;
        run(
            &state,
            &api,
            &record,
            Arc::new(sidecar.manifest),
            &active,
            None,
        )
        .await
    });
    Ok(())
}

/// Cancels on the server and forgets it locally.
pub async fn cancel(app: &AppHandle, id: &str) -> Result<()> {
    let state = app.state::<AppState>();
    state.uploads.pause(id);
    if id == PREPARING {
        return Ok(());
    }
    match state.api()?.upload_cancel(id).await {
        Ok(()) => {}
        Err(e) if e.is_api("not_found") => {}
        Err(e) => return Err(e),
    }
    remove_record(&state, id);
    Ok(())
}
