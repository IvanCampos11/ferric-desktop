//! Upload records saved on disk so uploads can resume.

use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::{
    api::Manifest,
    error::{Error, Result},
    fsutil, paths,
    state::AppState,
};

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
pub(super) struct Sidecar {
    pub(super) manifest: Manifest,
    pub(super) mtimes: Vec<u64>,
}

pub(super) fn record_key(id: &str) -> String {
    fsutil::sha256_hex(id.as_bytes())[..32].to_string()
}

pub(super) fn uploads_dir(state: &AppState) -> PathBuf {
    state.paths.data.join("uploads")
}

pub(super) fn record_path(state: &AppState, id: &str) -> PathBuf {
    uploads_dir(state).join(format!("{}.json", record_key(id)))
}

pub(super) fn sidecar_path(state: &AppState, id: &str) -> PathBuf {
    uploads_dir(state).join(format!("{}.manifest.json", record_key(id)))
}

pub(super) fn load_records(state: &AppState) -> Vec<UploadRecord> {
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

pub(super) fn find_record(state: &AppState, id: &str) -> Option<UploadRecord> {
    serde_json::from_slice(&fs::read(record_path(state, id)).ok()?).ok()
}

pub(super) fn remove_record(state: &AppState, id: &str) {
    let _ = fsutil::remove_file_if_exists(&record_path(state, id));
    let _ = fsutil::remove_file_if_exists(&sidecar_path(state, id));
}

/// Fails if any file changed size or modification time since it was hashed.
pub(super) fn check_unchanged(dir: &Path, sidecar: &Sidecar) -> Result<()> {
    for (f, &mtime_then) in sidecar.manifest.files.iter().zip(&sidecar.mtimes) {
        let md = fs::metadata(dir.join(&f.path)).map_err(|_| resume_refused(&f.path))?;
        if md.len() != f.size || mtime(&md) != mtime_then {
            return Err(resume_refused(&f.path));
        }
    }
    Ok(())
}

pub(super) fn resume_refused(path: &str) -> Error {
    Error::invalid(format!(
        "{path} changed or disappeared since the upload started, so it can't be resumed. Cancel it and start again."
    ))
}
