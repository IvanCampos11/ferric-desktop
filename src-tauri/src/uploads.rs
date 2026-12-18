//! Uploading a game version from this computer (admins only, API §4).
//!
//! 1. Scan the folder and build the version's manifest exactly the way the
//!    server indexes folders (same walk order, chunking and packing), so
//!    identical files produce identical chunk and pack hashes.
//! 2. Send the manifest. The server answers with the blobs (chunks and packs,
//!    named by SHA-256) it doesn't have yet in the library's storage.
//! 3. Send only those, then finish. Re-uploading something the server already
//!    has sends nothing; a patch sends only what changed.
//!
//! Each upload is saved locally (`<data>/uploads/<key>.json` plus the
//! manifest in `<key>.manifest.json`), so after a crash or restart it resumes
//! by asking the server what's still missing. Resuming is refused if a file
//! changed since the manifest was built.
//!
//! Emits `uploads:progress` (`UploadProgress`) about twice a second,
//! `uploads:changed` when an upload is registered with the server,
//! `uploads:finished` (`UploadDone`) at the end, and `library:changed`.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::Semaphore, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{
        ApiClient, Manifest, ManifestFile, MissingBlob, NewGame, Pack, PackRef, StartUpload,
        UploadInfo, UploadLayout, UploadVersion,
    },
    error::{storage_backoff, Error, Result},
    fsutil, paths,
    state::AppState,
};

/// Blobs in flight at once (the API suggests 2–4).
const PARALLEL_BLOBS: usize = 3;
const MAX_NETWORK_RETRIES: u32 = 8;
const MAX_STORAGE_RETRIES: u32 = 6;
/// Server-written file at the top of a version folder; never part of a version.
const VERSION_FILE: &str = "ferric.version.toml";
/// A pack ends after a file whose path hash starts with this byte (1 in 256
/// files), so adding or removing a file reshapes only its own pack.
const PACK_BOUNDARY_BYTE: u8 = 0;
/// The id an upload has while its manifest is built, before the server
/// assigns one. Only one upload runs at a time.
pub const PREPARING: &str = "preparing";

// ---- Scanning ----

/// A file in the folder being uploaded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalFile {
    /// `/`-separated, relative to the uploaded folder.
    pub path: String,
    pub size: u64,
    pub executable: bool,
    /// Modification time in nanoseconds since the Unix epoch, to detect edits.
    pub mtime: u64,
}

/// Lists every regular file under `dir` in the server's walk order: depth
/// first, each directory's entries sorted by name bytes. Symlinks and a
/// top-level `ferric.version.toml` are skipped, as the server does.
pub fn scan(dir: &Path) -> Result<Vec<LocalFile>> {
    if !dir.is_dir() {
        return Err(Error::invalid("Choose a folder to upload."));
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files)?;
    Ok(files)
}

/// Lists only `paths` (relative to `dir`), in the server's walk order, for
/// uploading a single game file (and its companions) out of a bigger folder.
pub fn scan_only(dir: &Path, paths: &[String]) -> Result<Vec<LocalFile>> {
    let mut files = Vec::new();
    for path in paths {
        paths::safe_relative(path).map_err(|_| {
            Error::invalid(format!(
                "{path:?} has a name the server can't store (no \\, :, or reserved names)."
            ))
        })?;
        let md = fs::symlink_metadata(dir.join(path))
            .map_err(|_| Error::invalid(format!("{path} is missing.")))?;
        if !md.is_file() {
            return Err(Error::invalid(format!("{path} isn't a regular file.")));
        }
        files.push(LocalFile {
            path: path.clone(),
            size: md.len(),
            executable: is_executable(&md),
            mtime: mtime(&md),
        });
    }
    // Depth first, names compared as bytes: the same order `walk` produces.
    files.sort_by(|a, b| {
        a.path
            .split('/')
            .map(str::as_bytes)
            .cmp(b.path.split('/').map(str::as_bytes))
    });
    files.dedup_by(|a, b| a.path == b.path);
    Ok(files)
}

/// The files a console game image needs: the image itself plus whatever a
/// `.cue`, `.gdi` or `.m3u` playlist names (relative to the image's folder).
pub fn game_files(dir: &Path, file: &str) -> Vec<String> {
    let mut out = vec![file.to_string()];
    let mut i = 0;
    while i < out.len() && out.len() < 256 {
        let current = out[i].clone();
        i += 1;
        let ext = Path::new(&current)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "cue" | "gdi" | "m3u") {
            continue;
        }
        let Ok(text) = fs::read_to_string(dir.join(&current)) else {
            continue;
        };
        let base = Path::new(&current)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for name in referenced_files(&ext, &text) {
            let rel = if base.is_empty() {
                name
            } else {
                format!("{base}/{name}")
            };
            if !rel.split('/').any(|c| c == ".." || c.is_empty())
                && dir.join(&rel).is_file()
                && !out.contains(&rel)
            {
                out.push(rel);
            }
        }
    }
    out
}

/// File names a disc sheet or playlist refers to.
fn referenced_files(ext: &str, text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let name = match ext {
            // FILE "Track 01.bin" BINARY
            "cue" => {
                let Some(rest) = line
                    .strip_prefix("FILE ")
                    .or_else(|| line.strip_prefix("file "))
                else {
                    continue;
                };
                let rest = rest.trim();
                if let Some(quoted) = rest.strip_prefix('"') {
                    quoted.split('"').next().unwrap_or_default().to_string()
                } else {
                    rest.rsplit_once(' ').map_or(rest, |(n, _)| n).to_string()
                }
            }
            // 1 4 0 "Track 01.bin" 0  (or unquoted)
            "gdi" => {
                if let Some((_, quoted)) = line.split_once('"') {
                    quoted.split('"').next().unwrap_or_default().to_string()
                } else {
                    line.split_whitespace()
                        .nth(4)
                        .unwrap_or_default()
                        .to_string()
                }
            }
            // One file per line; `#` starts a comment.
            _ => {
                if line.starts_with('#') {
                    continue;
                }
                line.to_string()
            }
        };
        let name = name.replace('\\', "/");
        if !name.is_empty() && !name.starts_with('/') {
            names.push(name);
        }
    }
    names
}

/// A display title from a game image's file name: the stem without
/// `(region)` / `[tag]` parts.
pub fn title_from_file(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut title = String::new();
    let mut depth = 0i32;
    for c in stem.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => title.push(c),
            _ => {}
        }
    }
    let title = title.replace('_', " ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        stem
    } else {
        title
    }
}

/// A folder name for a title: no characters folder names can't hold.
pub fn folder_from_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_string()
}

/// Summarizes one game file picked on its own: its folder becomes the
/// source, but only the file (and its companions) is uploaded.
pub fn summarize_file(path: &Path) -> Result<ScanSummary> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::invalid("Choose a game file."))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::invalid("That file name isn't valid text."))?
        .to_string();
    let only = game_files(dir, &name);
    let files = scan_only(dir, &only)?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let title = title_from_file(&name);
    Ok(ScanSummary {
        dir: dir.display().to_string(),
        folder_name: folder_from_title(&title),
        file_count: files.len(),
        total_size: files.iter().map(|f| f.size).sum(),
        platform_guess: crate::emulators::system_for_extension(&ext)
            .unwrap_or("")
            .into(),
        launch_candidates: vec![name],
        only: files.into_iter().map(|f| f.path).collect(),
        title: Some(title),
    })
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<LocalFile>) -> Result<()> {
    let mut entries: Vec<(String, fs::DirEntry)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|n| {
            Error::invalid(format!(
                "{} has a file name that isn't valid text, so it can't be uploaded.",
                Path::new(rel).join(n).display()
            ))
        })?;
        entries.push((name, entry));
    }
    // Byte order, like the server's `sort_by_file_name` on Unix.
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    for (name, entry) in entries {
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        // `file_type` doesn't follow symlinks.
        let ft = entry.file_type()?;
        if ft.is_dir() {
            walk(&entry.path(), &path, out)?;
        } else if ft.is_file() {
            if path == VERSION_FILE {
                continue;
            }
            // The same rules downloads enforce, so the version can be installed.
            paths::safe_relative(&path).map_err(|_| {
                Error::invalid(format!(
                    "{path:?} has a name the server can't store (no \\, :, or reserved names)."
                ))
            })?;
            let md = entry.metadata()?;
            out.push(LocalFile {
                path,
                size: md.len(),
                executable: is_executable(&md),
                mtime: mtime(&md),
            });
        }
    }
    Ok(())
}

fn mtime(md: &fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64)
}

#[cfg(unix)]
fn is_executable(md: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

#[derive(Debug, Serialize)]
pub struct ScanSummary {
    pub dir: String,
    /// The folder's own name, a good default for a new game's folder.
    pub folder_name: String,
    pub file_count: usize,
    pub total_size: u64,
    /// `windows` if there are `.exe` files, else `linux`.
    pub platform_guess: String,
    /// Likely launch programs, most likely first.
    pub launch_candidates: Vec<String>,
    /// When a single game file was picked: the only files to upload.
    pub only: Vec<String>,
    /// A title guessed from a picked game file's name.
    pub title: Option<String>,
}

pub fn summarize(dir: &Path, files: &[LocalFile]) -> ScanSummary {
    let is_exe = |p: &str| p.to_ascii_lowercase().ends_with(".exe");
    let windows = files.iter().any(|f| is_exe(&f.path));
    // Skip installers and redistributables; prefer shallow, big programs.
    let noise = [
        "redist",
        "unins",
        "setup",
        "vcredist",
        "directx",
        "dotnet",
        "crashhandler",
        "crashreport",
    ];
    let mut candidates: Vec<&LocalFile> = files
        .iter()
        .filter(|f| {
            let lower = f.path.to_ascii_lowercase();
            let program = if windows {
                is_exe(&f.path)
            } else {
                f.executable || lower.ends_with(".sh") || lower.ends_with(".x86_64")
            };
            program && !noise.iter().any(|n| lower.contains(n))
        })
        .collect();
    candidates.sort_by_key(|f| (f.path.matches('/').count(), std::cmp::Reverse(f.size)));
    // A folder of console game images (no programs): offer the biggest image
    // as the launch file and guess the system from its extension.
    let ext_of = |p: &str| {
        Path::new(p)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mut roms: Vec<&LocalFile> = files
        .iter()
        .filter(|f| crate::emulators::is_rom_extension(&ext_of(&f.path)))
        .collect();
    roms.sort_by_key(|f| std::cmp::Reverse(f.size));
    let rom_system = if candidates.is_empty() {
        roms.iter()
            .find_map(|f| crate::emulators::system_for_extension(&ext_of(&f.path)))
    } else {
        None
    };
    if candidates.is_empty() {
        candidates = roms;
    }
    ScanSummary {
        dir: dir.display().to_string(),
        folder_name: dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        file_count: files.len(),
        total_size: files.iter().map(|f| f.size).sum(),
        platform_guess: rom_system
            .unwrap_or(if windows { "windows" } else { "linux" })
            .into(),
        launch_candidates: candidates
            .into_iter()
            .take(20)
            .map(|f| f.path.clone())
            .collect(),
        only: Vec::new(),
        title: None,
    }
}

// ---- Building the manifest ----

fn changed(path: &str) -> Error {
    Error::invalid(format!(
        "{path} changed or disappeared while uploading. Cancel the upload and start again."
    ))
}

/// Hashes every file into a format 2 manifest, the way the server's
/// `library::manifest::generate` does. Adds the bytes read to `progress`.
fn generate(
    dir: &Path,
    files: &[LocalFile],
    layout: UploadLayout,
    progress: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<Manifest> {
    let mut out = Vec::with_capacity(files.len());
    let mut packer = Packer::new(layout.pack_size);
    let mut buffer = vec![0u8; 1 << 20];
    for (index, f) in files.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let path = dir.join(&f.path);
        let (chunks, pack) = if f.size > 0 && f.size < layout.pack_threshold {
            let bytes = fs::read(&path).map_err(|_| changed(&f.path))?;
            if bytes.len() as u64 != f.size {
                return Err(changed(&f.path));
            }
            progress.fetch_add(f.size, Ordering::Relaxed);
            (Vec::new(), Some(packer.add(index, &f.path, &bytes)))
        } else {
            let chunks = hash_chunks(
                &path,
                f.size,
                layout.chunk_size,
                &mut buffer,
                progress,
                cancel,
            )
            .map_err(|e| match e {
                Error::Cancelled => Error::Cancelled,
                _ => changed(&f.path),
            })?;
            (chunks, None)
        };
        out.push(ManifestFile {
            path: f.path.clone(),
            size: f.size,
            executable: f.executable,
            chunks,
            pack,
        });
    }
    Ok(Manifest {
        format: 2,
        chunk_size: layout.chunk_size,
        total_size: files.iter().map(|f| f.size).sum(),
        files: out,
        packs: packer.finish(),
    })
}

/// One SHA-256 per `chunk_size` piece; none for an empty file.
fn hash_chunks(
    path: &Path,
    size: u64,
    chunk_size: u64,
    buffer: &mut [u8],
    progress: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<Vec<String>> {
    let mut file = File::open(path)?;
    let mut chunks = Vec::new();
    let mut total = 0u64;
    loop {
        let mut hasher = Sha256::new();
        let mut in_chunk = 0u64;
        while in_chunk < chunk_size {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let want = buffer.len().min((chunk_size - in_chunk) as usize);
            let read = file.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            in_chunk += read as u64;
            progress.fetch_add(read as u64, Ordering::Relaxed);
        }
        if in_chunk == 0 {
            break;
        }
        total += in_chunk;
        chunks.push(hex::encode(hasher.finalize()));
        if in_chunk < chunk_size {
            break;
        }
    }
    if total != size {
        return Err(Error::Transient("size changed".into()));
    }
    Ok(chunks)
}

/// Groups small files into packs in walk order (mirrors the server).
struct Packer {
    max_size: u64,
    done: Vec<Pack>,
    open: Option<(Sha256, Pack)>,
}

impl Packer {
    fn new(max_size: u64) -> Self {
        Self {
            max_size,
            done: Vec::new(),
            open: None,
        }
    }

    fn add(&mut self, file_index: usize, path: &str, bytes: &[u8]) -> PackRef {
        let len = bytes.len() as u64;
        if self
            .open
            .as_ref()
            .is_some_and(|(_, pack)| pack.size + len > self.max_size)
        {
            self.close();
        }
        let index = self.done.len();
        let (hasher, pack) = self.open.get_or_insert_with(|| {
            (
                Sha256::new(),
                Pack {
                    size: 0,
                    sha256: String::new(),
                    files: Vec::new(),
                },
            )
        });
        let packed = PackRef {
            index,
            offset: pack.size,
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        hasher.update(bytes);
        pack.size += len;
        pack.files.push(file_index);
        if Sha256::digest(path.as_bytes())[0] == PACK_BOUNDARY_BYTE {
            self.close();
        }
        packed
    }

    fn close(&mut self) {
        if let Some((hasher, mut pack)) = self.open.take() {
            pack.sha256 = hex::encode(hasher.finalize());
            self.done.push(pack);
        }
    }

    fn finish(mut self) -> Vec<Pack> {
        self.close();
        self.done
    }
}

// ---- Blobs ----

/// Where a blob's bytes come from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Blob {
    Chunk { file: usize, index: usize },
    Pack(usize),
}

/// Every blob of the manifest, by hash.
fn blob_index(m: &Manifest) -> HashMap<String, Blob> {
    let mut blobs = HashMap::new();
    for (file, f) in m.files.iter().enumerate() {
        for (index, hash) in f.chunks.iter().enumerate() {
            blobs
                .entry(hash.clone())
                .or_insert(Blob::Chunk { file, index });
        }
    }
    for (p, pack) in m.packs.iter().enumerate() {
        blobs.entry(pack.sha256.clone()).or_insert(Blob::Pack(p));
    }
    blobs
}

/// Reads a blob's bytes from disk: a chunk is a slice of one file, a pack is
/// its files concatenated.
fn read_blob(dir: &Path, m: &Manifest, blob: Blob) -> io::Result<Vec<u8>> {
    match blob {
        Blob::Chunk { file, index } => {
            let f = &m.files[file];
            let offset = index as u64 * m.chunk_size;
            let len = m.chunk_size.min(f.size.saturating_sub(offset));
            let mut file = File::open(dir.join(&f.path))?;
            file.seek(SeekFrom::Start(offset))?;
            let mut data = vec![0; len as usize];
            file.read_exact(&mut data)?;
            Ok(data)
        }
        Blob::Pack(p) => {
            let pack = &m.packs[p];
            let mut data = Vec::with_capacity(pack.size as usize);
            for &i in &pack.files {
                let f = &m.files[i];
                let bytes = fs::read(dir.join(&f.path))?;
                if bytes.len() as u64 != f.size {
                    return Err(io::Error::other(format!("{} changed size", f.path)));
                }
                data.extend_from_slice(&bytes);
            }
            Ok(data)
        }
    }
}

fn blob_path(m: &Manifest, blob: Blob) -> &str {
    match blob {
        Blob::Chunk { file, .. } => &m.files[file].path,
        Blob::Pack(p) => m.packs[p]
            .files
            .first()
            .map_or("a small file", |&i| &m.files[i].path),
    }
}

// ---- Saved state ----

/// What we keep locally to resume an upload (small; listed often).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadRecord {
    pub id: String,
    pub server_url: String,
    pub source_dir: PathBuf,
    pub title: String,
    pub version_name: String,
    pub total_size: u64,
}

/// The manifest that was sent, and each file's modification time when it was
/// hashed, to refuse resuming after an edit.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sidecar {
    manifest: Manifest,
    mtimes: Vec<u64>,
}

fn record_key(id: &str) -> String {
    fsutil::sha256_hex(id.as_bytes())[..32].to_string()
}

fn uploads_dir(state: &AppState) -> PathBuf {
    state.paths.data.join("uploads")
}

fn record_path(state: &AppState, id: &str) -> PathBuf {
    uploads_dir(state).join(format!("{}.json", record_key(id)))
}

fn sidecar_path(state: &AppState, id: &str) -> PathBuf {
    uploads_dir(state).join(format!("{}.manifest.json", record_key(id)))
}

fn load_records(state: &AppState) -> Vec<UploadRecord> {
    let Ok(dir) = fs::read_dir(uploads_dir(state)) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.ends_with(".json") && !name.ends_with(".manifest.json")
        })
        // Records from the old part-based protocol don't parse and are ignored.
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect()
}

fn find_record(state: &AppState, id: &str) -> Option<UploadRecord> {
    serde_json::from_slice(&fs::read(record_path(state, id)).ok()?).ok()
}

fn remove_record(state: &AppState, id: &str) {
    let _ = fsutil::remove_file_if_exists(&record_path(state, id));
    let _ = fsutil::remove_file_if_exists(&sidecar_path(state, id));
}

/// Fails if any file changed size or modification time since it was hashed.
fn check_unchanged(dir: &Path, sidecar: &Sidecar) -> Result<()> {
    for (f, &mtime_then) in sidecar.manifest.files.iter().zip(&sidecar.mtimes) {
        let md = fs::metadata(dir.join(&f.path)).map_err(|_| resume_refused(&f.path))?;
        if md.len() != f.size || mtime(&md) != mtime_then {
            return Err(resume_refused(&f.path));
        }
    }
    Ok(())
}

fn resume_refused(path: &str) -> Error {
    Error::invalid(format!(
        "{path} changed or disappeared since the upload started, so it can't be resumed. Cancel it and start again."
    ))
}

// ---- Running uploads ----

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UploadPhase {
    /// Reading and hashing the files to build the manifest.
    Hashing,
    /// Checking files are unchanged / asking the server what it's missing.
    Checking,
    Uploading,
    Finishing,
}

struct Active {
    /// `PREPARING` until the server assigns the real id.
    id: Mutex<String>,
    title: String,
    version_name: String,
    source_dir: PathBuf,
    cancel: CancellationToken,
    phase: Mutex<UploadPhase>,
    /// Bytes hashed (while hashing) or sent (while uploading).
    done: AtomicU64,
    /// What `done` counts towards in the current phase.
    total: AtomicU64,
    bytes_per_sec: AtomicU64,
}

impl Active {
    fn new(
        id: &str,
        title: &str,
        version_name: &str,
        source_dir: &Path,
        phase: UploadPhase,
    ) -> Self {
        Self {
            id: Mutex::new(id.to_string()),
            title: title.to_string(),
            version_name: version_name.to_string(),
            source_dir: source_dir.to_path_buf(),
            cancel: CancellationToken::new(),
            phase: Mutex::new(phase),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            bytes_per_sec: AtomicU64::new(0),
        }
    }

    fn set_phase(&self, phase: UploadPhase, total: u64) {
        *self.phase.lock() = phase;
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        self.bytes_per_sec.store(0, Ordering::Relaxed);
    }

    fn progress(&self) -> UploadProgress {
        UploadProgress {
            id: self.id.lock().clone(),
            phase: *self.phase.lock(),
            sent_bytes: self.done.load(Ordering::Relaxed),
            total_bytes: self.total.load(Ordering::Relaxed),
            bytes_per_sec: self.bytes_per_sec.load(Ordering::Relaxed),
        }
    }
}

/// Uploads running in this app, keyed by upload id (or `PREPARING`).
#[derive(Default)]
pub struct Uploads(Mutex<HashMap<String, Arc<Active>>>);

#[derive(Debug, Clone, Serialize)]
pub struct UploadProgress {
    pub id: String,
    pub phase: UploadPhase,
    pub sent_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadDone {
    pub id: String,
    pub title: String,
    pub version_name: String,
    pub ok: bool,
    /// Paused or cancelled by the user.
    pub paused: bool,
    pub error: Option<String>,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
}

impl Uploads {
    fn progress(&self, id: &str) -> Option<UploadProgress> {
        let a = self.0.lock().get(id)?.clone();
        Some(a.progress())
    }

    pub fn pause(&self, id: &str) -> bool {
        self.0.lock().get(id).map(|a| a.cancel.cancel()).is_some()
    }

    pub fn pause_all(&self) {
        for a in self.0.lock().values() {
            a.cancel.cancel();
        }
    }
}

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
fn check_folder_name(what: &str, name: &str) -> Result<()> {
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
fn check_command(what: &str, command: &str, files: &HashSet<&str>) -> Result<()> {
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

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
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
async fn prepare(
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

/// Runs an upload task, then reports how it ended.
fn spawn(
    app: &AppHandle,
    active: Arc<Active>,
    task: impl std::future::Future<Output = Result<crate::api::UploadFinished>> + Send + 'static,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let emitter = tauri::async_runtime::spawn(emit_progress(app.clone(), active.clone()));
        let result = task.await;
        emitter.abort();
        let id = active.id.lock().clone();
        state.uploads.0.lock().remove(&id);

        let paused = matches!(result, Err(Error::Cancelled));
        if let Err(e) = &result {
            if !paused {
                log::error!("upload {id} failed: {e}");
            }
            // Gone from the server (expired or cancelled elsewhere): forget it.
            if e.is_api("not_found") {
                remove_record(&state, &id);
            }
            if matches!(e, Error::Unauthorized) {
                state.forget_session();
                let _ = app.emit("session:expired", ());
            }
        }
        let (ok, error, game_id, version_id) = match result {
            Ok(f) => (true, None, Some(f.game_id), Some(f.version_id)),
            Err(e) => (false, (!paused).then(|| e.to_string()), None, None),
        };
        let what = format!("{} {}", active.title, active.version_name);
        match (&error, ok) {
            (_, true) => crate::notify::send(
                &app,
                "Upload finished",
                &format!("{what} is ready to download."),
            ),
            (Some(e), false) => crate::notify::send(&app, "Upload failed", &format!("{what}: {e}")),
            (None, false) => {}
        }
        let _ = app.emit(
            "uploads:finished",
            UploadDone {
                id,
                title: active.title.clone(),
                version_name: active.version_name.clone(),
                ok,
                paused,
                error,
                game_id,
                version_id,
            },
        );
        let _ = app.emit("library:changed", ());
    });
}

/// Sends the blobs the server is missing, then finishes.
async fn run(
    state: &AppState,
    api: &ApiClient,
    record: &UploadRecord,
    manifest: Arc<Manifest>,
    active: &Arc<Active>,
    mut first: Option<UploadInfo>,
) -> Result<crate::api::UploadFinished> {
    let blobs = Arc::new(blob_index(&manifest));
    // A 409 on finish means blobs are missing: send them and try once more.
    for attempt in 0..2 {
        active.set_phase(UploadPhase::Checking, 0);
        let info = match first.take() {
            Some(i) => i,
            None => api.upload(&record.id).await?,
        };
        let total = info.missing.iter().map(|b| b.size).sum();
        active.set_phase(UploadPhase::Uploading, total);
        send_blobs(
            api,
            &record.id,
            &record.source_dir,
            &manifest,
            &blobs,
            info.missing,
            active,
        )
        .await?;

        active.set_phase(UploadPhase::Finishing, 0);
        match api.upload_finish(&record.id).await {
            Ok(done) => {
                remove_record(state, &record.id);
                return Ok(done);
            }
            Err(e) if e.is_api("conflict") && attempt == 0 => {
                log::warn!(
                    "finishing upload {} said blobs are missing; resending",
                    record.id
                );
            }
            Err(e) if e.is_api("conflict") => {
                return Err(Error::invalid(
                    "The server still reports missing files after resending them. Try again later.",
                ))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns on its last attempt")
}

async fn send_blobs(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    manifest: &Arc<Manifest>,
    blobs: &Arc<HashMap<String, Blob>>,
    missing: Vec<MissingBlob>,
    active: &Arc<Active>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(PARALLEL_BLOBS));
    let stop = active.cancel.child_token();
    let mut set = JoinSet::new();
    let mut first_err: Option<Error> = None;

    for m in missing {
        let Some(&blob) = blobs.get(&m.hash) else {
            stop.cancel();
            first_err = Some(Error::invalid(
                "The server asked for data that isn't part of this upload. Cancel it and start again.",
            ));
            break;
        };
        let permit = tokio::select! {
            p = slots.clone().acquire_owned() => p.expect("never closed"),
            _ = stop.cancelled() => break,
        };
        let (api, id, dir, manifest, active, task_stop) = (
            api.clone(),
            id.to_string(),
            dir.to_path_buf(),
            manifest.clone(),
            active.clone(),
            stop.clone(),
        );
        set.spawn(async move {
            let _permit = permit;
            send_blob(
                &api, &id, &dir, &manifest, blob, &m.hash, &active, &task_stop,
            )
            .await
        });
        while let Some(r) = set.try_join_next() {
            if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
                stop.cancel();
                first_err.get_or_insert(e);
            }
        }
    }
    while let Some(r) = set.join_next().await {
        if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
            stop.cancel();
            if first_err
                .as_ref()
                .is_none_or(|f| matches!(f, Error::Cancelled))
            {
                first_err = Some(e);
            }
        }
    }
    if active.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    first_err.map_or(Ok(()), Err)
}

/// Reads one blob, checks it still has its hash, and sends it, with retries.
#[allow(clippy::too_many_arguments)]
async fn send_blob(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    manifest: &Arc<Manifest>,
    blob: Blob,
    hash: &str,
    active: &Active,
    stop: &CancellationToken,
) -> Result<()> {
    let mut network_failures = 0;
    let mut storage_failures = 0;
    let mut rejected = 0;
    let sleep = |delay| async move {
        tokio::select! {
            _ = tokio::time::sleep(delay) => Ok(()),
            _ = stop.cancelled() => Err(Error::Cancelled),
        }
    };
    loop {
        let data = {
            let (dir, manifest, hash) = (dir.to_path_buf(), manifest.clone(), hash.to_string());
            blocking(move || {
                let path = blob_path(&manifest, blob);
                let data = read_blob(&dir, &manifest, blob).map_err(|_| changed(path))?;
                if fsutil::sha256_hex(&data) != hash {
                    return Err(changed(path));
                }
                Ok(data)
            })
            .await?
        };
        let len = data.len() as u64;
        let result = tokio::select! {
            r = api.upload_blob(id, hash, data) => r,
            _ = stop.cancelled() => return Err(Error::Cancelled),
        };
        match result {
            Ok(()) => {
                active.done.fetch_add(len, Ordering::Relaxed);
                return Ok(());
            }
            // The server got different bytes than the hash says: read and send again.
            Err(e) if e.is_api("bad_request") && rejected < 2 => {
                rejected += 1;
                log::warn!("blob {hash} rejected ({e}); resending");
            }
            Err(e) if e.is_api("bad_request") => {
                return Err(Error::invalid(format!(
                    "The server keeps rejecting {} ({e}). A file may be changing while it uploads.",
                    blob_path(manifest, blob)
                )))
            }
            Err(e) if e.is_storage_unavailable() && storage_failures < MAX_STORAGE_RETRIES => {
                storage_failures += 1;
                let delay = storage_backoff(storage_failures);
                log::warn!("server storage unavailable; retrying blob {hash} in {delay:?}");
                sleep(delay).await?;
            }
            Err(e) if e.is_retryable() && network_failures < MAX_NETWORK_RETRIES => {
                network_failures += 1;
                let delay = Duration::from_secs((1 << network_failures).min(16));
                log::warn!("blob {hash} failed ({e}); retrying in {delay:?}");
                sleep(delay).await?;
            }
            Err(e) => return Err(e),
        }
    }
}

async fn emit_progress(app: AppHandle, active: Arc<Active>) {
    let mut last = (Instant::now(), 0u64, *active.phase.lock());
    let mut speed = 0f64;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let done = active.done.load(Ordering::Relaxed);
        let phase = *active.phase.lock();
        let now = Instant::now();
        if phase != last.2 || done < last.1 {
            speed = 0.0;
            last = (now, done, phase);
        }
        // Blobs complete in steps of up to 64 MiB; smooth heavily.
        let instant = done.saturating_sub(last.1) as f64
            / now.duration_since(last.0).as_secs_f64().max(0.001);
        speed = if speed == 0.0 {
            instant
        } else {
            speed * 0.9 + instant * 0.1
        };
        active.bytes_per_sec.store(speed as u64, Ordering::Relaxed);
        last = (now, done, phase);
        let _ = app.emit("uploads:progress", active.progress());
    }
}

// ---- Listing ----

#[derive(Debug, Serialize)]
pub struct UploadView {
    pub info: UploadInfo,
    pub title: Option<String>,
    /// Saved on this computer, so it can be resumed here.
    pub resumable: bool,
    pub source_dir: Option<String>,
    pub progress: Option<UploadProgress>,
}

/// Unfinished uploads on the server, with what this computer knows about
/// them, plus one still being prepared here. Local records the server no
/// longer has (expired) are deleted.
pub async fn list(state: &AppState) -> Result<Vec<UploadView>> {
    let api = state.api()?;
    let server = api.server().to_string();
    let remote = api.uploads().await?;
    let records = load_records(state);
    let ids: HashSet<&str> = remote.iter().map(|u| u.id.as_str()).collect();
    for r in records
        .iter()
        .filter(|r| r.server_url == server && !ids.contains(r.id.as_str()))
    {
        if !state.uploads.0.lock().contains_key(&r.id) {
            remove_record(state, &r.id);
        }
    }
    let mut views = Vec::new();
    if let Some(a) = state.uploads.0.lock().get(PREPARING).cloned() {
        views.push(UploadView {
            info: UploadInfo {
                id: PREPARING.into(),
                game_id: None,
                library_id: None,
                game_folder: None,
                version_name: Some(a.version_name.clone()),
                storage: None,
                total_size: a.total.load(Ordering::Relaxed),
                file_count: 0,
                blob_count: 0,
                missing: Vec::new(),
                missing_bytes: 0,
                created_at: None,
                expires_at: None,
            },
            title: Some(a.title.clone()),
            resumable: false,
            source_dir: Some(a.source_dir.display().to_string()),
            progress: Some(a.progress()),
        });
    }
    views.extend(remote.into_iter().map(|mut info| {
        let record = records.iter().find(|r| r.id == info.id);
        // The list only needs the count and bytes, not every hash.
        info.missing = Vec::new();
        UploadView {
            title: record.map(|r| r.title.clone()).or(info.game_folder.clone()),
            resumable: record.is_some(),
            source_dir: record.map(|r| r.source_dir.display().to_string()),
            progress: state.uploads.progress(&info.id),
            info,
        }
    }));
    Ok(views)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    fn layout(chunk_size: u64, pack_threshold: u64, pack_size: u64) -> UploadLayout {
        UploadLayout {
            chunk_size,
            pack_threshold,
            pack_size,
        }
    }

    fn build(dir: &Path, l: UploadLayout) -> Manifest {
        let files = scan(dir).unwrap();
        generate(
            dir,
            &files,
            l,
            &AtomicU64::new(0),
            &CancellationToken::new(),
        )
        .unwrap()
    }

    fn f(path: &str, size: u64) -> LocalFile {
        LocalFile {
            path: path.into(),
            size,
            executable: false,
            mtime: 0,
        }
    }

    #[test]
    fn picks_a_game_file_and_its_companions() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::write(
            d.join("Game (Disc 1).cue"),
            "FILE \"Game (Disc 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n",
        )
        .unwrap();
        fs::write(d.join("Game (Disc 1).bin"), b"disc1").unwrap();
        fs::write(
            d.join("Game (Disc 2).cue"),
            "FILE \"Game (Disc 2).bin\" BINARY\n",
        )
        .unwrap();
        fs::write(d.join("Game (Disc 2).bin"), b"disc2").unwrap();
        fs::write(
            d.join("Game.m3u"),
            "# discs\nGame (Disc 1).cue\nGame (Disc 2).cue\n",
        )
        .unwrap();
        fs::write(d.join("Other.iso"), b"other").unwrap();
        assert_eq!(game_files(d, "Other.iso"), vec!["Other.iso"]);
        let m3u = game_files(d, "Game.m3u");
        assert_eq!(m3u.len(), 5);
        assert!(!m3u.contains(&"Other.iso".to_string()));
        // Listed in the same order a folder walk would give.
        let only = scan_only(d, &m3u).unwrap();
        let walked: Vec<String> = scan(d)
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .filter(|p| m3u.contains(p))
            .collect();
        assert_eq!(
            only.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
            walked
        );
        let s = summarize_file(&d.join("Game (Disc 1).cue")).unwrap();
        assert_eq!(s.only.len(), 2);
        assert_eq!(s.title.as_deref(), Some("Game"));
        // .cue could be several systems: the user picks.
        assert_eq!(s.platform_guess, "");
    }

    #[test]
    fn titles_from_file_names() {
        assert_eq!(title_from_file("Some Game (USA) [!].iso"), "Some Game");
        assert_eq!(title_from_file("my_game_v1.nsp"), "my game v1");
        assert_eq!(folder_from_title("A: B?"), "A B");
    }

    #[test]
    fn walks_in_the_servers_order() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/b")).unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        for p in ["a.txt", "a/b/x", "a/z", "B", "sub/ferric.version.toml"] {
            fs::write(dir.path().join(p), p).unwrap();
        }
        fs::write(dir.path().join(VERSION_FILE), b"skip me").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.txt", dir.path().join("link")).unwrap();

        let names: Vec<String> = scan(dir.path())
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect();
        // Depth first with each folder's entries in byte order: "B" < "a" <
        // "a.txt", and folder "a" is walked before the file "a.txt" (a plain
        // sort of full paths would put "a.txt" before "a/b/x").
        assert_eq!(
            names,
            ["B", "a/b/x", "a/z", "a.txt", "sub/ferric.version.toml"],
            "symlinks and the top-level version file are skipped"
        );
    }

    /// Rebuild every packed file from its pack bytes, checking all hashes
    /// (the server's own test).
    fn check_packs(dir: &Path, m: &Manifest) {
        for (index, pack) in m.packs.iter().enumerate() {
            let mut bytes = Vec::new();
            for &member in &pack.files {
                let file = &m.files[member];
                let packed = file.pack.as_ref().unwrap();
                assert_eq!(packed.index, index);
                assert_eq!(packed.offset, bytes.len() as u64);
                let content = fs::read(dir.join(&file.path)).unwrap();
                assert_eq!(packed.sha256, sha(&content));
                bytes.extend(content);
            }
            assert_eq!(pack.size, bytes.len() as u64);
            assert_eq!(pack.sha256, sha(&bytes));
        }
    }

    #[test]
    fn builds_manifests_like_the_server() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("data")).unwrap();
        fs::write(dir.path().join("big.bin"), b"0123456789").unwrap();
        fs::write(dir.path().join("data/a.txt"), b"aa").unwrap();
        fs::write(dir.path().join("data/b.txt"), b"bbb").unwrap();
        fs::write(dir.path().join("data/c.txt"), b"cccc").unwrap();
        fs::write(dir.path().join("empty"), b"").unwrap();

        let m = build(dir.path(), layout(4, 5, 5));
        assert_eq!(m.format, 2);
        assert_eq!(m.total_size, 19);
        check_packs(dir.path(), &m);
        let by_path = |p: &str| m.files.iter().find(|f| f.path == p).unwrap();
        assert_eq!(
            by_path("big.bin").chunks,
            [sha(b"0123"), sha(b"4567"), sha(b"89")]
        );
        assert!(by_path("empty").pack.is_none() && by_path("empty").chunks.is_empty());
        for p in ["data/a.txt", "data/b.txt", "data/c.txt"] {
            assert!(
                by_path(p).chunks.is_empty() && by_path(p).pack.is_some(),
                "{p}"
            );
        }
        assert!(m.packs.len() >= 2 && m.packs.iter().all(|p| p.size <= 5));

        // Without packing everything is chunked, like a format 1 manifest.
        let chunked = build(dir.path(), layout(4, 0, 0));
        assert!(chunked.packs.is_empty() && chunked.files.iter().all(|f| f.pack.is_none()));
    }

    #[test]
    fn pack_boundaries_depend_on_paths() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            fs::write(dir.path().join(format!("f{i:04}")), format!("file {i}")).unwrap();
        }
        let m = build(dir.path(), layout(4, 1024, 1 << 20));
        check_packs(dir.path(), &m);
        assert!(m.packs.len() > 2, "boundaries should split 2000 files");
        for pack in &m.packs[..m.packs.len() - 1] {
            let last = &m.files[*pack.files.last().unwrap()].path;
            assert_eq!(Sha256::digest(last.as_bytes())[0], PACK_BOUNDARY_BYTE);
        }
    }

    #[test]
    fn reads_every_blob_back() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big"), b"abcdefghij").unwrap();
        fs::write(dir.path().join("s1"), b"xy").unwrap();
        fs::write(dir.path().join("s2"), b"z").unwrap();
        let m = build(dir.path(), layout(4, 3, 16));
        let blobs = blob_index(&m);
        assert_eq!(blobs.len(), 3 + m.packs.len());
        for (hash, &blob) in &blobs {
            assert_eq!(
                &sha(&read_blob(dir.path(), &m, blob).unwrap()),
                hash,
                "{blob:?}"
            );
        }
        // Identical chunks are one blob.
        fs::write(dir.path().join("big"), b"abcdabcd").unwrap();
        let m = build(dir.path(), layout(4, 3, 16));
        assert_eq!(blob_index(&m).len(), 1 + m.packs.len());
    }

    #[test]
    fn detects_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"one").unwrap();
        let files = scan(dir.path()).unwrap();
        let sidecar = Sidecar {
            manifest: build(dir.path(), layout(4, 0, 0)),
            mtimes: files.iter().map(|f| f.mtime).collect(),
        };
        assert!(check_unchanged(dir.path(), &sidecar).is_ok());
        fs::write(dir.path().join("a"), b"three").unwrap();
        assert!(check_unchanged(dir.path(), &sidecar).is_err());
    }

    #[test]
    fn validates_names_and_commands() {
        assert!(check_folder_name("x", "1.4.0.0-linux").is_ok());
        for bad in ["", ".hidden", "a/b", "a\\b", " pad"] {
            assert!(check_folder_name("x", bad).is_err(), "{bad:?}");
        }
        let files: HashSet<&str> = ["bin/Game.exe"].into_iter().collect();
        assert!(check_command("launch", "bin\\Game.exe -windowed", &files).is_ok());
        assert!(check_command("launch", "Game.exe", &files).is_err());
        let files: HashSet<&str> = ["My Game/My Game.exe"].into_iter().collect();
        assert!(check_command("launch", "My Game\\My Game.exe -w", &files).is_ok());
        assert!(check_command("launch", "\"My Game/My Game.exe\"", &files).is_ok());
        assert!(check_command("launch", "\"My Game.exe", &files).is_err());
    }

    #[test]
    fn suggests_launch_programs() {
        let files = vec![
            f("Launcher.exe", 50),
            f("bin/Game.exe", 100),
            f("redist/vcredist_x64.exe", 9),
        ];
        let s = summarize(Path::new("/x/Celeste"), &files);
        assert_eq!(s.platform_guess, "windows");
        assert_eq!(s.folder_name, "Celeste");
        assert_eq!(s.launch_candidates, ["Launcher.exe", "bin/Game.exe"]);
    }

    /// Compares our manifest with the server's for a folder, value for value:
    /// `FERRIC_BIN=/path/to/ferric [FERRIC_DIR=folder] cargo test
    /// matches_server_manifest -- --ignored --nocapture`. Without
    /// `FERRIC_DIR` it builds a tricky folder of its own.
    #[test]
    #[ignore]
    fn matches_server_manifest() {
        let bin = std::env::var("FERRIC_BIN").expect("set FERRIC_BIN to the server binary");
        let tmp = tempfile::tempdir().unwrap();
        let dir = match std::env::var("FERRIC_DIR") {
            Ok(d) => PathBuf::from(d),
            Err(_) => {
                let d = tmp.path();
                for sub in ["a/b", "a b", "A", "z/deep/er", "Ünïcode"] {
                    fs::create_dir_all(d.join(sub)).unwrap();
                }
                let mut n = 0u64;
                let mut put = |p: &str, size: usize| {
                    n += 1;
                    let data: Vec<u8> = (0..size).map(|i| (i as u64 * 31 + n) as u8).collect();
                    fs::write(d.join(p), data).unwrap();
                };
                put("a.txt", 10);
                put("a/b/x", 5000);
                put("a b/space.dat", 3);
                put("A/upper", 1);
                put("Ünïcode/ok", 77);
                put("empty", 0);
                put("big.bin", (1 << 20) + 5); // just over the pack threshold
                put("huge.bin", (70 << 20) + 3); // two chunks
                for i in 0..3000 {
                    put(&format!("z/deep/er/f{i:05}.json"), 100 + i % 900);
                }
                fs::write(d.join(VERSION_FILE), b"name = 'x'").unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink("a.txt", d.join("link")).unwrap();
                d.to_path_buf()
            }
        };
        let out = std::process::Command::new(&bin)
            .arg("manifest")
            .arg(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        // The server may log (e.g. "skipping symlink") before the JSON.
        let stdout = String::from_utf8_lossy(&out.stdout);
        let json = &stdout[stdout.find("\n{").map_or(0, |i| i + 1)..];
        let theirs: serde_json::Value = serde_json::from_str(json).unwrap();
        let ours = build(&dir, layout(64 << 20, 1 << 20, 16 << 20));
        let ours = serde_json::to_value(&ours).unwrap();
        let theirs = theirs.get("manifest").cloned().unwrap_or(theirs);
        if ours != theirs {
            let (o, t) = (&ours["files"], &theirs["files"]);
            for i in 0..o.as_array().unwrap().len().max(t.as_array().unwrap().len()) {
                if o[i] != t[i] {
                    panic!(
                        "first difference at file {i}:\nours:   {}\ntheirs: {}",
                        o[i], t[i]
                    );
                }
            }
            panic!("files match but packs differ");
        }
        println!(
            "manifests match: {} files, {} packs",
            ours["files"].as_array().unwrap().len(),
            ours["packs"].as_array().unwrap().len()
        );
    }

    /// Stores every PUT blob and rejects the first attempt at one with 400.
    struct BlobServer {
        blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        reject_once: Arc<Mutex<Option<String>>>,
    }

    impl wiremock::Respond for BlobServer {
        fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
            let hash = req.url.path().rsplit('/').next().unwrap().to_string();
            if sha(&req.body) != hash {
                return wiremock::ResponseTemplate::new(400);
            }
            if self.reject_once.lock().take_if(|h| *h == hash).is_some() {
                return wiremock::ResponseTemplate::new(400).set_body_json(
                    serde_json::json!({ "error": "bad_request", "message": "hash mismatch" }),
                );
            }
            self.blobs.lock().insert(hash, req.body.clone());
            wiremock::ResponseTemplate::new(204)
        }
    }

    #[tokio::test]
    async fn sends_only_missing_blobs_and_retries_rejected_ones() {
        use wiremock::{
            matchers::{method, path_regex},
            Mock, MockServer,
        };
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("b")).unwrap();
        fs::write(dir.path().join("a"), b"0123456789").unwrap();
        fs::write(dir.path().join("b/c"), b"").unwrap();
        fs::write(dir.path().join("b/d"), b"small").unwrap();
        fs::write(dir.path().join("e"), b"tiny").unwrap();
        let m = Arc::new(build(dir.path(), layout(4, 8, 64)));
        let blobs = Arc::new(blob_index(&m));

        // The server already has the first chunk of "a".
        let have = m.files[0].chunks[0].clone();
        let missing: Vec<MissingBlob> = blobs
            .keys()
            .filter(|h| **h != have)
            .map(|h| MissingBlob {
                hash: h.clone(),
                size: 0,
            })
            .collect();
        let reject = missing[0].hash.clone();

        let server = MockServer::start().await;
        let stored = Arc::new(Mutex::new(HashMap::new()));
        Mock::given(method("PUT"))
            .and(path_regex(
                r"^/api/v1/client/uploads/upl_1/blobs/[0-9a-f]{64}$",
            ))
            .respond_with(BlobServer {
                blobs: stored.clone(),
                reject_once: Arc::new(Mutex::new(Some(reject))),
            })
            .mount(&server)
            .await;
        let api = ApiClient::new(
            &url::Url::parse(&format!("{}/", server.uri())).unwrap(),
            Some("t".into()),
        )
        .unwrap();
        let active = Arc::new(Active::new(
            "upl_1",
            "t",
            "v",
            dir.path(),
            UploadPhase::Uploading,
        ));

        let wanted: HashSet<String> = missing.iter().map(|b| b.hash.clone()).collect();
        send_blobs(&api, "upl_1", dir.path(), &m, &blobs, missing, &active)
            .await
            .unwrap();
        {
            let stored = stored.lock();
            assert_eq!(stored.keys().cloned().collect::<HashSet<_>>(), wanted);
            assert!(
                !stored.contains_key(&have),
                "blobs the server has aren't sent"
            );
            let sent: u64 = stored.values().map(|b| b.len() as u64).sum();
            assert_eq!(active.done.load(Ordering::Relaxed), sent);
        }

        // An unknown blob stops the upload instead of sending garbage.
        let unknown = vec![MissingBlob {
            hash: "0".repeat(64),
            size: 1,
        }];
        assert!(
            send_blobs(&api, "upl_1", dir.path(), &m, &blobs, unknown, &active)
                .await
                .is_err()
        );
    }
}
