//! Listing uploads for the UI.

use super::*;
use std::{collections::HashSet, sync::atomic::Ordering};

use serde::Serialize;

use crate::{api::UploadInfo, error::Result, state::AppState};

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
