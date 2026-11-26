//! Uploading a game version from this computer (admins only).
//!
//! The files are treated as one logical stream (all contents concatenated in
//! list order) cut into `part_size` parts. Part *n* may span several small
//! files or be a slice of one big file; we read just those ranges.
//!
//! Each upload is saved locally (`<data>/uploads/<id>.json`: source folder,
//! file list, sizes and modification times), so it can resume after a crash
//! or restart by sending only the parts the server doesn't have. If a file
//! changed since the upload started, resuming is refused: the server can only
//! check each part against the hash we send with it.
//!
//! Emits `uploads:progress` (`UploadProgress`) about twice a second,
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
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::Semaphore, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{ApiClient, NewGame, StartUpload, UploadFile, UploadInfo, UploadVersion},
    error::{Error, Result},
    fsutil, paths,
    state::AppState,
};

/// Parts in flight at once (the API suggests 2–4).
const PARALLEL_PARTS: usize = 3;
const MAX_NETWORK_RETRIES: u32 = 8;
/// Server-written file that must not be uploaded.
const VERSION_FILE: &str = "ferric.version.toml";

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

/// Lists every regular file under `dir`, sorted by path. Symlinks are skipped
/// (per the API), and so is a top-level `ferric.version.toml`.
pub fn scan(dir: &Path) -> Result<Vec<LocalFile>> {
    if !dir.is_dir() {
        return Err(Error::invalid("Choose a folder to upload."));
    }
    let mut files = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        for entry in fs::read_dir(dir.join(&rel))? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(|| {
                Error::invalid(format!(
                    "{} has a file name that isn't valid text, so it can't be uploaded.",
                    rel.join(entry.file_name()).display()
                ))
            })?;
            let rel_path = rel.join(name);
            // `file_type` doesn't follow symlinks.
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push(rel_path);
            } else if ft.is_file() {
                let path = rel_path
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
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
                files.push(LocalFile {
                    path,
                    size: md.len(),
                    executable: is_executable(&md),
                    mtime: mtime(&md),
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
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
    ScanSummary {
        dir: dir.display().to_string(),
        folder_name: dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        file_count: files.len(),
        total_size: files.iter().map(|f| f.size).sum(),
        platform_guess: if windows { "windows" } else { "linux" }.into(),
        launch_candidates: candidates
            .into_iter()
            .take(20)
            .map(|f| f.path.clone())
            .collect(),
    }
}

// ---- The logical stream ----

/// Where each file's bytes sit in the concatenated stream.
struct Layout {
    /// End offset (exclusive) of each file in the stream.
    ends: Vec<u64>,
    total: u64,
    part_size: u64,
}

impl Layout {
    fn new(files: &[LocalFile], part_size: u64) -> Self {
        let mut total = 0;
        let ends = files
            .iter()
            .map(|f| {
                total += f.size;
                total
            })
            .collect();
        Self {
            ends,
            total,
            part_size,
        }
    }

    fn part_count(&self) -> u64 {
        self.total.div_ceil(self.part_size)
    }

    fn part_range(&self, n: u64) -> (u64, u64) {
        let start = n * self.part_size;
        (start, (start + self.part_size).min(self.total))
    }

    /// The pieces of part `n`: (file index, offset in that file, length).
    fn pieces(&self, files: &[LocalFile], n: u64) -> Vec<(usize, u64, u64)> {
        let (start, end) = self.part_range(n);
        let mut out = Vec::new();
        // First file whose bytes reach past `start` (empty files are skipped).
        let mut i = self.ends.partition_point(|&e| e <= start);
        let mut pos = start;
        while pos < end && i < files.len() {
            let file_start = self.ends[i] - files[i].size;
            let len = self.ends[i].min(end) - pos;
            if len > 0 {
                out.push((i, pos - file_start, len));
            }
            pos += len;
            i += 1;
        }
        out
    }
}

/// Reads part `n` from disk.
fn read_part(dir: &Path, files: &[LocalFile], layout: &Layout, n: u64) -> io::Result<Vec<u8>> {
    let (start, end) = layout.part_range(n);
    let mut buf = vec![0u8; (end - start) as usize];
    let mut at = 0;
    for (i, offset, len) in layout.pieces(files, n) {
        let mut f = File::open(dir.join(&files[i].path))?;
        f.seek(SeekFrom::Start(offset))?;
        f.read_exact(&mut buf[at..at + len as usize])?;
        at += len as usize;
    }
    Ok(buf)
}

// ---- Saved state ----

/// What we keep locally to resume an upload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadRecord {
    pub id: String,
    pub server_url: String,
    pub source_dir: PathBuf,
    pub title: String,
    pub version_name: String,
    pub part_size: u64,
    pub files: Vec<LocalFile>,
}

fn record_path(state: &AppState, id: &str) -> PathBuf {
    let key = &fsutil::sha256_hex(id.as_bytes())[..32];
    state.paths.data.join("uploads").join(format!("{key}.json"))
}

fn load_records(state: &AppState) -> Vec<UploadRecord> {
    let Ok(dir) = fs::read_dir(state.paths.data.join("uploads")) else {
        return Vec::new();
    };
    dir.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
        .collect()
}

fn find_record(state: &AppState, id: &str) -> Option<UploadRecord> {
    let bytes = fs::read(record_path(state, id)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn remove_record(state: &AppState, id: &str) {
    let _ = fsutil::remove_file_if_exists(&record_path(state, id));
}

/// Fails if any file changed size or modification time since the scan.
fn check_unchanged(record: &UploadRecord) -> Result<()> {
    for f in &record.files {
        let md = fs::metadata(record.source_dir.join(&f.path)).map_err(|_| changed(&f.path))?;
        if md.len() != f.size || mtime(&md) != f.mtime {
            return Err(changed(&f.path));
        }
    }
    Ok(())
}

fn changed(path: &str) -> Error {
    Error::invalid(format!(
        "{path} changed or disappeared since the upload started, so it can't be resumed. Cancel it and start again."
    ))
}

// ---- Running uploads ----

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UploadPhase {
    Checking,
    Uploading,
    Finishing,
}

struct Active {
    cancel: CancellationToken,
    phase: Mutex<UploadPhase>,
    sent: AtomicU64,
    total: u64,
    bytes_per_sec: AtomicU64,
}

/// Uploads running in this app, keyed by upload id.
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
    /// Paused by the user (resumable).
    pub paused: bool,
    pub error: Option<String>,
    pub game_id: Option<String>,
    pub version_id: Option<String>,
}

impl Uploads {
    fn progress(&self, id: &str) -> Option<UploadProgress> {
        let a = self.0.lock().get(id)?.clone();
        let phase = *a.phase.lock();
        Some(UploadProgress {
            id: id.to_string(),
            phase,
            sent_bytes: a.sent.load(Ordering::Relaxed),
            total_bytes: a.total,
            bytes_per_sec: a.bytes_per_sec.load(Ordering::Relaxed),
        })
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

/// Validates, scans, registers the upload with the server, then sends it in
/// the background. Returns the new upload's id.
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
    if !matches!(version.platform.as_str(), "windows" | "linux" | "macos") {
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
        tokio::task::spawn_blocking(move || scan(&dir)).await??
    };
    if files.iter().all(|f| f.size == 0) {
        return Err(Error::invalid("That folder has no files to upload."));
    }
    let names: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    check_command("launch command", &version.launch, &names)?;
    if let Some(setup) = &version.setup {
        check_command("setup command", setup, &names)?;
    }

    let body = StartUpload {
        game_id,
        new_game: new_game.clone(),
        version: version.clone(),
        files: files
            .iter()
            .map(|f| UploadFile {
                path: f.path.clone(),
                size: f.size,
                executable: f.executable,
            })
            .collect(),
    };
    let info = api.upload_start(&body).await.map_err(|e| match e {
        Error::Api {
            status: 409,
            message,
            ..
        } => Error::invalid(format!(
            "{message}. The version may already exist, or another upload of it is running."
        )),
        e => e,
    })?;
    let local_total: u64 = files.iter().map(|f| f.size).sum();
    if info.total_size != local_total || info.part_size == 0 {
        let _ = api.upload_cancel(&info.id).await;
        return Err(Error::invalid(
            "The server disagreed about the upload's size. Try again.",
        ));
    }

    let title = new_game
        .and_then(|g| g.title.or(Some(g.folder)))
        .or(info.game_folder.clone())
        .unwrap_or_else(|| "Game".into());
    let record = UploadRecord {
        id: info.id.clone(),
        server_url: api.server().to_string(),
        source_dir,
        title,
        version_name: version.name,
        part_size: info.part_size,
        files,
    };
    fsutil::write_json_atomic(&record_path(&state, &record.id), &record)?;
    spawn(app, record, false);
    Ok(info.id)
}

/// Resumes an upload saved on this computer.
pub fn resume(app: &AppHandle, id: &str) -> Result<()> {
    let state = app.state::<AppState>();
    if state.uploads.0.lock().contains_key(id) {
        return Ok(());
    }
    if !state.uploads.0.lock().is_empty() {
        return Err(Error::invalid(
            "Another upload is running. Pause it or wait for it to finish.",
        ));
    }
    let record = find_record(&state, id).ok_or_else(|| {
        Error::invalid(
            "This upload was started on another computer, so it can only be cancelled here.",
        )
    })?;
    spawn(app, record, true);
    Ok(())
}

/// Cancels on the server and forgets it locally.
pub async fn cancel(app: &AppHandle, id: &str) -> Result<()> {
    let state = app.state::<AppState>();
    state.uploads.pause(id);
    match state.api()?.upload_cancel(id).await {
        Ok(()) => {}
        Err(e) if e.is_api("not_found") => {}
        Err(e) => return Err(e),
    }
    remove_record(&state, id);
    Ok(())
}

fn spawn(app: &AppHandle, record: UploadRecord, resuming: bool) {
    let state = app.state::<AppState>();
    let active = Arc::new(Active {
        cancel: CancellationToken::new(),
        phase: Mutex::new(UploadPhase::Checking),
        sent: AtomicU64::new(0),
        total: record.files.iter().map(|f| f.size).sum(),
        bytes_per_sec: AtomicU64::new(0),
    });
    state
        .uploads
        .0
        .lock()
        .insert(record.id.clone(), active.clone());
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let emitter = tauri::async_runtime::spawn(emit_progress(app.clone(), record.id.clone()));
        let result = run(&state, &record, &active, resuming).await;
        emitter.abort();
        state.uploads.0.lock().remove(&record.id);

        let paused = matches!(result, Err(Error::Cancelled));
        if let Err(e) = &result {
            if !paused {
                log::error!("upload {} failed: {e}", record.id);
            }
            // Gone from the server (expired or cancelled elsewhere): forget it.
            if e.is_api("not_found") {
                remove_record(&state, &record.id);
            }
            if matches!(e, Error::Unauthorized) {
                state.forget_session();
                let _ = app.emit("session:expired", ());
            }
        }
        let done = match result {
            Ok(f) => UploadDone {
                id: record.id.clone(),
                title: record.title.clone(),
                version_name: record.version_name.clone(),
                ok: true,
                paused: false,
                error: None,
                game_id: Some(f.game_id),
                version_id: Some(f.version_id),
            },
            Err(e) => UploadDone {
                id: record.id.clone(),
                title: record.title.clone(),
                version_name: record.version_name.clone(),
                ok: false,
                paused,
                error: (!paused).then(|| e.to_string()),
                game_id: None,
                version_id: None,
            },
        };
        let _ = app.emit("uploads:finished", done);
        let _ = app.emit("library:changed", ());
    });
}

async fn run(
    state: &AppState,
    record: &UploadRecord,
    active: &Arc<Active>,
    resuming: bool,
) -> Result<crate::api::UploadFinished> {
    let api = state.api()?;
    if api.server().as_str() != record.server_url {
        return Err(Error::invalid("This upload belongs to a different server."));
    }
    if resuming {
        let r = record.clone();
        tokio::task::spawn_blocking(move || check_unchanged(&r)).await??;
    }
    let layout = Arc::new(Layout::new(&record.files, record.part_size));
    let files = Arc::new(record.files.clone());

    // A 409 on finish means parts are missing: send them and try once more.
    for attempt in 0..2 {
        let info = api.upload(&record.id).await?;
        if info.part_count != layout.part_count() || info.total_size != layout.total {
            return Err(Error::invalid("The server's copy of this upload doesn't match the local files. Cancel it and start again."));
        }
        let have: HashSet<u64> = info.received_parts.iter().copied().collect();
        let missing: Vec<u64> = (0..layout.part_count())
            .filter(|n| !have.contains(n))
            .collect();
        let already: u64 = have
            .iter()
            .map(|&n| {
                let (s, e) = layout.part_range(n);
                e - s
            })
            .sum();
        active.sent.store(already, Ordering::Relaxed);
        *active.phase.lock() = UploadPhase::Uploading;

        send_parts(
            &api,
            &record.id,
            &record.source_dir,
            &files,
            &layout,
            missing,
            active,
        )
        .await?;

        *active.phase.lock() = UploadPhase::Finishing;
        match api.upload_finish(&record.id).await {
            Ok(done) => {
                remove_record(state, &record.id);
                return Ok(done);
            }
            Err(e) if e.is_api("conflict") && attempt == 0 => {
                log::warn!(
                    "finishing upload {} said parts are missing; resending",
                    record.id
                );
            }
            Err(Error::Api {
                status: 409,
                message,
                ..
            }) => {
                return Err(Error::invalid(format!(
                    "{message}. The version folder may have appeared on the server in the meantime."
                )))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns on its last attempt")
}

async fn send_parts(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    files: &Arc<Vec<LocalFile>>,
    layout: &Arc<Layout>,
    parts: Vec<u64>,
    active: &Arc<Active>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(PARALLEL_PARTS));
    let stop = active.cancel.child_token();
    let mut set = JoinSet::new();
    let mut first_err: Option<Error> = None;

    for n in parts {
        let permit = tokio::select! {
            p = slots.clone().acquire_owned() => p.expect("never closed"),
            _ = stop.cancelled() => break,
        };
        let (api, id, dir, files, layout, active, task_stop) = (
            api.clone(),
            id.to_string(),
            dir.to_path_buf(),
            files.clone(),
            layout.clone(),
            active.clone(),
            stop.clone(),
        );
        set.spawn(async move {
            let _permit = permit;
            send_part(&api, &id, &dir, &files, &layout, n, &task_stop).await?;
            let (s, e) = layout.part_range(n);
            active.sent.fetch_add(e - s, Ordering::Relaxed);
            Ok::<_, Error>(())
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

/// Reads, hashes and sends one part, with retries.
async fn send_part(
    api: &ApiClient,
    id: &str,
    dir: &Path,
    files: &Arc<Vec<LocalFile>>,
    layout: &Arc<Layout>,
    n: u64,
    stop: &CancellationToken,
) -> Result<()> {
    let mut network_failures = 0;
    let mut rejected = 0;
    loop {
        let (data, hash) = {
            let (dir, files, layout) = (dir.to_path_buf(), files.clone(), layout.clone());
            tokio::task::spawn_blocking(move || -> Result<_> {
                let data = read_part(&dir, &files, &layout, n).map_err(|e| {
                    Error::invalid(format!(
                        "Couldn't read the files to upload ({e}). Were they moved or changed?"
                    ))
                })?;
                let hash = fsutil::sha256_hex(&data);
                Ok((data, hash))
            })
            .await??
        };
        let result = tokio::select! {
            r = api.upload_part(id, n, &hash, data) => r,
            _ = stop.cancelled() => return Err(Error::Cancelled),
        };
        match result {
            Ok(()) => return Ok(()),
            // The server got different bytes than the hash says: read and send again.
            Err(e) if e.is_api("bad_request") && rejected < 2 => {
                rejected += 1;
                log::warn!("upload part {n} rejected ({e}); resending");
            }
            Err(e) if e.is_api("bad_request") => {
                return Err(Error::invalid(format!(
                    "The server keeps rejecting part {n} ({e}). A file may be changing while it uploads."
                )))
            }
            Err(e) if e.is_retryable() && network_failures < MAX_NETWORK_RETRIES => {
                network_failures += 1;
                let delay = Duration::from_secs((1 << network_failures).min(16));
                log::warn!("upload part {n} failed ({e}); retrying in {delay:?}");
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = stop.cancelled() => return Err(Error::Cancelled),
                }
            }
            Err(e) => return Err(e),
        }
    }
}

async fn emit_progress(app: AppHandle, id: String) {
    let state = app.state::<AppState>();
    let mut last = (Instant::now(), 0u64);
    let mut speed = 0f64;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Some(active) = state.uploads.0.lock().get(&id).cloned() else {
            return;
        };
        let sent = active.sent.load(Ordering::Relaxed);
        let now = Instant::now();
        // Parts complete in 16 MiB steps; smooth heavily.
        let instant = sent.saturating_sub(last.1) as f64
            / now.duration_since(last.0).as_secs_f64().max(0.001);
        speed = if speed == 0.0 {
            instant
        } else {
            speed * 0.9 + instant * 0.1
        };
        active.bytes_per_sec.store(speed as u64, Ordering::Relaxed);
        last = (now, sent);
        if let Some(p) = state.uploads.progress(&id) {
            let _ = app.emit("uploads:progress", p);
        }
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

/// Unfinished uploads on the server, with what this computer knows about them.
/// Local records the server no longer has (expired) are deleted.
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
    Ok(remote
        .into_iter()
        .map(|info| {
            let record = records.iter().find(|r| r.id == info.id);
            UploadView {
                title: record.map(|r| r.title.clone()).or(info.game_folder.clone()),
                resumable: record.is_some(),
                source_dir: record.map(|r| r.source_dir.display().to_string()),
                progress: state.uploads.progress(&info.id),
                info,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, size: u64) -> LocalFile {
        LocalFile {
            path: path.into(),
            size,
            executable: false,
            mtime: 0,
        }
    }

    #[test]
    fn parts_span_files() {
        // Stream: a(5) empty(0) b(3) c(10) = 18 bytes, parts of 4.
        let files = vec![f("a", 5), f("empty", 0), f("b", 3), f("c", 10)];
        let l = Layout::new(&files, 4);
        assert_eq!(l.part_count(), 5);
        assert_eq!(l.pieces(&files, 0), [(0, 0, 4)]);
        assert_eq!(
            l.pieces(&files, 1),
            [(0, 4, 1), (2, 0, 3)],
            "skips the empty file"
        );
        assert_eq!(l.pieces(&files, 2), [(3, 0, 4)]);
        assert_eq!(l.pieces(&files, 4), [(3, 8, 2)], "last part is shorter");
    }

    #[test]
    fn reads_parts_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("a.bin"), b"hello").unwrap();
        fs::write(dir.path().join("empty"), b"").unwrap();
        fs::write(dir.path().join("sub/b.bin"), b"world!").unwrap();
        fs::write(dir.path().join(VERSION_FILE), b"skip me").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.bin", dir.path().join("link")).unwrap();

        let files = scan(dir.path()).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            names,
            ["a.bin", "empty", "sub/b.bin"],
            "symlinks and the version file are skipped"
        );

        let l = Layout::new(&files, 4);
        let stream: Vec<u8> = (0..l.part_count())
            .flat_map(|n| read_part(dir.path(), &files, &l, n).unwrap())
            .collect();
        assert_eq!(stream, b"helloworld!");
    }

    #[test]
    fn detects_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), b"one").unwrap();
        let record = UploadRecord {
            id: "u".into(),
            server_url: "s".into(),
            source_dir: dir.path().into(),
            title: "t".into(),
            version_name: "v".into(),
            part_size: 4,
            files: scan(dir.path()).unwrap(),
        };
        assert!(check_unchanged(&record).is_ok());
        fs::write(dir.path().join("a"), b"three").unwrap();
        assert!(check_unchanged(&record).is_err());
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
        let mut files = vec![
            f("redist/vcredist_x64.exe", 9),
            f("bin/Game.exe", 100),
            f("Launcher.exe", 50),
        ];
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let s = summarize(Path::new("/x/Celeste"), &files);
        assert_eq!(s.platform_guess, "windows");
        assert_eq!(s.folder_name, "Celeste");
        assert_eq!(s.launch_candidates, ["Launcher.exe", "bin/Game.exe"]);
    }

    /// Records every PUT and rejects the first attempt at part 1 with 400.
    struct PartServer {
        parts: Arc<Mutex<HashMap<u64, Vec<u8>>>>,
        rejected_once: Arc<std::sync::atomic::AtomicBool>,
    }

    impl wiremock::Respond for PartServer {
        fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
            let n: u64 = req.url.path().rsplit('/').next().unwrap().parse().unwrap();
            let hash = req
                .headers
                .get("x-ferric-part-sha256")
                .unwrap()
                .to_str()
                .unwrap();
            if hash != fsutil::sha256_hex(&req.body) {
                return wiremock::ResponseTemplate::new(400);
            }
            if n == 1 && !self.rejected_once.swap(true, Ordering::SeqCst) {
                return wiremock::ResponseTemplate::new(400).set_body_json(
                    serde_json::json!({ "error": "bad_request", "message": "hash mismatch" }),
                );
            }
            self.parts.lock().insert(n, req.body.clone());
            wiremock::ResponseTemplate::new(204)
        }
    }

    #[tokio::test]
    async fn sends_every_part_and_retries_rejected_ones() {
        use wiremock::{
            matchers::{method, path_regex},
            Mock, MockServer,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut expected = Vec::new();
        for (name, size) in [("a", 7usize), ("b/c", 0), ("b/d", 12), ("e", 3)] {
            let data: Vec<u8> = (0..size)
                .map(|i| (i as u8).wrapping_mul(37).wrapping_add(name.len() as u8))
                .collect();
            fs::create_dir_all(dir.path().join(name).parent().unwrap()).unwrap();
            fs::write(dir.path().join(name), &data).unwrap();
            expected.push((name, data));
        }
        expected.sort_by_key(|(n, _)| *n);
        let stream: Vec<u8> = expected.iter().flat_map(|(_, d)| d.clone()).collect();

        let server = MockServer::start().await;
        let parts = Arc::new(Mutex::new(HashMap::new()));
        Mock::given(method("PUT"))
            .and(path_regex(r"^/api/v1/client/uploads/upl_1/parts/\d+$"))
            .respond_with(PartServer {
                parts: parts.clone(),
                rejected_once: Default::default(),
            })
            .mount(&server)
            .await;

        let files = Arc::new(scan(dir.path()).unwrap());
        let layout = Arc::new(Layout::new(&files, 5));
        let api = ApiClient::new(
            &url::Url::parse(&format!("{}/", server.uri())).unwrap(),
            Some("t".into()),
        )
        .unwrap();
        let active = Arc::new(Active {
            cancel: CancellationToken::new(),
            phase: Mutex::new(UploadPhase::Uploading),
            sent: AtomicU64::new(0),
            total: layout.total,
            bytes_per_sec: AtomicU64::new(0),
        });
        let all: Vec<u64> = (0..layout.part_count()).collect();
        send_parts(&api, "upl_1", dir.path(), &files, &layout, all, &active)
            .await
            .unwrap();

        assert_eq!(active.sent.load(Ordering::Relaxed), stream.len() as u64);
        let parts = parts.lock();
        assert_eq!(parts.len() as u64, layout.part_count());
        let received: Vec<u8> = (0..layout.part_count())
            .flat_map(|n| parts[&n].clone())
            .collect();
        assert_eq!(
            received, stream,
            "parts reassemble into the concatenated files"
        );
    }
}
