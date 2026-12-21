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

mod backups;
mod chunked;
mod decide;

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

// ---- Save locations on disk ----

/// One save location of the build's platform, resolved on this machine.
#[derive(Debug, Clone)]
struct Location {
    /// Position among the game's save locations for this platform.
    index: usize,
    template: String,
    /// The template resolved here (wildcards and all).
    resolved: PathBuf,
    /// The folder files are stored relative to.
    base: PathBuf,
    rule: Rule,
}

#[derive(Debug, Clone)]
enum Rule {
    /// Everything under `base`. A missing `base` may also turn out to be a
    /// single file when restoring (see `prepare_restore`).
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
            let Some(resolved) = saves::resolve(&path, ctx) else {
                log::info!("save location {path:?} can't be resolved here; skipping it");
                return None;
            };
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
                resolved,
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

    /// Whether `rel` is left out as volatile. A location naming one file
    /// always syncs it.
    fn volatile(&self, rel: &str) -> bool {
        !matches!(self.rule, Rule::File(_)) && is_volatile(rel)
    }
}

/// Files that change on every launch without being saves: logs, crash
/// dumps, shader caches, engine analytics (Unity keeps `Unity/<id>/Analytics`
/// next to the saves in LocalLow).
fn is_volatile(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let Some((name, dirs)) = parts.split_last() else {
        return false;
    };
    if name.ends_with(".log") || *name == "output_log.txt" || name.ends_with(".dmp") {
        return true;
    }
    if dirs
        .iter()
        .any(|d| matches!(*d, "crashes" | "crashdumps" | "shadercache" | "gpucache"))
    {
        return true;
    }
    dirs.iter()
        .position(|d| *d == "unity")
        .is_some_and(|u| dirs[u + 1..].contains(&"analytics"))
}

/// The resolved locations, as stored in `GameSync::synced_bases`.
fn bases(locs: &[Location]) -> Vec<String> {
    locs.iter()
        .map(|l| format!("{}={}", l.index, l.resolved.display()))
        .collect()
}

/// For the log: where each location points and whether it exists.
fn describe_locations(locs: &[Location]) -> String {
    locs.iter()
        .map(|l| {
            format!(
                "#{} {:?} -> {} ({})",
                l.index,
                l.template,
                l.resolved.display(),
                if l.base.is_dir() {
                    "folder exists"
                } else {
                    "folder missing"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

struct LocalFile {
    /// `locations/<index>/<rel>`
    zip_path: String,
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

#[derive(Default)]
struct Walked {
    files: Vec<LocalFile>,
    volatile: Vec<LocalFile>,
    /// Staged files left by an interrupted restore.
    stray: Vec<PathBuf>,
}

fn tmp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!(".{name}{TMP_SUFFIX}"))
}

/// The files on disk, sorted by zip path. Symlinks are never followed.
fn walk(locs: &[Location]) -> Result<Walked> {
    let mut w = Walked::default();
    for loc in locs {
        let add = |w: &mut Walked, rel: String, path: PathBuf, meta: &fs::Metadata| {
            let file = LocalFile {
                zip_path: format!("locations/{}/{rel}", loc.index),
                path,
                size: meta.len(),
                modified: meta.modified().ok(),
            };
            if loc.volatile(&rel) {
                w.volatile.push(file);
            } else {
                w.files.push(file);
            }
        };
        if let Rule::File(name) = &loc.rule {
            let path = loc.base.join(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() => add(&mut w, name.clone(), path.clone(), &meta),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let tmp = tmp_path(&path);
            if tmp.is_file() {
                w.stray.push(tmp);
            }
            continue;
        }
        // A plain path that is a file (a single-file location first seen
        // before it existed): the same as `Rule::File`.
        if let Rule::All { name } = &loc.rule {
            if let Ok(meta) = fs::symlink_metadata(&loc.base) {
                if meta.is_file() {
                    add(&mut w, name.clone(), loc.base.clone(), &meta);
                    let tmp = tmp_path(&loc.base);
                    if tmp.is_file() {
                        w.stray.push(tmp);
                    }
                    continue;
                }
            }
        }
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
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                let meta = entry.metadata()?;
                if meta.is_dir() {
                    stack.push((entry.path(), rel));
                } else if meta.is_file() && name.ends_with(TMP_SUFFIX) {
                    w.stray.push(entry.path());
                } else if meta.is_file() && loc.includes(&rel) {
                    add(&mut w, rel, entry.path(), &meta);
                }
            }
        }
    }
    w.files.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    w.volatile.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    Ok(w)
}

/// What's on disk right now.
struct Scan {
    /// Save files (volatile ones left out).
    files: Vec<LocalFile>,
    bytes: u64,
    /// Hash over the sorted (path, size, content hash) list of `files`.
    fingerprint: String,
    /// The same over volatile files too: what older versions stored.
    legacy_fingerprint: String,
}

fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// `(zip path, size, content hash, volatile)` lines into a fingerprint.
fn fingerprint(lines: &mut [(String, u64, String, bool)], with_volatile: bool) -> String {
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Sha256::new();
    for (path, size, hash, volatile) in lines.iter() {
        if with_volatile || !volatile {
            h.update(format!("{path}\0{size}\0{hash}\n"));
        }
    }
    hex::encode(h.finalize())
}

fn scan(locs: &[Location]) -> Result<Scan> {
    let w = walk(locs)?;
    let mut lines = Vec::with_capacity(w.files.len() + w.volatile.len());
    for (f, volatile) in w
        .files
        .iter()
        .map(|f| (f, false))
        .chain(w.volatile.iter().map(|f| (f, true)))
    {
        lines.push((f.zip_path.clone(), f.size, hash_file(&f.path)?, volatile));
    }
    Ok(Scan {
        bytes: w.files.iter().map(|f| f.size).sum(),
        fingerprint: fingerprint(&mut lines, false),
        legacy_fingerprint: fingerprint(&mut lines, true),
        files: w.files,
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

    fn describe(&self) -> String {
        format!(
            "{} files, {} bytes, fingerprint {}, newest change {}",
            self.files.len(),
            self.bytes,
            short(&self.fingerprint),
            self.newest().as_deref().unwrap_or("-")
        )
    }

    fn view<'a>(&'a self, bases: &'a [String]) -> Local<'a> {
        Local {
            files: self.files.len(),
            fingerprint: &self.fingerprint,
            legacy_fingerprint: &self.legacy_fingerprint,
            bases,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    #[serde(default)]
    game_id: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    locations: Vec<ManifestLocation>,
    #[serde(default)]
    created_at: String,
    /// Extras for the conflict dialog; other clients may leave them out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// Newest modification time of the save files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newest_modified_at: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ManifestLocation {
    index: usize,
    #[serde(default)]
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
        files: Some(scan.files.len()),
        bytes: Some(scan.bytes),
        newest_modified_at: scan.newest(),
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

struct ArchiveFile {
    /// `/`-separated, checked by `paths::safe_relative`.
    rel_str: String,
    rel: PathBuf,
    data: Vec<u8>,
}

/// A snapshot or backup, read and checked.
struct Archive {
    manifest: Manifest,
    entries: BTreeMap<usize, Vec<ArchiveFile>>,
}

impl Archive {
    fn save_files(&self) -> usize {
        self.entries
            .values()
            .flatten()
            .filter(|f| !is_volatile(&f.rel_str))
            .count()
    }

    fn save_bytes(&self) -> u64 {
        self.entries
            .values()
            .flatten()
            .filter(|f| !is_volatile(&f.rel_str))
            .map(|f| f.data.len() as u64)
            .sum()
    }
}

/// Reads everything first, so a bad archive changes nothing on disk.
fn read_archive(zip_bytes: &[u8]) -> Result<Archive> {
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
    let mut entries: BTreeMap<usize, Vec<ArchiveFile>> = BTreeMap::new();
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
            log::warn!("ignoring unexpected entry {name:?} in a save archive");
            continue;
        };
        let rel_path = paths::safe_relative(rel)?;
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
        entries.entry(index).or_default().push(ArchiveFile {
            rel_str: rel.to_string(),
            rel: rel_path,
            data,
        });
    }
    Ok(Archive { manifest, entries })
}

/// Save files in a zip on disk (for the backup list).
fn count_zip_files(path: &Path) -> Option<usize> {
    let zip = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    let names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok().map(|n| n.to_string()))
        .collect();
    Some(
        names
            .iter()
            .filter(|n| *n != MANIFEST && !n.ends_with('/') && !is_volatile(n))
            .count(),
    )
}

/// Pairs each location in a snapshot with the local one it belongs to, as
/// `(index in the snapshot, position in locs)`. The same template wins (the
/// server's list may have been reordered or grown since); otherwise the same
/// index, for a template whose text changed.
fn map_locations(manifest: &[ManifestLocation], locs: &[Location]) -> Vec<(usize, usize)> {
    let mut used = vec![false; locs.len()];
    let mut out = Vec::new();
    let mut unmatched = Vec::new();
    for m in manifest {
        let want = saves::normalize_template(&m.path);
        let found = (0..locs.len()).find(|&p| {
            !used[p] && !want.is_empty() && saves::normalize_template(&locs[p].template) == want
        });
        match found {
            Some(p) => {
                used[p] = true;
                out.push((m.index, p));
            }
            None => unmatched.push(m),
        }
    }
    for m in unmatched {
        match (0..locs.len()).find(|&p| !used[p] && locs[p].index == m.index) {
            Some(p) => {
                log::warn!(
                    "save location {} {:?} in the archive matched {:?} here by position only",
                    m.index,
                    m.path,
                    locs[p].template
                );
                used[p] = true;
                out.push((m.index, p));
            }
            None => log::warn!(
                "save location {} {:?} in the archive has no counterpart here",
                m.index,
                m.path
            ),
        }
    }
    out
}

/// The fingerprint the archive's files would have once restored here.
fn archive_fingerprint(archive: &Archive, locs: &[Location]) -> String {
    let mapping = map_locations(&archive.manifest.locations, locs);
    let mut lines = Vec::new();
    for (zi, p) in &mapping {
        let loc = &locs[*p];
        for f in archive.entries.get(zi).into_iter().flatten() {
            if !loc.volatile(&f.rel_str) {
                lines.push((
                    format!("locations/{}/{}", loc.index, f.rel_str),
                    f.data.len() as u64,
                    fsutil::sha256_hex(&f.data),
                    false,
                ));
            }
        }
    }
    // Files with no place here make it differ from anything local.
    for (zi, files) in &archive.entries {
        if !files.is_empty() && !mapping.iter().any(|(z, _)| z == zi) {
            lines.push((format!("unplaced/{zi}"), 0, String::new(), false));
        }
    }
    fingerprint(&mut lines, false)
}

/// Files written next to their targets, ready to be moved in. Dropping it
/// without committing removes them.
struct Staged {
    /// (temp file, target)
    moves: Vec<(PathBuf, PathBuf)>,
    /// Per restored location (position in `locs`): the files it will hold.
    keep: Vec<(usize, HashSet<PathBuf>)>,
    bytes: u64,
}

impl Drop for Staged {
    fn drop(&mut self) {
        for (tmp, _) in &self.moves {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Writes the archive's files next to where they go. Nothing the game uses
/// changes yet, so any failure (bad archive, disk full) leaves the saves as
/// they were.
fn prepare_restore(archive: &Archive, platform: &str, locs: &[Location]) -> Result<Staged> {
    let manifest = &archive.manifest;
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
    let mapping = map_locations(&manifest.locations, locs);
    for (zi, files) in &archive.entries {
        if !files.is_empty() && !mapping.iter().any(|(z, _)| z == zi) {
            return Err(Error::invalid(format!(
                "The saves hold files for a save location that doesn't exist here ({}), so they weren't restored.",
                manifest
                    .locations
                    .iter()
                    .find(|l| l.index == *zi)
                    .map_or("unknown", |l| l.path.as_str())
            )));
        }
    }
    let mut staged = Staged {
        moves: Vec::new(),
        keep: Vec::new(),
        bytes: 0,
    };
    // Only locations the other device could resolve are in the snapshot;
    // the rest are left alone rather than emptied.
    for (zi, p) in &mapping {
        let loc = &locs[*p];
        let files: &[ArchiveFile] = archive
            .entries
            .get(zi)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for stray in walk(std::slice::from_ref(loc))?.stray {
            log::info!(
                "removing {} left by an interrupted restore",
                stray.display()
            );
            let _ = fs::remove_file(stray);
        }
        // A plain path that doesn't exist here may be a single file, which
        // the snapshot shows by holding just that name.
        let base = match &loc.rule {
            Rule::All { name }
                if !loc.base.is_dir() && files.len() == 1 && files[0].rel == Path::new(name) =>
            {
                loc.base.parent().map(Path::to_path_buf).unwrap_or_default()
            }
            _ => loc.base.clone(),
        };
        let mut keep = HashSet::new();
        for f in files {
            if loc.volatile(&f.rel_str) {
                continue;
            }
            let target = base.join(&f.rel);
            let tmp = tmp_path(&target);
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut out = File::create(&tmp)?;
            staged.moves.push((tmp, target.clone()));
            out.write_all(&f.data)?;
            out.sync_all()?;
            staged.bytes += f.data.len() as u64;
            keep.insert(target);
        }
        staged.keep.push((*p, keep));
    }
    Ok(staged)
}

/// Moves the staged files in and removes the ones the snapshot doesn't have.
fn commit_restore(mut staged: Staged, locs: &[Location]) -> Result<usize> {
    let moves = std::mem::take(&mut staged.moves);
    for (i, (tmp, target)) in moves.iter().enumerate() {
        if let Err(e) = fs::rename(tmp, target) {
            for (t, _) in &moves[i..] {
                let _ = fs::remove_file(t);
            }
            return Err(e.into());
        }
    }
    for (p, keep) in &staged.keep {
        for old in walk(std::slice::from_ref(&locs[*p]))?.files {
            if !keep.contains(&old.path) {
                log::info!(
                    "removing {} (not in the restored saves)",
                    old.path.display()
                );
                fsutil::remove_file_if_exists(&old.path)?;
            }
        }
    }
    Ok(moves.len())
}

/// Restores an archive in one go (tests and simple callers).
#[cfg(test)]
fn restore(zip_bytes: &[u8], platform: &str, locs: &[Location]) -> Result<usize> {
    let archive = read_archive(zip_bytes)?;
    commit_restore(prepare_restore(&archive, platform, locs)?, locs)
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

enum Upload {
    Done,
    Conflict,
}

/// Uploads the local saves; on success they become the synced state.
#[allow(clippy::too_many_arguments)]
async fn upload(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    force: bool,
    why: &str,
) -> Result<Upload> {
    let result = upload_inner(state, api, game_id, platform, locs, parent, force, why).await;
    tidy_pending_zip(state, game_id);
    result
}

#[allow(clippy::too_many_arguments)]
async fn upload_inner(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    force: bool,
    why: &str,
) -> Result<Upload> {
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let synced_bases = bases(&locs);
    let pending = load_sync(state, game_id).pieces;
    let kept_zip = pending_zip_path(state, game_id);
    let (wanted_parent, kept) = (parent.clone(), pending.clone());
    let (scan, zip, resumed) = blocking(move || {
        let scan = scan(&locs)?;
        // An upload in pieces that broke off goes on with the same zip, if
        // the save files are still the ones in it.
        if let Some(p) =
            kept.filter(|p| p.matches(&scan.fingerprint, wanted_parent.as_deref(), force))
        {
            match fs::read(&kept_zip) {
                Ok(zip) if zip.len() as u64 == p.size && fsutil::sha256_hex(&zip) == p.sha256 => {
                    return Ok((scan, zip, true));
                }
                _ => log::info!(
                    "cloud saves for {id}: the zip of upload {} is gone; zipping again",
                    p.id
                ),
            }
        }
        let zip = build_zip(&id, &plat, &locs, &scan)?;
        Ok((scan, zip, false))
    })
    .await?;
    log::info!(
        "cloud saves for {game_id}: uploading ({why}): {}, {} bytes zipped{}, parent {}, force {force}",
        scan.describe(),
        zip.len(),
        if resumed { " (resuming)" } else { "" },
        parent.as_deref().unwrap_or("none"),
    );
    let max = state.cloud.max_bytes.load(Ordering::Relaxed);
    if max > 0 && zip.len() as u64 > max {
        return Err(Error::invalid(format!(
            "The saves are {} MB, more than the server's limit of {} MB, so they weren't uploaded.",
            zip.len() >> 20,
            max >> 20
        )));
    }
    let size = zip.len() as u64;
    // A large zip on a server not heard from yet: learn whether it takes
    // pieces before choosing.
    if size > chunked::PIECES_ABOVE && !state.cloud.pieces() {
        if let Err(e) = refresh_server(state, api).await {
            log::info!("cloud saves for {game_id}: couldn't recheck the server's features: {e}");
        }
    }
    let mut snapshot = None;
    if chunked::mode(state.cloud.pieces(), size) == chunked::Mode::Pieces {
        let sha = fsutil::sha256_hex(&zip);
        if !resumed {
            let path = pending_zip_path(state, game_id);
            let bytes = zip.clone();
            blocking(move || {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                let tmp = path.with_extension("zip.tmp");
                fs::write(&tmp, &bytes)?;
                fs::rename(&tmp, &path)?;
                Ok(())
            })
            .await?;
        }
        let started_at = now();
        let job = chunked::Job {
            game_id,
            platform,
            parent: parent.as_deref(),
            force,
            zip: &zip,
            sha256: &sha,
            fingerprint: &scan.fingerprint,
            started_at: &started_at,
        };
        let sent = chunked::send(api, &job, pending, |p| {
            store_sync(state, game_id, |s| s.pieces = p.cloned());
        })
        .await?;
        match sent {
            chunked::Sent::Done(s) => snapshot = Some(s),
            chunked::Sent::Conflict => {
                log::info!(
                    "cloud saves for {game_id}: the server refused the upload, the cloud version moved on from {}",
                    parent.as_deref().unwrap_or("nothing")
                );
                return Ok(Upload::Conflict);
            }
            chunked::Sent::Unsupported => {
                log::info!("cloud saves for {game_id}: the server doesn't take uploads in pieces; sending it in one request");
                store_sync(state, game_id, |s| s.pieces = None);
            }
        }
    }
    let snapshot = match snapshot {
        Some(s) => s,
        None => {
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                match api
                    .upload_save(game_id, platform, parent.as_deref(), force, zip.clone())
                    .await
                {
                    Ok(s) => break s,
                    Err(e) if e.is_api("conflict") => {
                        log::info!(
                            "cloud saves for {game_id}: the server refused the upload, the cloud version moved on from {}",
                            parent.as_deref().unwrap_or("nothing")
                        );
                        return Ok(Upload::Conflict);
                    }
                    Err(Error::Api { status: 413, .. }) => {
                        return Err(Error::invalid(chunked::too_large(
                            size,
                            state.cloud.pieces(),
                        )))
                    }
                    // A 400 can be a corrupted upload (hash mismatch): try once more.
                    Err(Error::Api { status: 400, .. }) if attempt < 2 => continue,
                    Err(e) if e.is_retryable() && attempt < 3 => {
                        log::warn!("cloud saves for {game_id}: upload attempt {attempt} failed: {e}; retrying");
                        tokio::time::sleep(Duration::from_secs(5 * u64::from(attempt))).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    };
    log::info!(
        "cloud saves for {game_id}: uploaded as {} (fingerprint {})",
        snapshot.id,
        short(&scan.fingerprint)
    );
    store_sync(state, game_id, |s| {
        mark_synced(
            s,
            snapshot.id.clone(),
            scan.fingerprint.clone(),
            synced_bases,
        );
    });
    Ok(Upload::Done)
}

/// The record after a successful upload or restore.
fn mark_synced(s: &mut GameSync, id: String, fingerprint: String, bases: Vec<String>) {
    s.synced_id = Some(id);
    s.synced_fingerprint = Some(fingerprint);
    s.fingerprint_version = FINGERPRINT_VERSION;
    s.synced_bases = Some(bases);
    s.synced_at = Some(now());
    s.conflict = false;
    s.restoring = None;
    s.pending_upload = false;
    s.last_error = None;
    s.last_error_at = None;
    s.failed_uploads = 0;
    s.played_unchanged_secs = 0;
    s.missing_after_play = false;
    s.pieces = None;
}

fn record_failure(state: &AppState, game_id: &str, e: &Error) {
    log::warn!("cloud saves for {game_id}: upload failed: {e}");
    store_sync(state, game_id, |s| {
        s.pending_upload = true;
        s.last_error = Some(e.to_string());
        s.last_error_at = Some(now());
        s.failed_uploads += 1;
    });
}

/// What the sync record says once a restore is done.
enum Mark {
    /// The restored snapshot is the synced state.
    Synced(String),
    /// An older version was restored on purpose: it differs from the cloud
    /// version `cloud_id` and still has to be uploaded over it.
    Pending { cloud_id: String },
    /// A local backup was restored: it uploads like any local change.
    LocalChange,
}

enum RestoreOutcome {
    Done {
        files: usize,
    },
    /// The archive is empty and would wipe the local saves; not restored.
    WouldEmpty,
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
    mark: Mark,
) -> Result<RestoreOutcome> {
    let max = if max_bytes == 0 {
        MAX_UNPACKED
    } else {
        max_bytes
    };
    log::info!(
        "cloud saves for {game_id}: downloading {} ({} bytes, from {}, {})",
        cloud.id,
        cloud.size,
        cloud.device_name.as_deref().unwrap_or("unknown device"),
        cloud.created_at.as_deref().unwrap_or("unknown time")
    );
    let zip = api.download_save(&cloud.id, max).await?;
    restore_zip(
        state,
        game_id,
        platform,
        locs,
        zip,
        cloud.id.clone(),
        allow_empty,
        "before-cloud",
        mark,
    )
    .await
}

/// Backs up the local saves, then restores `zip` over them, staged and
/// marked in the record while files move.
#[allow(clippy::too_many_arguments)]
async fn restore_zip(
    state: &AppState,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    zip: Vec<u8>,
    label: String,
    allow_empty: bool,
    reason: &'static str,
    mark: Mark,
) -> Result<RestoreOutcome> {
    let db = state.paths.cloud_saves();
    let backups = backups_dir(state, game_id);
    let (id, plat) = (game_id.to_string(), platform.to_string());
    let outcome = blocking(move || {
        let archive = read_archive(&zip)?;
        let before = scan(&locs)?;
        let incoming = archive.save_files();
        log::info!(
            "cloud saves for {id}: restoring {label}: {incoming} save files ({} bytes); replacing {}; folders {}",
            archive.save_bytes(),
            before.describe(),
            describe_locations(&locs)
        );
        if !allow_empty && incoming == 0 && !before.files.is_empty() {
            log::info!("cloud saves for {id}: {label} holds no save files; not wiping the local ones");
            return Ok(RestoreOutcome::WouldEmpty);
        }
        if !before.files.is_empty() {
            let backup = backups::write(&backups, reason, &build_zip(&id, &plat, &locs, &before)?)?;
            log::info!("cloud saves for {id}: backed up the local saves to {}", backup.display());
        }
        let staged = prepare_restore(&archive, &plat, &locs)?;
        store_sync_at(&db, &id, |s| s.restoring = Some(label.clone()));
        let files = commit_restore(staged, &locs)?;
        let after = scan(&locs)?;
        log::info!("cloud saves for {id}: restored {label}: {}", after.describe());
        let synced_bases = bases(&locs);
        store_sync_at(&db, &id, |s| {
            match mark {
                Mark::Synced(sid) => mark_synced(s, sid, after.fingerprint.clone(), synced_bases),
                Mark::Pending { cloud_id } => {
                    // Never equal to a real fingerprint: counts as changed.
                    mark_synced(s, cloud_id, format!("restored:{label}"), synced_bases);
                    s.pending_upload = true;
                }
                Mark::LocalChange => s.pending_upload = true,
            }
            s.restoring = None;
        });
        Ok(RestoreOutcome::Done { files })
    })
    .await;
    // A restored snapshot replaces an upload of older local saves.
    tidy_pending_zip(state, game_id);
    outcome
}

/// Brings local saves and the cloud version in line before a launch.
pub async fn before_launch(state: &AppState, game_id: &str) -> Result<Prepared> {
    let ready = |notice: Option<String>| Ok(Prepared::Ready { notice });
    match ensure_enabled(state).await {
        Enabled::Yes => {}
        Enabled::No | Enabled::SignedOut => return ready(None),
        Enabled::Unknown(e) => {
            log::warn!("cloud saves for {game_id}: can't tell whether the server keeps saves: {e}");
            return Ok(Prepared::Failed {
                message: format!(
                    "Couldn't reach the server to check for cloud saves ({e}). If you play now and this computer doesn't have your latest saves, you'll have to pick a version later."
                ),
            });
        }
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    if locs.is_empty() {
        log::info!("cloud saves for {game_id}: no save location resolves here; not syncing");
        return ready(None);
    }
    let sync = load_sync(state, game_id);
    let here = bases(&locs);
    let l = locs.clone();
    let local = blocking(move || scan(&l)).await?;
    log::info!(
        "cloud saves for {game_id}: before launch; {:?}; locations {}; local {}; synced {} (fingerprint {}, v{})",
        ctx.env,
        describe_locations(&locs),
        local.describe(),
        sync.synced_id.as_deref().unwrap_or("never"),
        sync.synced_fingerprint.as_deref().map_or("-", short),
        sync.fingerprint_version,
    );
    let api = state.api()?;
    let info = match api.saves(game_id).await {
        Ok(i) => i,
        Err(Error::Unauthorized) => return Err(Error::Unauthorized),
        Err(e) => {
            let base = decide::baseline(&sync, &here);
            log::warn!("cloud saves for {game_id}: couldn't get the cloud version: {e} ({base:?})");
            if base != Baseline::Known {
                return Ok(Prepared::Failed {
                    message: format!(
                        "Couldn't check the cloud saves ({e}). This computer hasn't synced this game yet, so the cloud may have newer saves."
                    ),
                });
            }
            let what = if e.is_storage_unavailable() {
                "The server's storage is unavailable right now"
            } else if e.is_offline() {
                "Couldn't reach the server"
            } else {
                "Couldn't check the cloud saves"
            };
            return ready(Some(format!(
                "{what}, so saves weren't synced. They'll upload after you play once it's back."
            )));
        }
    };
    if let Some(c) = &info.cloud {
        log::info!(
            "cloud saves for {game_id}: cloud version {} ({}, {} bytes, from {}, {}); {} in history",
            c.id,
            c.platform,
            c.size,
            c.device_name.as_deref().unwrap_or("unknown device"),
            c.created_at.as_deref().unwrap_or("unknown time"),
            info.snapshots.len()
        );
    } else {
        log::info!("cloud saves for {game_id}: nothing in the cloud");
    }
    let cloud = info.cloud.as_ref().map(|c| Cloud {
        id: &c.id,
        same_platform: c.platform == ctx.platform,
    });
    let decision = decide::before_launch(&sync, &local.view(&here), cloud);
    log::info!("cloud saves for {game_id}: decision before launch: {decision:?}");
    let platform = ctx.platform.as_str();
    match decision {
        Before::Nothing(_) => ready(None),
        Before::OtherPlatform => ready(info.cloud.map(|c| {
            format!(
                "The cloud save is from the {} version of the game, so it wasn't restored.",
                c.platform
            )
        })),
        Before::Upload { parent, why } => {
            match upload(
                state,
                &api,
                game_id,
                platform,
                locs.clone(),
                parent,
                false,
                why,
            )
            .await
            {
                Ok(Upload::Done) => ready(None),
                Ok(Upload::Conflict) => {
                    let info = api.saves(game_id).await?;
                    ask(
                        state,
                        &api,
                        game_id,
                        platform,
                        locs,
                        &local,
                        Ask::BothChanged,
                        &info,
                    )
                    .await
                }
                Err(e) => {
                    record_failure(state, game_id, &e);
                    ready(Some(format!(
                        "Couldn't upload your saves ({e}). Ferric will try again after you play."
                    )))
                }
            }
        }
        Before::Restore(_) => {
            let Some(cloud) = info.cloud.clone() else {
                return ready(None);
            };
            let result = restore_cloud(
                state,
                &api,
                game_id,
                platform,
                locs.clone(),
                &cloud,
                info.max_snapshot_bytes,
                false,
                Mark::Synced(cloud.id.clone()),
            )
            .await;
            match result {
                // Another device's saves were all deleted: ask before
                // wiping this one's.
                Ok(RestoreOutcome::WouldEmpty) => {
                    ask(
                        state,
                        &api,
                        game_id,
                        platform,
                        locs,
                        &local,
                        Ask::BothChanged,
                        &info,
                    )
                    .await
                }
                Ok(RestoreOutcome::Done { files }) => ready(Some(format!(
                    "Restored your saves from {} ({files} files).",
                    cloud.device_name.as_deref().unwrap_or("the cloud")
                ))),
                Err(e) => {
                    log::error!("cloud saves for {game_id}: restore failed: {e}");
                    Ok(Prepared::Failed {
                        message: format!("Couldn't restore your cloud saves: {e}"),
                    })
                }
            }
        }
        Before::Ask(kind) => ask(state, &api, game_id, platform, locs, &local, kind, &info).await,
    }
}

/// What a cloud version holds, for the conflict dialog.
#[derive(Default)]
struct CloudDetail {
    files: Option<usize>,
    bytes: Option<u64>,
    modified_at: Option<String>,
}

/// Settles what needs no question (the same files on both sides, or an
/// empty cloud version against saves this device never synced), else
/// returns the conflict for the player.
#[allow(clippy::too_many_arguments)]
async fn ask(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    local: &Scan,
    kind: Ask,
    info: &crate::api::SavesInfo,
) -> Result<Prepared> {
    let Some(cloud) = info.cloud.clone() else {
        return Ok(Prepared::Ready { notice: None });
    };
    let same_platform = cloud.platform == platform;
    let mut detail = CloudDetail::default();
    if same_platform && kind != Ask::LocalMissing {
        let max = if info.max_snapshot_bytes == 0 {
            MAX_UNPACKED
        } else {
            info.max_snapshot_bytes
        };
        let looked = match api.download_save(&cloud.id, max).await {
            Ok(zip) => {
                let l = locs.clone();
                blocking(move || {
                    let a = read_archive(&zip)?;
                    Ok((
                        archive_fingerprint(&a, &l),
                        a.save_files(),
                        a.save_bytes(),
                        a.manifest.newest_modified_at.clone(),
                    ))
                })
                .await
            }
            Err(e) => Err(e),
        };
        match looked {
            Ok((fp, files, bytes, modified_at)) => {
                if fp == local.fingerprint {
                    log::info!(
                        "cloud saves for {game_id}: the local saves are the same as cloud version {}; marking them synced",
                        cloud.id
                    );
                    let synced_bases = bases(&locs);
                    store_sync(state, game_id, |s| {
                        mark_synced(s, cloud.id.clone(), fp, synced_bases)
                    });
                    return Ok(Prepared::Ready { notice: None });
                }
                if files == 0 && kind == Ask::FirstSync {
                    log::info!(
                        "cloud saves for {game_id}: cloud version {} holds no save files; uploading this device's",
                        cloud.id
                    );
                    match upload(
                        state,
                        api,
                        game_id,
                        platform,
                        locs.clone(),
                        Some(cloud.id.clone()),
                        false,
                        "the cloud version is empty",
                    )
                    .await
                    {
                        Ok(Upload::Done) => return Ok(Prepared::Ready { notice: None }),
                        Ok(Upload::Conflict) => {}
                        Err(e) => {
                            record_failure(state, game_id, &e);
                            return Ok(Prepared::Ready {
                                notice: Some(format!(
                                    "Couldn't upload your saves ({e}). Ferric will try again after you play."
                                )),
                            });
                        }
                    }
                }
                detail = CloudDetail {
                    files: Some(files),
                    bytes: Some(bytes),
                    modified_at,
                };
            }
            Err(e) => log::warn!(
                "cloud saves for {game_id}: couldn't look inside {}: {e}",
                cloud.id
            ),
        }
    }
    let cloud_empty = detail.files == Some(0);
    let conflict = Conflict {
        kind,
        local_modified_at: local.newest(),
        local_device: state.settings().device_name,
        local_files: local.files.len(),
        local_bytes: local.bytes,
        cloud_files: detail.files,
        cloud_bytes: detail.bytes,
        cloud_modified_at: detail.modified_at,
        platform_mismatch: !same_platform,
        local_missing: local.files.is_empty(),
        cloud_empty,
        suggested: decide::suggestion(kind, cloud_empty, same_platform),
        cloud,
    };
    log::info!(
        "cloud saves for {game_id}: asking the player ({:?}): local {} vs cloud {} ({:?} files, {:?} bytes, newest change {:?}, from {:?}); suggesting {:?}",
        conflict.kind,
        local.describe(),
        conflict.cloud.id,
        conflict.cloud_files,
        conflict.cloud_bytes,
        conflict.cloud_modified_at,
        conflict.cloud.device_name,
        conflict.suggested
    );
    Ok(Prepared::Conflict(Box::new(conflict)))
}

/// The result of syncing after play, for the player.
#[derive(Default)]
struct Outcome {
    message: Option<String>,
    /// Worth a desktop notification (the player may not be looking).
    notify: bool,
}

/// Uploads the saves after a play session, if they changed.
pub async fn after_exit(app: &AppHandle, game_id: &str, played_secs: Option<u64>) {
    let state = app.state::<AppState>();
    let outcome = sync_after_play(&state, game_id, played_secs).await;
    report(app, game_id, outcome);
    let _ = app.emit("library:changed", ());
}

fn report(app: &AppHandle, game_id: &str, outcome: Outcome) {
    let Some(message) = outcome.message else {
        return;
    };
    let state = app.state::<AppState>();
    if outcome.notify {
        let title = context(&state, game_id)
            .map(|(game, _, _)| game.display_title().to_string())
            .unwrap_or_else(|_| "A game".into());
        crate::notify::send(app, &format!("{title}: cloud saves"), &message);
    }
    let _ = app.emit(
        "game:error",
        serde_json::json!({ "game_id": game_id, "message": message }),
    );
}

async fn sync_after_play(state: &AppState, game_id: &str, played_secs: Option<u64>) -> Outcome {
    match ensure_enabled(state).await {
        Enabled::Yes => {}
        Enabled::No | Enabled::SignedOut => return Outcome::default(),
        Enabled::Unknown(e) => {
            log::warn!(
                "cloud saves for {game_id}: not syncing after play, can't reach the server: {e}"
            );
            return Outcome::default();
        }
    }
    let result: Result<Outcome> = async {
        let _guard = state.cloud.lock.lock().await;
        let (_, ctx, locs) = context(state, game_id)?;
        if locs.is_empty() {
            log::info!("cloud saves for {game_id}: no save location resolves here; nothing to upload");
            return Ok(Outcome::default());
        }
        let sync = load_sync(state, game_id);
        let here = bases(&locs);
        let l = locs.clone();
        let local = blocking(move || scan(&l)).await?;
        let decision = decide::after_exit(&sync, &local.view(&here));
        log::info!(
            "cloud saves for {game_id}: after play ({}); locations {}; local {}; synced {} (fingerprint {}); decision {decision:?}",
            played_secs.map_or("unknown time".into(), |s| format!("{s} s")),
            describe_locations(&locs),
            local.describe(),
            sync.synced_id.as_deref().unwrap_or("never"),
            sync.synced_fingerprint.as_deref().map_or("-", short),
        );
        match decision {
            After::Nothing(_) if local.files.is_empty() => {
                log::warn!(
                    "cloud saves for {game_id}: no save files found after playing, in {}. If the game saves somewhere else, its save locations need fixing.",
                    describe_locations(&locs)
                );
                store_sync(state, game_id, |s| s.missing_after_play = true);
                let long_session = played_secs.is_some_and(|s| s >= 10 * 60);
                if !sync.missing_after_play && long_session {
                    return Ok(Outcome {
                        message: Some(
                            "No save files were found where this game keeps them, so nothing was backed up. If you saved, the game may keep its saves somewhere else.".into(),
                        ),
                        notify: true,
                    });
                }
                Ok(Outcome::default())
            }
            After::Nothing(_) => {
                let before = sync.played_unchanged_secs;
                let after = before.saturating_add(played_secs.unwrap_or(0));
                store_sync(state, game_id, |s| {
                    s.played_unchanged_secs = after;
                    s.missing_after_play = false;
                });
                if before < STALE_PLAY_SECS && after >= STALE_PLAY_SECS {
                    log::warn!(
                        "cloud saves for {game_id}: the save files haven't changed in {} minutes of play; the game may keep its saves elsewhere ({})",
                        after / 60,
                        describe_locations(&locs)
                    );
                }
                Ok(Outcome::default())
            }
            After::Blocked(why) => {
                log::warn!("cloud saves for {game_id}: not uploading: {why}");
                Ok(Outcome {
                    message: Some(
                        "An earlier restore of your saves didn't finish, so nothing was uploaded. It will be finished before you next play.".into(),
                    ),
                    notify: true,
                })
            }
            After::SavesGone => {
                store_sync(state, game_id, |s| s.conflict = true);
                Ok(Outcome {
                    message: Some(
                        "All the save files are gone, so they weren't synced. Next time you play, you can restore them from the cloud.".into(),
                    ),
                    notify: true,
                })
            }
            After::Upload { parent, why } => {
                let api = state.api()?;
                match upload(state, &api, game_id, &ctx.platform, locs, parent, false, why).await {
                    Ok(Upload::Done) => Ok(Outcome::default()),
                    Ok(Upload::Conflict) => {
                        store_sync(state, game_id, |s| {
                            s.conflict = true;
                            s.pending_upload = false;
                        });
                        Ok(Outcome {
                            message: Some(
                                "The cloud has other saves for this game. You'll choose which to keep the next time you play; both are kept until then.".into(),
                            ),
                            notify: true,
                        })
                    }
                    Err(e) => {
                        record_failure(state, game_id, &e);
                        let failures = load_sync(state, game_id).failed_uploads;
                        // A single offline moment isn't worth a pop-up; it
                        // retries when the server is back.
                        let quiet = e.is_offline() && failures < 2;
                        Ok(Outcome {
                            message: (!quiet).then(|| {
                                format!("Couldn't upload your saves: {e}. They stay on this computer and upload once that's fixed.")
                            }),
                            notify: !quiet,
                        })
                    }
                }
            }
        }
    }
    .await;
    result.unwrap_or_else(|e| {
        log::warn!("cloud saves for {game_id}: sync after play failed: {e}");
        Outcome {
            message: Some(format!("Couldn't sync your saves: {e}")),
            notify: false,
        }
    })
}

/// Retries uploads that failed earlier (call when the server is reachable).
pub async fn upload_pending(app: &AppHandle) {
    let state = app.state::<AppState>();
    let db: SyncDb = fsutil::read_json_or_default(&state.paths.cloud_saves());
    for (game_id, g) in db.games {
        if !g.pending_upload || state.running.is_running(&game_id) {
            continue;
        }
        log::info!("cloud saves for {game_id}: retrying the upload that failed earlier");
        let outcome = sync_after_play(&state, &game_id, None).await;
        // Only what needs the player; the game page shows the rest.
        if outcome.notify && outcome.message.is_some() {
            report(app, &game_id, outcome);
        }
    }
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
    log::info!("cloud saves for {game_id}: the player chose to keep the {keep:?} saves");
    match keep {
        Keep::Local => {
            // `force` replaces the cloud version; the old one stays as a backup.
            let up = upload(
                state,
                &api,
                game_id,
                &ctx.platform,
                locs,
                sync.synced_id,
                true,
                "the player kept this device's saves",
            )
            .await;
            match up {
                Ok(Upload::Done) => Ok(()),
                Ok(Upload::Conflict) => {
                    Err(Error::invalid("The server refused the upload. Try again."))
                }
                Err(e) => {
                    record_failure(state, game_id, &e);
                    Err(e)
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
                Mark::Synced(cloud.id.clone()),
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
    log::info!("cloud saves for {game_id}: the player restores cloud version {snapshot_id}");
    let current = info.cloud.as_ref().map(|c| c.id.clone());
    let older = current.as_deref().is_some_and(|c| c != snapshot.id);
    let mark = match &current {
        Some(c) if older => Mark::Pending {
            cloud_id: c.clone(),
        },
        _ => Mark::Synced(snapshot.id.clone()),
    };
    restore_cloud(
        state,
        &api,
        game_id,
        &ctx.platform,
        locs.clone(),
        &snapshot,
        info.max_snapshot_bytes,
        true,
        mark,
    )
    .await?;
    // An older backup becomes the cloud version again, so other devices get
    // it. If that fails, it's recorded as a local change still to upload:
    // the newer cloud version won't come back over it.
    if older {
        upload_now(
            state,
            &api,
            game_id,
            &ctx.platform,
            locs,
            current,
            "restored an older version",
        )
        .await?;
    }
    Ok(())
}

/// Uploads right after a restore the player asked for.
async fn upload_now(
    state: &AppState,
    api: &ApiClient,
    game_id: &str,
    platform: &str,
    locs: Vec<Location>,
    parent: Option<String>,
    why: &str,
) -> Result<()> {
    match upload(state, api, game_id, platform, locs, parent, false, why).await {
        Ok(Upload::Done) => Ok(()),
        Ok(Upload::Conflict) => {
            store_sync(state, game_id, |s| s.conflict = true);
            Err(Error::invalid(
                "Restored here, but the cloud has other saves now. You'll choose which to keep when you play.",
            ))
        }
        Err(e) => {
            record_failure(state, game_id, &e);
            Ok(())
        }
    }
}

/// The local backups of a game's saves, newest first.
pub fn list_backups(state: &AppState, game_id: &str) -> Vec<LocalBackup> {
    backups::list(&backups_dir(state, game_id), count_zip_files)
}

/// The folder holding a game's local backups (created if needed).
pub fn backups_folder(state: &AppState, game_id: &str) -> Result<PathBuf> {
    let dir = backups_dir(state, game_id);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Restores a local backup over the current saves (backed up first). It then
/// uploads like any local change.
pub async fn restore_backup(state: &AppState, game_id: &str, name: &str) -> Result<()> {
    if state.running.is_running(game_id) {
        return Err(Error::invalid("Quit the game first."));
    }
    let _guard = state.cloud.lock.lock().await;
    let (_, ctx, locs) = context(state, game_id)?;
    let path = backups::path(&backups_dir(state, game_id), name)?;
    log::info!("cloud saves for {game_id}: the player restores local backup {name}");
    let zip = fs::read(&path)?;
    restore_zip(
        state,
        game_id,
        &ctx.platform,
        locs.clone(),
        zip,
        format!("backup:{name}"),
        true,
        "before-backup-restore",
        Mark::LocalChange,
    )
    .await?;
    if !state.cloud.enabled() {
        return Ok(());
    }
    let Ok(api) = state.api() else {
        return Ok(());
    };
    let sync = load_sync(state, game_id);
    let parent = match decide::baseline(&sync, &bases(&locs)) {
        Baseline::Known => sync.synced_id,
        _ => None,
    };
    upload_now(
        state,
        &api,
        game_id,
        &ctx.platform,
        locs,
        parent,
        "restored a local backup",
    )
    .await
}

/// What the game page shows about cloud saves.
#[derive(Debug, Serialize)]
pub struct Status {
    /// `disabled`, `no_locations`, `offline`, `synced`, `local_changes`,
    /// `cloud_newer`, `first_sync`, `conflict`, `missing`, `interrupted`,
    /// `empty` or `error`.
    pub state: &'static str,
    pub cloud: Option<SaveSnapshot>,
    /// All snapshots on the server, newest first (older ones are backups).
    pub snapshots: Vec<SaveSnapshot>,
    pub synced_at: Option<String>,
    pub message: Option<String>,
    /// The last upload failed and is still to do.
    pub upload_error: Option<String>,
    pub upload_error_at: Option<String>,
    /// Something looks off with where the saves are read from.
    pub warning: Option<String>,
    pub local_files: Option<usize>,
    pub local_bytes: Option<u64>,
    pub local_modified_at: Option<String>,
    /// Local backups kept for this game.
    pub backups: usize,
}

pub async fn status(state: &AppState, game_id: &str) -> Status {
    let backups = list_backups(state, game_id).len();
    let status = |s: &'static str| Status {
        state: s,
        cloud: None,
        snapshots: Vec::new(),
        synced_at: None,
        message: None,
        upload_error: None,
        upload_error_at: None,
        warning: None,
        local_files: None,
        local_bytes: None,
        local_modified_at: None,
        backups,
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
    let here = bases(&locs);
    let warning = if sync.missing_after_play {
        Some("No save files were found after you last played. If the game keeps its saves somewhere else, they aren't backed up.".to_string())
    } else if sync.played_unchanged_secs >= STALE_PLAY_SECS {
        Some(format!(
            "The save files haven't changed in {} hours of play. If your progress isn't being saved to the cloud, the game may keep its saves somewhere else.",
            sync.played_unchanged_secs / 3600
        ))
    } else {
        None
    };
    let upload_error = sync.last_error.clone().filter(|_| sync.pending_upload);
    let base = Status {
        synced_at: sync.synced_at.clone(),
        upload_error_at: sync
            .last_error_at
            .clone()
            .filter(|_| upload_error.is_some()),
        upload_error,
        warning,
        ..status("error")
    };
    let local = match blocking(move || scan(&locs)).await {
        Ok(l) => l,
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..base
            }
        }
    };
    let base = Status {
        local_files: Some(local.files.len()),
        local_bytes: Some(local.bytes),
        local_modified_at: local.newest(),
        ..base
    };
    let info = match state.api() {
        Ok(api) => api.saves(game_id).await,
        Err(e) => Err(e),
    };
    let info = match info {
        Ok(i) => i,
        Err(e) if e.is_offline() => {
            return Status {
                state: "offline",
                ..base
            }
        }
        Err(e) => {
            return Status {
                message: Some(e.to_string()),
                ..base
            }
        }
    };
    let cloud = info.cloud.as_ref().map(|c| Cloud {
        id: &c.id,
        same_platform: c.platform == ctx.platform,
    });
    let decision = decide::before_launch(&sync, &local.view(&here), cloud);
    let s = match &decision {
        _ if sync.restoring.is_some() => "interrupted",
        Before::Ask(Ask::LocalMissing) => "missing",
        Before::Ask(Ask::FirstSync) => "first_sync",
        Before::Ask(Ask::BothChanged) => "conflict",
        Before::Upload { .. } if sync.conflict => "conflict",
        Before::Upload { .. } => "local_changes",
        Before::Restore(_) | Before::OtherPlatform => "cloud_newer",
        Before::Nothing(_) if info.cloud.is_none() => "empty",
        Before::Nothing(_) => "synced",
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
        message,
        ..base
    }
}

#[cfg(test)]
mod tests;
