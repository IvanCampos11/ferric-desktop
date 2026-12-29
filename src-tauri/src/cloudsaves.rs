//! Cloud saves (client API §6): backs up a player's save files to the server
//! and keeps them in sync between devices.
//!
//! Each snapshot is a zip in the layout every client shares:
//!
//! ```text
//! ferric-save.json
//! locations/<index>/<files under save location <index>>
//! ```
//!
//! `<index>` is the position in the game's `save_locations` for the build's
//! platform. A location with wildcards stores its files relative to the folder
//! before the first wildcard part; a plain folder stores everything under it.
//! The manifest also names each location's template, and a restore matches
//! locations by template first, so a server list that was reordered or grew
//! since the snapshot was made still puts every file in the right place.
//!
//! Per game we remember the snapshot this device last uploaded or restored
//! (`synced_id`), a fingerprint of the local files at that moment and where
//! the save folders were. Before a launch we compare both sides with the
//! server and upload, restore, or ask the player (`decide`); after the game
//! exits we upload if the files changed. Every decision is logged with its
//! reason, the snapshot ids, fingerprints, file counts and folders, so a log
//! file explains what happened.
//!
//! Volatile files in save folders (logs, crash dumps, engine analytics) are
//! left out of snapshots and fingerprints: they change on every launch and
//! would make a device that only started the game look like it has new saves.
//!
//! Restores are staged: every file is written next to its target first, and
//! only when all are written are they moved in. A crash midway leaves a mark
//! (`restoring`) that makes the next launch finish the restore instead of
//! uploading half-restored files. Local saves are backed up before anything
//! replaces them (see `backups`).

mod archive;
mod backups;
mod chunked;
mod decide;
mod exit;
mod files;
mod launch;
mod manual;
mod places;
mod staging;
mod transfer;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use chrono::{DateTime, SecondsFormat, Utc};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    api::{ApiClient, Game, SaveSnapshot},
    error::{Error, Result},
    fsutil, paths,
    saves::{self, SaveContext},
    state::AppState,
};

pub use backups::LocalBackup;
pub use decide::Keep;
use decide::{After, Ask, Baseline, Before, Cloud, GameSync, Local, FINGERPRINT_VERSION};
pub use exit::{after_exit, upload_pending};
pub use launch::before_launch;
pub use manual::{
    backups_folder, list_backups, resolve, restore_backup, restore_snapshot, status, Status,
};
use {archive::*, files::*, places::*, staging::*, transfer::*};

const MANIFEST: &str = "ferric-save.json";
/// Refuses to unpack more than this, whatever the zip claims (zip bombs).
const MAX_UNPACKED: u64 = 4 << 30;
/// Suffix of files staged by a restore.
const TMP_SUFFIX: &str = ".ferric-tmp";
/// Play time without any change to the save files after which the game page
/// warns that the saves may live somewhere Ferric doesn't look.
const STALE_PLAY_SECS: u64 = 2 * 60 * 60;

/// Sync state for all games, plus one lock so only one sync runs at a time
/// (a launch waits for the previous session's upload to finish).
#[derive(Default)]
pub struct CloudSaves {
    lock: tokio::sync::Mutex<()>,
    enabled: AtomicBool,
    /// The flag came from the server at least once. A fresh install doesn't
    /// know yet, and must not take "off" for an answer.
    known: AtomicBool,
    /// `server.max_save_snapshot_bytes` from `/me` (0 = unknown).
    max_bytes: AtomicU64,
    /// The server takes snapshots in pieces (`save_chunks`).
    pieces: AtomicBool,
}

/// `<data>/cloud_saves.json`
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SyncDb {
    /// `server.cloud_saves` from the last `/me`, so it's known offline too.
    enabled: bool,
    /// `enabled` came from the server.
    known: bool,
    games: HashMap<String, GameSync>,
}

impl CloudSaves {
    /// Restores the last known `server.cloud_saves` flag.
    pub fn load(path: &Path) -> Self {
        let db: SyncDb = fsutil::read_json_or_default(path);
        // Files from older versions have no `known`: having synced counts.
        let known = db.known || db.enabled || !db.games.is_empty();
        Self {
            lock: Default::default(),
            enabled: AtomicBool::new(db.enabled),
            known: AtomicBool::new(known),
            max_bytes: Default::default(),
            pieces: Default::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Whether the server takes snapshots in pieces, as far as known.
    pub fn pieces(&self) -> bool {
        self.pieces.load(Ordering::Relaxed)
    }

    /// Records `server.cloud_saves`, `max_save_snapshot_bytes` and whether
    /// snapshots can go in pieces, from `/me` and `/info`.
    pub fn set_server(&self, state: &AppState, enabled: bool, max_bytes: u64, pieces: bool) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self.pieces.store(pieces, Ordering::Relaxed);
        let was_known = self.known.swap(true, Ordering::Relaxed);
        if self.enabled.swap(enabled, Ordering::Relaxed) != enabled || !was_known {
            log::info!(
                "cloud saves are {} on this server",
                if enabled { "on" } else { "off" }
            );
            let path = state.paths.cloud_saves();
            let mut db: SyncDb = fsutil::read_json_or_default(&path);
            db.enabled = enabled;
            db.known = true;
            if let Err(e) = fsutil::write_json_atomic(&path, &db) {
                log::error!("could not save cloud save state: {e}");
            }
        }
    }
}

enum Enabled {
    Yes,
    No,
    SignedOut,
    /// Never heard from the server and can't reach it now.
    Unknown(Error),
}

/// Whether to sync. When the flag says no, asks the server again first: a
/// fresh install only learns it from `/me`, and a launch must not skip the
/// restore because the app hadn't asked yet.
async fn ensure_enabled(state: &AppState) -> Enabled {
    // The player turned cloud saves off on this PC (setup or Settings).
    if !state.settings().cloud_saves {
        return Enabled::No;
    }
    if state.cloud.enabled() {
        return Enabled::Yes;
    }
    let Ok(api) = state.api() else {
        return Enabled::SignedOut;
    };
    match refresh_server(state, &api).await {
        Ok(()) if state.cloud.enabled() => Enabled::Yes,
        Ok(()) => Enabled::No,
        Err(e) if state.cloud.known.load(Ordering::Relaxed) => {
            log::info!("could not recheck whether cloud saves are on: {e}");
            Enabled::No
        }
        Err(e) => Enabled::Unknown(e),
    }
}

async fn refresh_server(state: &AppState, api: &ApiClient) -> Result<()> {
    let me = api.me().await?;
    let server = me.server.clone().unwrap_or_default();
    let compat = api.compat(Some(&server)).await;
    state.cloud.set_server(
        state,
        compat.has(crate::api::cap::CLOUD_SAVES),
        server.max_save_snapshot_bytes,
        compat.has(crate::api::cap::SAVE_CHUNKS),
    );
    Ok(())
}

fn load_sync(state: &AppState, game_id: &str) -> GameSync {
    let db: SyncDb = fsutil::read_json_or_default(&state.paths.cloud_saves());
    db.games.get(game_id).cloned().unwrap_or_default()
}

/// Saves that still need a choice, a finished restore or an upload.
pub fn unsettled(state: &AppState, game_id: &str) -> bool {
    let sync = load_sync(state, game_id);
    sync.conflict || sync.restoring.is_some() || sync.pending_upload
}

fn store_sync(state: &AppState, game_id: &str, f: impl FnOnce(&mut GameSync)) {
    store_sync_at(&state.paths.cloud_saves(), game_id, f)
}

fn store_sync_at(path: &Path, game_id: &str, f: impl FnOnce(&mut GameSync)) {
    let mut db: SyncDb = fsutil::read_json_or_default(path);
    f(db.games.entry(game_id.to_string()).or_default());
    if let Err(e) = fsutil::write_json_atomic(path, &db) {
        log::error!("could not save cloud save state: {e}");
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn short(s: &str) -> &str {
    s.get(..12).unwrap_or(s)
}

/// The zip of an upload in pieces that isn't finished, kept so it can
/// resume with exactly the same bytes.
fn pending_zip_path(state: &AppState, game_id: &str) -> PathBuf {
    state.paths.data.join("save-uploads").join(format!(
        "{}.zip",
        &fsutil::sha256_hex(game_id.as_bytes())[..32]
    ))
}

/// Deletes the kept zip once the record no longer needs it.
fn tidy_pending_zip(state: &AppState, game_id: &str) {
    if load_sync(state, game_id).pieces.is_none() {
        let _ = fsutil::remove_file_if_exists(&pending_zip_path(state, game_id));
    }
}

fn backups_dir(state: &AppState, game_id: &str) -> PathBuf {
    state
        .paths
        .data
        .join("save-backups")
        .join(&fsutil::sha256_hex(game_id.as_bytes())[..32])
}

// ---- Sync ----

/// The game, its save context and locations, from the caches.
fn context(state: &AppState, game_id: &str) -> Result<(Game, SaveContext, Vec<Location>)> {
    let mut record = state.installs.lock().get(game_id).cloned();
    // A Windows build's prefix is fixed on first use. Pin it now, so saves
    // restored before the first launch land in the prefix the game will use.
    if let Some(r) = record.as_mut() {
        let compat =
            crate::library::installed_platform(Some(&*r)).is_some_and(crate::compat::needs_compat);
        if compat && r.prefix_dir.is_none() {
            let p = crate::compat::default_prefix(&state.paths.data, &r.game);
            log::info!("using prefix {} for {game_id}", p.display());
            let p2 = p.clone();
            if let Err(e) = state
                .installs
                .lock()
                .update(game_id, |x| x.prefix_dir = Some(p2))
            {
                log::warn!("could not record the prefix for {game_id}: {e}");
            }
            r.prefix_dir = Some(p);
        }
    }
    let game = state
        .library
        .lock()
        .games
        .iter()
        .find(|g| g.id == game_id)
        .cloned()
        .or_else(|| record.as_ref().map(|r| r.game.clone()))
        .ok_or_else(|| Error::invalid("Unknown game."))?;
    let ctx = crate::commands::save_context(state, &game, record.as_ref());
    let locs = locations(&game, &ctx);
    Ok((game, ctx, locs))
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::Internal(e.to_string()))?
}

/// Both sides of a conflict, for the player to choose from.
#[derive(Debug, Clone, Serialize)]
pub struct Conflict {
    pub kind: Ask,
    /// Newest modification time of the local save files.
    pub local_modified_at: Option<String>,
    pub local_device: String,
    pub local_files: usize,
    pub local_bytes: u64,
    pub cloud: SaveSnapshot,
    /// From the cloud version's contents, when it could be read.
    pub cloud_files: Option<usize>,
    pub cloud_bytes: Option<u64>,
    pub cloud_modified_at: Option<String>,
    /// The cloud version is from another platform's build and can't be restored.
    pub platform_mismatch: bool,
    /// Every local save file is gone (deleted, or the game wiped them).
    pub local_missing: bool,
    /// The cloud version holds no save files (deleted on another device).
    pub cloud_empty: bool,
    /// The side to suggest (`cloud` keeps both: this device's files are
    /// backed up first).
    pub suggested: Option<Keep>,
}

pub enum Prepared {
    /// Go ahead and launch; `notice` says what happened, if worth telling.
    Ready {
        notice: Option<String>,
    },
    Conflict(Box<Conflict>),
    /// Syncing failed in a way that makes launching risky (the cloud may
    /// hold saves this device doesn't have): ask before playing.
    Failed {
        message: String,
    },
}

#[cfg(test)]
mod tests;
