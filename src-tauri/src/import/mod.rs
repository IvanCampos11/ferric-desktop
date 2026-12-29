//! Taking over a game that's already installed elsewhere (by Lutris, by hand,
//! from an old copy...), as long as it's a game from the Ferric server.
//!
//! 1. **Preview:** compare the folder with each version of the game the server
//!    has and pick the closest. Refuse folders that clearly aren't that game,
//!    or that are too broad to hand over.
//! 2. **Start:** optionally move the folder into Ferric's library (only when
//!    that's a rename on the same drive), record it as installed-but-unverified,
//!    copy saves out of the old Wine prefix for Windows games, and queue a
//!    **verify**: every file is checked against the server's hashes, anything
//!    different or missing is downloaded, and files that don't belong are
//!    removed (saves are kept). From then on Ferric owns the folder, like any
//!    game it installed itself.

mod lutris;
mod preview;
mod savecopy;

use std::{fs, path::PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::{
    api::{Game, Version},
    commands, compat, downloads,
    error::{Error, Result},
    installs::{self, InstallRecord, Pending},
    library,
    saves::{self, SaveContext, SaveEnv},
    state::AppState,
};

type St<'a> = State<'a, AppState>;

/// Versions tried when matching a folder (newest first).
const MAX_VERSIONS: usize = 8;
/// More stray files than this (or than the game has files) and we refuse:
/// that's probably not the game's own folder.
const MAX_EXTRAS: usize = 500;

#[derive(Serialize)]
pub struct Preview {
    pub root: String,
    pub version_id: String,
    pub version_name: Option<String>,
    pub platform: String,
    pub matched_files: u64,
    pub total_files: u64,
    pub matched_bytes: u64,
    pub total_bytes: u64,
    pub fetch_bytes: u64,
    pub extra_count: u64,
    pub extra_sample: Vec<String>,
    /// The Wine prefix saves would be copied from (Windows builds only).
    pub prefix: Option<String>,
    /// Save locations found in that prefix.
    pub saves: Vec<String>,
    /// Moving into the library is a rename (same drive) and not already there.
    pub can_move: bool,
    pub library_dir: String,
}

#[derive(Deserialize)]
pub struct StartRequest {
    pub root: String,
    pub version_id: String,
    /// `true`: move the folder into Ferric's library first.
    #[serde(default)]
    pub move_into_library: bool,
    pub prefix: Option<String>,
}

#[derive(Serialize)]
pub struct Started {
    pub install_dir: String,
    pub saves: savecopy::Copied,
}

/// Lutris installs, best match for this game first.
#[tauri::command]
pub async fn import_candidates(state: St<'_>, game_id: String) -> Result<Vec<lutris::Candidate>> {
    let title = {
        let lib = state.library.lock();
        lib.games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| g.display_title().to_string())
            .unwrap_or_default()
    };
    Ok(tokio::task::spawn_blocking(move || lutris::candidates(&title)).await?)
}

#[tauri::command]
pub async fn import_pick_dir(app: AppHandle) -> Result<Option<String>> {
    commands::pick_folder(&app).await
}

#[tauri::command]
pub async fn import_preview(
    state: St<'_>,
    game_id: String,
    dir: String,
    prefix: Option<String>,
) -> Result<Preview> {
    let game = load_game(&state, &game_id).await?;
    let api = state.api()?;
    let mut versions: Vec<Version> = game
        .versions
        .iter()
        .filter(|v| library::is_runnable(&v.platform))
        .cloned()
        .collect();
    versions.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    versions.truncate(MAX_VERSIONS);
    if versions.is_empty() {
        return Err(Error::invalid(
            "There's no version of this game for this computer.",
        ));
    }
    let mut manifests = Vec::new();
    for v in versions {
        let m = api.manifest(&v.id).await?.manifest;
        manifests.push((v, m));
    }

    let picked = PathBuf::from(&dir);
    let settings = state.settings();
    let guard = Guard::new(&state, &game_id);
    let game2 = game.clone();
    let best = tokio::task::spawn_blocking(move || -> Result<_> {
        if !picked.is_dir() {
            return Err(Error::invalid("That folder doesn't exist."));
        }
        let mut listings: Vec<(PathBuf, preview::Listing)> = Vec::new();
        let mut best: Option<(Version, PathBuf, preview::Comparison)> = None;
        for (v, m) in &manifests {
            let root = preview::find_root(&picked, v.launch_command.as_deref())
                .unwrap_or_else(|| picked.clone());
            let at = match listings.iter().position(|(r, _)| r == &root) {
                Some(i) => i,
                None => {
                    listings.push((root.clone(), preview::list(&root)?));
                    listings.len() - 1
                }
            };
            let listing = &listings[at].1;
            let c = preview::compare(m, listing, &saves::protected_globs(&game2, &v.platform));
            let better = best.as_ref().is_none_or(|(_, _, b)| {
                (c.matched_bytes, c.matched_files) > (b.matched_bytes, b.matched_files)
            });
            if better {
                best = Some((v.clone(), root, c));
            }
        }
        best.ok_or_else(|| Error::invalid("Nothing to compare."))
    })
    .await??;
    let (version, root, cmp) = best;

    if cmp.percent() < 25 {
        return Err(Error::invalid(format!(
            "This doesn't look like {}: only {}% of its files are in that folder. Pick the folder that has the game's files.",
            game.display_title(),
            cmp.percent()
        )));
    }
    guard.check(&root)?;
    if cmp.extras.len() > MAX_EXTRAS.max(cmp.total_files as usize) {
        return Err(Error::invalid(format!(
            "That folder has {} files that aren't part of {}. Ferric removes those when it takes a game over, so pick the game's own folder.",
            cmp.extras.len(),
            game.display_title()
        )));
    }

    let windows = compat::needs_compat(&version.platform);
    let prefix = windows
        .then(|| {
            prefix
                .map(PathBuf::from)
                .or_else(|| preview::enclosing_prefix(&root))
        })
        .flatten()
        .filter(|p| p.join("drive_c").is_dir());
    let found = prefix
        .as_ref()
        .map(|p| savecopy::found(&game, &old_context(p, &root)))
        .unwrap_or_default();
    let _ = fs::create_dir_all(&settings.library_dir);
    let can_move = !root.starts_with(&settings.library_dir)
        && preview::same_filesystem(&root, &settings.library_dir);

    Ok(Preview {
        root: root.display().to_string(),
        version_id: version.id.clone(),
        version_name: version.name.clone(),
        platform: version.platform.clone(),
        matched_files: cmp.matched_files,
        total_files: cmp.total_files,
        matched_bytes: cmp.matched_bytes,
        total_bytes: cmp.total_bytes,
        fetch_bytes: cmp.fetch_bytes,
        extra_count: cmp.extras.len() as u64,
        extra_sample: cmp.extras.iter().take(8).cloned().collect(),
        prefix: prefix.map(|p| p.display().to_string()),
        saves: found
            .into_iter()
            .map(|(_, p)| p.display().to_string())
            .collect(),
        can_move,
        library_dir: settings.library_dir.display().to_string(),
    })
}

#[tauri::command]
pub async fn import_start(
    app: AppHandle,
    state: St<'_>,
    game_id: String,
    request: StartRequest,
) -> Result<Started> {
    let game = load_game(&state, &game_id).await?;
    let target = game
        .versions
        .iter()
        .find(|v| v.id == request.version_id && library::is_runnable(&v.platform))
        .cloned()
        .ok_or_else(|| {
            Error::invalid("That version isn't available any more. Check the folder again.")
        })?;
    let root = PathBuf::from(&request.root);
    if !root.is_dir() {
        return Err(Error::invalid("That folder doesn't exist any more."));
    }
    Guard::new(&state, &game_id).check(&root)?;

    let settings = state.settings();
    let install_dir = if request.move_into_library {
        fs::create_dir_all(&settings.library_dir)?;
        if !preview::same_filesystem(&root, &settings.library_dir) {
            return Err(Error::invalid(
                "The game is on a different drive than Ferric's library, so it can't be moved instantly. Import it where it is instead.",
            ));
        }
        // Pick a free folder name the same way installs do, then rename into it.
        let dest = installs::allocate_install_dir(&settings.library_dir, &game)?;
        fs::remove_file(dest.join(installs::MARKER))?;
        fs::remove_dir(&dest)?;
        fs::rename(&root, &dest)?;
        dest
    } else {
        root.clone()
    };

    let windows = compat::needs_compat(&target.platform);
    let record = InstallRecord {
        game: game.clone(),
        install_dir: install_dir.clone(),
        version: None,
        // Files from elsewhere: nothing may launch until they're verified.
        pending: Some(Pending {
            target: target.clone(),
            kind: downloads::Kind::Verify,
            from: None,
        }),
        pinned: false,
        needs_setup: false,
        compat_tool: None,
        prefix_dir: windows.then(|| compat::default_prefix(&state.paths.data, &game)),
    };
    state.installs.lock().put(record.clone())?;
    installs::write_marker(&install_dir, &game_id)?;

    let mut copied = savecopy::Copied::default();
    if let (true, Some(prefix)) = (windows, request.prefix.as_deref().map(PathBuf::from)) {
        if prefix.join("drive_c").is_dir() {
            let from = old_context(&prefix, &install_dir);
            let to = commands::save_context(&state, &game, Some(&record));
            let g = game.clone();
            copied = tokio::task::spawn_blocking(move || savecopy::copy(&g, &from, &to)).await??;
        }
    }

    let beta = settings.beta;
    let pin = library::current_version(&game.versions, &target.platform, beta)
        .is_none_or(|c| c.id != target.id);
    state.downloads.enqueue(downloads::Request {
        game,
        target,
        verify: true,
        pin,
        auto: false,
    })?;
    let _ = app.emit("library:changed", ());
    Ok(Started {
        install_dir: install_dir.display().to_string(),
        saves: copied,
    })
}

async fn load_game(state: &AppState, game_id: &str) -> Result<Game> {
    if state.installs.lock().get(game_id).is_some() {
        return Err(Error::invalid(
            "This game is already installed in Ferric. Uninstall it first to import another copy.",
        ));
    }
    if state.downloads.state_of(game_id).is_some() {
        return Err(Error::invalid(
            "This game is downloading. Cancel that first.",
        ));
    }
    commands::fetch_game(state, game_id)
        .await
        .map_err(|e| commands::unauthorized_guard(state, e))
}

/// How saves resolve in the old prefix. The game folder variable points at
/// the folder being imported.
fn old_context(prefix: &std::path::Path, install_dir: &std::path::Path) -> SaveContext {
    SaveContext {
        platform: "windows".into(),
        install_dir: Some(install_dir.to_path_buf()),
        env: SaveEnv::Wine {
            prefix: prefix.to_path_buf(),
            user: savecopy::prefix_user(prefix),
        },
    }
}

/// Folders a takeover must stay clear of.
struct Guard {
    game_id: String,
    protected: Vec<PathBuf>,
    owned: Vec<PathBuf>,
}

impl Guard {
    fn new(state: &AppState, game_id: &str) -> Self {
        let settings = state.settings();
        Self {
            game_id: game_id.to_string(),
            protected: vec![
                settings.library_dir.clone(),
                state.paths.data.clone(),
                state.paths.config.clone(),
                state.paths.cache.clone(),
            ],
            owned: state
                .installs
                .lock()
                .all()
                .filter(|r| r.game.id != game_id)
                .map(|r| r.install_dir.clone())
                .collect(),
        }
    }

    fn check(&self, root: &std::path::Path) -> Result<()> {
        preview::check_root(root, &self.game_id, &self.protected, &self.owned)
    }
}
