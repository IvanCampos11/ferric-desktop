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
//!
//! Per game we remember the snapshot this device last uploaded or restored
//! (`synced_id`) and a fingerprint of the local files at that moment. Before a
//! launch we compare both sides with the server (upload, restore, or ask the
//! player); after the game exits we upload if the files changed.

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{Cursor, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use chrono::{DateTime, SecondsFormat, Utc};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    api::{ApiClient, Game, SaveSnapshot, SavesInfo},
    error::{Error, Result},
    fsutil, paths,
    saves::{self, SaveContext},
    state::AppState,
};

const MANIFEST: &str = "ferric-save.json";
/// Local backups kept before a cloud version overwrites local saves.
const KEEP_BACKUPS: usize = 3;
/// Refuses to unpack more than this, whatever the zip claims (zip bombs).
const MAX_UNPACKED: u64 = 4 << 30;

/// Sync state for all games, plus one lock so only one sync runs at a time
/// (a launch waits for the previous session's upload to finish).
#[derive(Default)]
pub struct CloudSaves {
    lock: tokio::sync::Mutex<()>,
    enabled: AtomicBool,
    /// `server.max_save_snapshot_bytes` from `/me` (0 = unknown).
    max_bytes: std::sync::atomic::AtomicU64,
}

/// `<data>/cloud_saves.json`
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct SyncDb {
    /// `server.cloud_saves` from the last `/me`, so it's known offline too.
    enabled: bool,
    games: HashMap<String, GameSync>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct GameSync {
    /// The snapshot this device last uploaded or restored.
    synced_id: Option<String>,
    /// Fingerprint of the local save files at that moment.
    synced_fingerprint: Option<String>,
    synced_at: Option<String>,
    /// Another device uploaded since `synced_id` and this one has changes too.
    conflict: bool,
}

impl CloudSaves {
    /// Restores the last known `server.cloud_saves` flag.
    pub fn load(path: &Path) -> Self {
        let db: SyncDb = fsutil::read_json_or_default(path);
        Self {
            lock: Default::default(),
            enabled: AtomicBool::new(db.enabled),
            max_bytes: Default::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Records `server.cloud_saves` and `max_save_snapshot_bytes` from `/me`.
    pub fn set_server(&self, state: &AppState, enabled: bool, max_bytes: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
        self.set_enabled(state, enabled);
    }

    fn set_enabled(&self, state: &AppState, enabled: bool) {
        if self.enabled.swap(enabled, Ordering::Relaxed) != enabled {
            let path = state.paths.cloud_saves();
            let mut db: SyncDb = fsutil::read_json_or_default(&path);
            db.enabled = enabled;
            if let Err(e) = fsutil::write_json_atomic(&path, &db) {
                log::error!("could not save cloud save state: {e}");
            }
        }
    }
}

fn load_sync(state: &AppState, game_id: &str) -> GameSync {
    let db: SyncDb = fsutil::read_json_or_default(&state.paths.cloud_saves());
    db.games.get(game_id).cloned().unwrap_or_default()
}

fn store_sync(state: &AppState, game_id: &str, f: impl FnOnce(&mut GameSync)) {
    let path = state.paths.cloud_saves();
    let mut db: SyncDb = fsutil::read_json_or_default(&path);
    f(db.games.entry(game_id.to_string()).or_default());
    if let Err(e) = fsutil::write_json_atomic(&path, &db) {
        log::error!("could not save cloud save state: {e}");
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

// ---- Save locations on disk ----

/// One save location of the build's platform, resolved on this machine.
#[derive(Debug, Clone)]
struct Location {
    /// Position among the game's save locations for this platform.
    index: usize,
    template: String,
    /// The folder files are stored relative to.
    base: PathBuf,
    rule: Rule,
}

#[derive(Debug, Clone)]
enum Rule {
    /// Everything under `base`. A missing `base` may also turn out to be a
    /// single file when restoring (see `restore`).
    All { name: String },
    /// Paths (relative to `base`) matching a wildcard pattern, and everything
    /// inside matching folders.
    Glob(GlobMatcher),
    /// `base/<name>`: the template names one file.
    File(String),
}

fn has_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// The game's save locations for `ctx.platform`. Unresolvable ones keep their
/// index but are skipped, as are ones too broad to sync safely (a whole home
/// folder or install folder).
fn locations(game: &Game, ctx: &SaveContext) -> Vec<Location> {
    let windows = ctx.platform == "windows";
    saves::templates(game, &ctx.platform)
        .into_iter()
        .enumerate()
        .filter_map(|(index, path)| {
            let resolved = saves::resolve(&path, ctx)?;
            let parts: Vec<Component> = resolved.components().collect();
            let wild = parts
                .iter()
                .position(|c| has_wildcard(&c.as_os_str().to_string_lossy()));
            let (base, rule) = match wild {
                Some(k) => {
                    let base: PathBuf = parts[..k].iter().collect();
                    let pattern = parts[k..]
                        .iter()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    let glob = GlobBuilder::new(&pattern)
                        .literal_separator(true)
                        .case_insensitive(windows)
                        .build();
                    match glob {
                        Ok(g) => (base, Rule::Glob(g.compile_matcher())),
                        Err(e) => {
                            log::warn!("skipping save location {path:?}: {e}");
                            return None;
                        }
                    }
                }
                None => {
                    let name = resolved.file_name()?.to_string_lossy().into_owned();
                    if resolved.is_file() {
                        (resolved.parent()?.to_path_buf(), Rule::File(name))
                    } else {
                        (resolved.clone(), Rule::All { name })
                    }
                }
            };
            if too_broad(&path, &base, &rule, ctx) {
                log::warn!("not syncing save location {path:?}: too broad");
                return None;
            }
            Some(Location {
                index,
                template: path.clone(),
                base,
                rule,
            })
        })
        .collect()
}

/// True when the location would take a whole folder like `{userprofile}`,
/// `{game}` or `/home`: syncing it would sweep up far more than saves, and a
/// restore would delete what isn't in the snapshot. A single file, or a
/// pattern with a literal part (`*.sav`), is fine anywhere.
fn too_broad(template: &str, base: &Path, rule: &Rule, ctx: &SaveContext) -> bool {
    match rule {
        Rule::File(_) => return false,
        Rule::Glob(g) if g.glob().glob().contains(|c: char| !"*?/".contains(c)) => return false,
        _ => {}
    }
    if base.components().count() < 3 {
        return true;
    }
    let Some(end) = template.find('}').filter(|_| template.starts_with('{')) else {
        return false;
    };
    saves::resolve(&template[..=end], ctx).is_some_and(|root| base == root)
}

impl Location {
    /// Whether `rel` (relative to `base`, `/`-separated) belongs to this location.
    fn includes(&self, rel: &str) -> bool {
        match &self.rule {
            Rule::All { .. } => true,
            Rule::File(name) => rel == name,
            // A matching folder includes everything in it.
            Rule::Glob(g) => {
                let mut prefix = String::new();
                rel.split('/').any(|part| {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    g.is_match(&prefix)
                })
            }
        }
    }
}

struct LocalFile {
    /// `locations/<index>/<rel>`
    zip_path: String,
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

/// The save files on disk, sorted by zip path. Symlinks are never followed.
fn local_files(locs: &[Location]) -> Result<Vec<LocalFile>> {
    let mut out = Vec::new();
    for loc in locs {
        let mut stack = vec![(loc.base.clone(), String::new())];
        while let Some((dir, rel_dir)) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                let meta = entry.metadata()?;
                if meta.is_dir() {
                    stack.push((entry.path(), rel));
                } else if meta.is_file() && loc.includes(&rel) {
                    out.push(LocalFile {
                        zip_path: format!("locations/{}/{rel}", loc.index),
                        path: entry.path(),
                        size: meta.len(),
                        modified: meta.modified().ok(),
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    Ok(out)
}

/// What's on disk right now.
struct Scan {
    files: Vec<LocalFile>,
    /// Hash over the sorted (path, size, content hash) list.
    fingerprint: String,
}

fn scan(locs: &[Location]) -> Result<Scan> {
    let files = local_files(locs)?;
    let mut list = Sha256::new();
    for f in &files {
        let hash = fsutil::sha256_hex(&fs::read(&f.path)?);
        list.update(format!("{}\0{}\0{hash}\n", f.zip_path, f.size));
    }
    Ok(Scan {
        files,
        fingerprint: hex::encode(list.finalize()),
    })
}

impl Scan {
    fn newest(&self) -> Option<String> {
        self.files
            .iter()
            .filter_map(|f| f.modified)
            .max()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Secs, true))
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    game_id: String,
    platform: String,
    locations: Vec<ManifestLocation>,
    created_at: String,
}

#[derive(Serialize, Deserialize)]
struct ManifestLocation {
    index: usize,
    path: String,
}

fn zip_error(e: zip::result::ZipError) -> Error {
    Error::Internal(format!("save archive: {e}"))
}

/// Zips the scanned files with the shared manifest.
fn build_zip(game_id: &str, platform: &str, locs: &[Location], scan: &Scan) -> Result<Vec<u8>> {
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    let manifest = Manifest {
        format: 1,
        game_id: game_id.to_string(),
        platform: platform.to_string(),
        locations: locs
            .iter()
            .map(|l| ManifestLocation {
                index: l.index,
                path: l.template.clone(),
            })
            .collect(),
        created_at: now(),
    };
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(MANIFEST, opts).map_err(zip_error)?;
    zip.write_all(
        &serde_json::to_vec_pretty(&manifest).map_err(|e| Error::Internal(e.to_string()))?,
    )?;
    for f in &scan.files {
        zip.start_file(f.zip_path.as_str(), opts)
            .map_err(zip_error)?;
        zip.write_all(&fs::read(&f.path)?)?;
    }
    Ok(zip.finish().map_err(zip_error)?.into_inner())
}

/// Replaces the local saves with a snapshot's. Files that aren't in the
/// snapshot are removed (the caller backs them up first).
fn restore(zip_bytes: &[u8], platform: &str, locs: &[Location]) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(zip_error)?;
    let manifest: Manifest = {
        let mut f = zip
            .by_name(MANIFEST)
            .map_err(|_| Error::invalid("The cloud save isn't a Ferric save archive."))?;
        let mut buf = Vec::new();
        f.by_ref().take(1 << 20).read_to_end(&mut buf)?;
        serde_json::from_slice(&buf)
            .map_err(|_| Error::invalid("The cloud save's description is unreadable."))?
    };
    if manifest.format != 1 {
        return Err(Error::invalid(
            "The cloud save was made by a newer client. Update Ferric to restore it.",
        ));
    }
    if manifest.platform != platform {
        return Err(Error::invalid(format!(
            "The cloud save is from the {} version of the game, so it can't be restored here.",
            manifest.platform
        )));
    }

    // Read everything first so a bad archive changes nothing on disk.
    let mut by_location: BTreeMap<usize, Vec<(PathBuf, Vec<u8>)>> = BTreeMap::new();
    let mut unpacked = 0u64;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(zip_error)?;
        let name = f.name().map_err(zip_error)?.into_owned();
        if f.is_dir() || name == MANIFEST {
            continue;
        }
        // Saves are plain files. Links, encrypted entries or anything else
        // could only come from a tampered archive, so refuse the whole thing.
        if f.is_symlink() || f.encrypted() || !f.is_file() {
            return Err(Error::invalid(
                "The cloud save holds links or other entries that aren't plain files.",
            ));
        }
        let Some((index, rel)) = name
            .strip_prefix("locations/")
            .and_then(|r| r.split_once('/'))
            .and_then(|(i, rel)| Some((i.parse::<usize>().ok()?, rel)))
        else {
            log::warn!("ignoring unexpected entry {name:?} in cloud save");
            continue;
        };
        let rel = paths::safe_relative(rel)?;
        unpacked = unpacked.saturating_add(f.size());
        if unpacked > MAX_UNPACKED {
            return Err(Error::invalid("The cloud save is too large to unpack."));
        }
        let size = f.size();
        let mut data = Vec::with_capacity(size as usize);
        f.by_ref().take(size + 1).read_to_end(&mut data)?;
        if data.len() as u64 != size {
            return Err(Error::invalid("The cloud save archive is damaged."));
        }
        by_location.entry(index).or_default().push((rel, data));
    }

    for index in by_location.keys() {
        if !locs.iter().any(|l| l.index == *index) {
            log::warn!("cloud save location {index} can't be resolved here; skipping it");
        }
    }

    // Only locations the other device could resolve are in the snapshot;
    // leave the rest alone rather than emptying them.
    let listed = |i: usize| manifest.locations.iter().any(|l| l.index == i);
    for loc in locs.iter().filter(|l| listed(l.index)) {
        let files = by_location.remove(&loc.index).unwrap_or_default();
        // A plain path that doesn't exist here may be a single file, which the
        // snapshot shows by holding just that name.
        let base = match &loc.rule {
            Rule::All { name }
                if !loc.base.is_dir() && files.len() == 1 && files[0].0 == Path::new(name) =>
            {
                loc.base.parent().map(Path::to_path_buf).unwrap_or_default()
            }
            _ => loc.base.clone(),
        };
        for old in local_files(std::slice::from_ref(loc))? {
            fsutil::remove_file_if_exists(&old.path)?;
        }
        for (rel, data) in files {
            let target = base.join(rel);
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&target, data)?;
        }
    }
    Ok(())
}

/// Zips the current local saves into `<data>/save-backups/<game>/`, keeping
/// the newest few.
fn backup_local(dir: &Path, zip: Vec<u8>) -> Result<()> {
    fs::create_dir_all(dir)?;
    let name = format!("{}.zip", Utc::now().format("%Y%m%dT%H%M%SZ"));
    fs::write(dir.join(name), zip)?;
    let mut old: Vec<PathBuf> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "zip"))
        .collect();
    old.sort();
    let excess = old.len().saturating_sub(KEEP_BACKUPS);
    for p in &old[..excess] {
        let _ = fs::remove_file(p);
    }
    Ok(())
}

// ---- Sync ----

/// The game, its save context and locations, from the caches.
fn context(state: &AppState, game_id: &str) -> Result<(Game, SaveContext, Vec<Location>)> {
    let record = state.installs.lock().get(game_id).cloned();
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
    /// Newest modification time of the local save files.
    pub local_modified_at: Option<String>,
    pub local_device: String,
    pub cloud: SaveSnapshot,
    /// The cloud version is from another platform's build and can't be restored.
    pub platform_mismatch: bool,
    /// Every local save file is gone (deleted, or the game wiped them).
    pub local_missing: bool,
    /// The cloud version holds no save files (deleted on another device).
    pub cloud_empty: bool,
}

pub enum Prepared {
    /// Go ahead and launch; `notice` says what happened, if worth telling.
    Ready {
        notice: Option<String>,
    },
    Conflict(Box<Conflict>),
}

enum Upload {
    Done,
    Conflict,
}

/// Uploads the local saves; on success they become the synced state.
async fn upload(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    force: bool,
) -> Result<Upload> {
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let (scan, zip) = blocking(move || {
        let scan = scan(&locs)?;
        let zip = build_zip(&id, &plat, &locs, &scan)?;
        Ok((scan, zip))
    })
    .await?;
    let max = state.cloud.max_bytes.load(Ordering::Relaxed);
    if max > 0 && zip.len() as u64 > max {
        return Err(Error::invalid(format!(
            "The saves are {} MB, more than the server's limit of {} MB, so they weren't uploaded.",
            zip.len() >> 20,
            max >> 20
        )));
    }
    let mut attempt = 0;
    let snapshot = loop {
        attempt += 1;
        match api
            .upload_save(game_id, platform, parent.as_deref(), force, zip.clone())
            .await
        {
            Ok(s) => break s,
            Err(e) if e.is_api("conflict") => return Ok(Upload::Conflict),
            // A 400 can be a corrupted upload (hash mismatch): try once more.
            Err(Error::Api { status: 400, .. }) if attempt < 2 => continue,
            Err(e) => return Err(e),
        }
    };
    store_sync(state, game_id, |s| {
        s.synced_id = Some(snapshot.id);
        s.synced_fingerprint = Some(scan.fingerprint);
        s.synced_at = Some(now());
        s.conflict = false;
    });
    Ok(Upload::Done)
}

/// Downloads a cloud version and restores it over the local saves, after
/// backing those up.
#[allow(clippy::too_many_arguments)]
async fn restore_cloud(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    cloud: &SaveSnapshot,
    max_bytes: u64,
    allow_empty: bool,
) -> Result<Restored> {
    let max = if max_bytes == 0 {
        MAX_UNPACKED
    } else {
        max_bytes
    };
    let zip = api.download_save(&cloud.id, max).await?;
    if !allow_empty && zip_is_empty(&zip)? {
        let l = locs.clone();
        if !blocking(move || scan(&l)).await?.files.is_empty() {
            return Ok(Restored::WouldEmpty);
        }
    }
    let backups = state
        .paths
        .data
        .join("save-backups")
        .join(&fsutil::sha256_hex(game_id.as_bytes())[..32]);
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let fingerprint = blocking(move || {
        let before = scan(&locs)?;
        if !before.files.is_empty() {
            backup_local(&backups, build_zip(&id, &plat, &locs, &before)?)?;
        }
        restore(&zip, &plat, &locs)?;
        Ok(scan(&locs)?.fingerprint)
    })
    .await?;
    store_sync(state, game_id, |s| {
        s.synced_id = Some(cloud.id.clone());
        s.synced_fingerprint = Some(fingerprint);
        s.synced_at = Some(now());
        s.conflict = false;
    });
    Ok(Restored::Done)
}

enum Restored {
    Done,
    /// The snapshot is empty and would wipe the local saves; not restored.
    WouldEmpty,
}

/// Brings local saves and the cloud version in line before a launch.
pub async fn before_launch(state: &AppState, game_id: &str) -> Result<Prepared> {
    let ready = |notice: Option<String>| Ok(Prepared::Ready { notice });
    if !state.cloud.enabled() {
        return ready(None);
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    if locs.is_empty() {
        return ready(None);
    }
    let api = state.api()?;
    let info = match api.saves(game_id).await {
        Ok(i) => i,
        Err(Error::Unauthorized) => return Err(Error::Unauthorized),
        Err(e) if e.is_storage_unavailable() => {
            return ready(Some(
                "The server's storage is unavailable right now, so saves weren't synced. They'll upload after you play once it's back.".into(),
            ))
        }
        Err(e) if e.is_offline() => {
            return ready(Some(
                "Couldn't reach the server, so saves weren't synced. They'll upload after you play once it's back.".into(),
            ))
        }
        Err(e) => return ready(Some(format!("Saves weren't synced: {e}"))),
    };
    let sync = load_sync(state, game_id);
    let l = locs.clone();
    let local = blocking(move || scan(&l)).await?;
    let (local_changed, cloud_changed) = changes(&sync, &local, &info);
    let platform = ctx.platform.as_str();

    // Deleted saves are never synced without asking.
    if saves_gone(&sync, &local) {
        return match info.cloud {
            Some(cloud) => Ok(Prepared::Conflict(Box::new(conflict_view(
                state, &local, cloud, platform,
            )))),
            None => ready(None),
        };
    }

    match (local_changed, cloud_changed) {
        (false, false) => ready(None),
        (true, false) => {
            let parent = info.cloud.as_ref().and(sync.synced_id);
            match upload(state, &api, game_id, platform, locs, parent, false).await {
                Ok(Upload::Done) => ready(None),
                Ok(Upload::Conflict) => conflict(state, &api, game_id, platform, &local).await,
                Err(e) => ready(Some(format!(
                    "Couldn't upload your saves ({e}). Ferric will try again after you play."
                ))),
            }
        }
        (false, true) => {
            let cloud = info.cloud.expect("cloud changed means there is one");
            if cloud.platform != platform {
                return ready(Some(format!(
                    "The cloud save is from the {} version of the game, so it wasn't restored.",
                    cloud.platform
                )));
            }
            match restore_cloud(
                state,
                &api,
                game_id,
                platform,
                locs,
                &cloud,
                info.max_snapshot_bytes,
                false,
            )
            .await
            {
                // Another device's saves were all deleted: ask before
                // wiping this one's.
                Ok(Restored::WouldEmpty) => Ok(Prepared::Conflict(Box::new(Conflict {
                    cloud_empty: true,
                    ..conflict_view(state, &local, cloud, platform)
                }))),
                Ok(Restored::Done) => ready(Some(format!(
                    "Restored your saves from {}.",
                    cloud.device_name.as_deref().unwrap_or("the cloud")
                ))),
                Err(e) => ready(Some(format!("Couldn't restore the cloud save: {e}"))),
            }
        }
        (true, true) => Ok(Prepared::Conflict(Box::new(conflict_view(
            state,
            &local,
            info.cloud.expect("cloud changed means there is one"),
            platform,
        )))),
    }
}

/// "Local changed" and "cloud changed", as the API docs define them.
fn changes(sync: &GameSync, local: &Scan, info: &SavesInfo) -> (bool, bool) {
    let local_changed = match &sync.synced_id {
        None => !local.files.is_empty(),
        Some(_) => sync.synced_fingerprint.as_deref() != Some(local.fingerprint.as_str()),
    };
    let cloud_changed = info
        .cloud
        .as_ref()
        .is_some_and(|c| sync.synced_id.as_deref() != Some(c.id.as_str()));
    (local_changed, cloud_changed)
}

fn conflict_view(state: &AppState, local: &Scan, cloud: SaveSnapshot, platform: &str) -> Conflict {
    Conflict {
        local_modified_at: local.newest(),
        local_device: state.settings().device_name,
        platform_mismatch: cloud.platform != platform,
        local_missing: local.files.is_empty(),
        cloud_empty: false,
        cloud,
    }
}

/// The fingerprint of "no save files at all".
fn empty_fingerprint() -> String {
    hex::encode(Sha256::digest(b""))
}

/// Every save file this device last synced is gone. Never synced on its own:
/// uploading it would replace the cloud version with nothing.
fn saves_gone(sync: &GameSync, local: &Scan) -> bool {
    local.files.is_empty()
        && sync.synced_id.is_some()
        && sync
            .synced_fingerprint
            .as_ref()
            .is_some_and(|f| *f != empty_fingerprint())
}

/// True when a snapshot zip holds no save files (only the manifest).
fn zip_is_empty(zip_bytes: &[u8]) -> Result<bool> {
    let zip = zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(zip_error)?;
    for name in zip.file_names() {
        let name = name.map_err(zip_error)?;
        if name != MANIFEST && !name.ends_with('/') {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn conflict(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    local: &Scan,
) -> Result<Prepared> {
    match api.saves(game_id).await?.cloud {
        Some(cloud) => Ok(Prepared::Conflict(Box::new(conflict_view(
            state, local, cloud, platform,
        )))),
        None => Ok(Prepared::Ready { notice: None }),
    }
}

/// Uploads the saves after a play session, if they changed.
pub async fn after_exit(app: &AppHandle, game_id: &str) {
    let state = app.state::<AppState>();
    if !state.cloud.enabled() {
        return;
    }
    let mut conflict = false;
    let result: Result<Option<String>> = async {
        let _guard = state.cloud.lock.lock().await;
        let (_, ctx, locs) = context(&state, game_id)?;
        if locs.is_empty() {
            return Ok(None);
        }
        let sync = load_sync(&state, game_id);
        let l = locs.clone();
        let local = blocking(move || scan(&l)).await?;
        let unchanged = match &sync.synced_id {
            None => local.files.is_empty(),
            Some(_) => sync.synced_fingerprint.as_deref() == Some(local.fingerprint.as_str()),
        };
        if unchanged {
            return Ok(None);
        }
        if saves_gone(&sync, &local) {
            store_sync(&state, game_id, |s| s.conflict = true);
            conflict = true;
            return Ok(Some(
                "All the save files are gone, so they weren't synced. Next time you play, you can restore them from the cloud.".into(),
            ));
        }
        let api = state.api()?;
        match upload(&state, &api, game_id, &ctx.platform, locs, sync.synced_id, false).await? {
            Upload::Done => Ok(None),
            Upload::Conflict => {
                store_sync(&state, game_id, |s| s.conflict = true);
                conflict = true;
                Ok(Some(
                    "Your saves also changed on another device. You'll choose which to keep the next time you play.".into(),
                ))
            }
        }
    }
    .await;
    let message = match result {
        Ok(m) => m,
        Err(e) if e.is_offline() => {
            log::info!("save upload for {game_id} waits until the server is back: {e}");
            None
        }
        Err(e) => Some(format!("Couldn't upload your saves: {e}")),
    };
    if let Some(message) = message {
        if conflict {
            let title = context(&state, game_id)
                .map(|(game, _, _)| game.display_title().to_string())
                .unwrap_or_else(|_| "A game".into());
            crate::notify::send(app, &format!("{title}: cloud save conflict"), &message);
        }
        let _ = app.emit(
            "game:error",
            serde_json::json!({ "game_id": game_id, "message": message }),
        );
    }
    let _ = app.emit("library:changed", ());
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Keep {
    Cloud,
    Local,
}

/// Settles a conflict the way the player chose.
pub async fn resolve(state: &AppState, game_id: &str, keep: Keep) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let api = state.api()?;
    let sync = load_sync(state, game_id);
    match keep {
        Keep::Local => {
            // `force` replaces the cloud version; the old one stays as a backup.
            match upload(
                state,
                &api,
                game_id,
                &ctx.platform,
                locs,
                sync.synced_id,
                true,
            )
            .await?
            {
                Upload::Done => Ok(()),
                Upload::Conflict => {
                    Err(Error::invalid("The server refused the upload. Try again."))
                }
            }
        }
        Keep::Cloud => {
            let info = api.saves(game_id).await?;
            let cloud = info
                .cloud
                .ok_or_else(|| Error::invalid("There's no cloud save anymore."))?;
            restore_cloud(
                state,
                &api,
                game_id,
                &ctx.platform,
                locs,
                &cloud,
                info.max_snapshot_bytes,
                true,
            )
            .await?;
            Ok(())
        }
    }
}

/// Restores an older cloud backup and makes it the cloud version again. The
/// current local saves are backed up first.
pub async fn restore_snapshot(state: &AppState, game_id: &str, snapshot_id: &str) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let api = state.api()?;
    let info = api.saves(game_id).await?;
    let snapshot = info
        .snapshots
        .iter()
        .chain(&info.cloud)
        .find(|s| s.id == snapshot_id)
        .cloned()
        .ok_or_else(|| Error::invalid("That backup isn't on the server anymore."))?;
    if snapshot.platform != ctx.platform {
        return Err(Error::invalid(format!(
            "That backup is from the {} version of the game, so it can't be restored here.",
            snapshot.platform
        )));
    }
    restore_cloud(
        state,
        &api,
        game_id,
        &ctx.platform,
        locs.clone(),
        &snapshot,
        info.max_snapshot_bytes,
        true,
    )
    .await?;
    // An older backup becomes the cloud version again, so other devices get it.
    if info.cloud.as_ref().is_some_and(|c| c.id != snapshot.id) {
        let parent = info.cloud.map(|c| c.id);
        if let Upload::Conflict =
            upload(state, &api, game_id, &ctx.platform, locs, parent, false).await?
        {
            return Err(Error::invalid(
                "Restored here, but another device uploaded meanwhile. You'll choose which to keep when you play.",
            ));
        }
    }
    Ok(())
}

/// What the game page shows about cloud saves.
#[derive(Debug, Serialize)]
pub struct Status {
    /// `disabled`, `no_locations`, `offline`, `synced`, `local_changes`,
    /// `cloud_newer`, `conflict`, `missing`, `empty` or `error`.
    pub state: &'static str,
    pub cloud: Option<SaveSnapshot>,
    /// All snapshots on the server, newest first (older ones are backups).
    pub snapshots: Vec<SaveSnapshot>,
    pub synced_at: Option<String>,
    pub message: Option<String>,
}

pub async fn status(state: &AppState, game_id: &str) -> Status {
    let status = |s: &'static str| Status {
        state: s,
        cloud: None,
        snapshots: Vec::new(),
        synced_at: None,
        message: None,
    };
    if !state.cloud.enabled() {
        return status("disabled");
    }
    let Ok((_, ctx, locs)) = context(state, game_id) else {
        return status("no_locations");
    };
    if locs.is_empty() {
        return status("no_locations");
    }
    let sync = load_sync(state, game_id);
    let info = match state.api() {
        Ok(api) => api.saves(game_id).await,
        Err(e) => Err(e),
    };
    let info = match info {
        Ok(i) => i,
        Err(e) if e.is_offline() => {
            return Status {
                synced_at: sync.synced_at,
                ..status("offline")
            }
        }
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..status("error")
            }
        }
    };
    let local = match blocking(move || scan(&locs)).await {
        Ok(l) => l,
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..status("error")
            }
        }
    };
    let (local_changed, cloud_changed) = changes(&sync, &local, &info);
    let s = match (local_changed, cloud_changed) {
        _ if saves_gone(&sync, &local) => "missing",
        _ if sync.conflict => "conflict",
        (true, true) => "conflict",
        (true, false) => "local_changes",
        (false, true) => "cloud_newer",
        (false, false) if info.cloud.is_none() => "empty",
        (false, false) => "synced",
    };
    let message = info
        .cloud
        .as_ref()
        .filter(|c| s == "cloud_newer" && c.platform != ctx.platform)
        .map(|c| {
            format!(
                "The cloud save is from the {} version, so it won't be restored here.",
                c.platform
            )
        });
    Status {
        state: s,
        cloud: info.cloud,
        snapshots: info.snapshots,
        synced_at: sync.synced_at,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saves::SaveEnv;

    fn game(locations: serde_json::Value) -> Game {
        serde_json::from_value(serde_json::json!({ "id": "g", "save_locations": locations }))
            .unwrap()
    }

    fn ctx(install: &Path) -> SaveContext {
        SaveContext {
            platform: "linux".into(),
            install_dir: Some(install.to_path_buf()),
            env: SaveEnv::Native,
        }
    }

    #[test]
    fn zips_and_restores_save_locations() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("games/celeste");
        fs::create_dir_all(install.join("Saves/sub")).unwrap();
        fs::create_dir_all(install.join("Config")).unwrap();
        fs::write(install.join("Saves/0.celeste"), b"slot 0").unwrap();
        fs::write(install.join("Saves/settings.txt"), b"not a save").unwrap();
        fs::write(install.join("Saves/sub/1.celeste"), b"nested").unwrap();
        fs::write(install.join("Config/opts.ini"), b"opts").unwrap();
        fs::write(install.join("profile.dat"), b"profile").unwrap();
        let g = game(serde_json::json!([
            { "platform": "linux", "path": "{game}/Saves/*.celeste" },
            { "platform": "windows", "path": "{game}\\Other" },
            { "platform": "linux", "path": "{game}/Config" },
            { "platform": "linux", "path": "{game}/profile.dat" },
            { "platform": "linux", "path": "{game}" },
        ]));
        let ctx = ctx(&install);
        let locs = locations(&g, &ctx);
        assert_eq!(
            locs.iter().map(|l| l.index).collect::<Vec<_>>(),
            [0, 1, 2],
            "Windows entries don't count; the whole install folder is too broad"
        );

        let first = scan(&locs).unwrap();
        let names: Vec<&str> = first.files.iter().map(|f| f.zip_path.as_str()).collect();
        assert_eq!(
            names,
            [
                "locations/0/0.celeste",
                "locations/1/opts.ini",
                "locations/2/profile.dat"
            ],
            "wildcards match one level and other files are left out"
        );
        let zip = build_zip("g", "linux", &locs, &first).unwrap();

        // Change and add saves, then restore the snapshot over them.
        fs::write(install.join("Saves/0.celeste"), b"slot 0, later").unwrap();
        fs::write(install.join("Saves/2.celeste"), b"new slot").unwrap();
        assert_ne!(scan(&locs).unwrap().fingerprint, first.fingerprint);
        restore(&zip, "linux", &locs).unwrap();
        assert_eq!(
            fs::read(install.join("Saves/0.celeste")).unwrap(),
            b"slot 0"
        );
        assert!(
            !install.join("Saves/2.celeste").exists(),
            "files not in the snapshot go"
        );
        assert!(
            install.join("Saves/settings.txt").exists(),
            "unrelated files stay"
        );
        assert_eq!(scan(&locs).unwrap().fingerprint, first.fingerprint);

        assert!(
            restore(&zip, "windows", &locs).is_err(),
            "other platforms are refused"
        );
    }

    #[test]
    fn restores_into_missing_folders_and_files() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a/game");
        fs::create_dir_all(from.join("Config")).unwrap();
        fs::write(from.join("Config/opts.ini"), b"opts").unwrap();
        fs::write(from.join("profile.dat"), b"profile").unwrap();
        let g = game(serde_json::json!([
            { "platform": "linux", "path": "{game}/Config" },
            { "platform": "linux", "path": "{game}/profile.dat" },
        ]));
        let locs = locations(&g, &ctx(&from));
        let zip = build_zip("g", "linux", &locs, &scan(&locs).unwrap()).unwrap();

        // Another device where neither exists yet.
        let to = dir.path().join("b/game");
        let locs = locations(&g, &ctx(&to));
        restore(&zip, "linux", &locs).unwrap();
        assert_eq!(fs::read(to.join("Config/opts.ini")).unwrap(), b"opts");
        assert_eq!(fs::read(to.join("profile.dat")).unwrap(), b"profile");
    }

    #[test]
    fn refuses_archives_escaping_the_save_folder() {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("games/x");
        let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
        let locs = locations(&g, &ctx(&install));
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        zip.start_file(MANIFEST, opts).unwrap();
        zip.write_all(
            br#"{"format":1,"game_id":"g","platform":"linux","locations":[],"created_at":""}"#,
        )
        .unwrap();
        zip.start_file("locations/0/../../evil", opts).unwrap();
        zip.write_all(b"x").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        assert!(restore(&bytes, "linux", &locs).is_err());
        assert!(!dir.path().join("games/evil").exists());
    }

    #[test]
    fn refuses_symlink_entries() {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("games/x");
        let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
        let locs = locations(&g, &ctx(&install));
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        zip.start_file(MANIFEST, opts).unwrap();
        zip.write_all(
            br#"{"format":1,"game_id":"g","platform":"linux","locations":[{"index":0,"path":"{game}/Saves"}],"created_at":""}"#,
        )
        .unwrap();
        zip.add_symlink("locations/0/link", "/etc/passwd", opts)
            .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        assert!(restore(&bytes, "linux", &locs).is_err());
        assert!(!install.join("Saves/link").exists());
        assert!(fs::symlink_metadata(install.join("Saves/link")).is_err());
    }

    #[test]
    fn detects_changes_like_the_docs() {
        let snap = |id: &str| SaveSnapshot {
            id: id.into(),
            game_id: None,
            parent_id: None,
            device_name: None,
            platform: "linux".into(),
            size: 0,
            sha256: String::new(),
            created_at: None,
        };
        let info = |cloud: Option<SaveSnapshot>| SavesInfo {
            cloud,
            snapshots: vec![],
            max_snapshot_bytes: 0,
            keep: 0,
        };
        let empty = Scan {
            files: vec![],
            fingerprint: "e".into(),
        };
        let some = Scan {
            files: vec![LocalFile {
                zip_path: "locations/0/a".into(),
                path: "a".into(),
                size: 1,
                modified: None,
            }],
            fingerprint: "f".into(),
        };
        let never = GameSync::default();
        assert_eq!(changes(&never, &empty, &info(None)), (false, false));
        assert_eq!(changes(&never, &some, &info(None)), (true, false));
        assert_eq!(
            changes(&never, &empty, &info(Some(snap("s1")))),
            (false, true)
        );
        let synced = GameSync {
            synced_id: Some("s1".into()),
            synced_fingerprint: Some("f".into()),
            ..Default::default()
        };
        assert_eq!(
            changes(&synced, &some, &info(Some(snap("s1")))),
            (false, false)
        );
        assert_eq!(
            changes(&synced, &empty, &info(Some(snap("s1")))),
            (true, false)
        );
        assert_eq!(
            changes(&synced, &some, &info(Some(snap("s2")))),
            (false, true)
        );
        assert_eq!(
            changes(&synced, &empty, &info(Some(snap("s2")))),
            (true, true)
        );

        assert!(
            saves_gone(&synced, &empty),
            "deleting every save needs asking"
        );
        assert!(!saves_gone(&synced, &some));
        assert!(!saves_gone(&never, &empty));
        let synced_empty = GameSync {
            synced_fingerprint: Some(empty_fingerprint()),
            ..synced
        };
        assert!(!saves_gone(&synced_empty, &empty), "already empty in sync");
    }

    #[test]
    fn spots_empty_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("games/x");
        fs::create_dir_all(install.join("Saves")).unwrap();
        let g = game(serde_json::json!([{ "platform": "linux", "path": "{game}/Saves" }]));
        let locs = locations(&g, &ctx(&install));
        let empty = scan(&locs).unwrap();
        assert_eq!(empty.fingerprint, empty_fingerprint());
        assert!(zip_is_empty(&build_zip("g", "linux", &locs, &empty).unwrap()).unwrap());
        fs::write(install.join("Saves/a"), b"a").unwrap();
        let some = scan(&locs).unwrap();
        assert!(!zip_is_empty(&build_zip("g", "linux", &locs, &some).unwrap()).unwrap());
    }
}
