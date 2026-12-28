//! The disk usage list in Settings: what each install takes, how much is
//! free on each disk, and moves that were cut short.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::{disk, error::Result, moves, state::AppState};

#[derive(Debug, Serialize)]
pub struct GameUsage {
    pub game_id: String,
    pub title: String,
    pub install_dir: String,
    /// What the files take on disk.
    pub bytes: u64,
    /// Index into `UsageView::disks`.
    pub disk: usize,
    /// Fully installed, not part-way through an install or update.
    pub ready: bool,
    pub running: bool,
    /// Downloading or being moved: leave it alone.
    pub busy: bool,
    /// A move that was cut short, and the folder it was heading into.
    pub interrupted_parent: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DiskUsage {
    /// A folder on the disk (the library folder, or an install folder).
    pub path: String,
    pub free: Option<u64>,
    /// The disk that holds the library folder, where new games go.
    pub library: bool,
}

#[derive(Debug, Serialize)]
pub struct UsageView {
    pub games: Vec<GameUsage>,
    pub disks: Vec<DiskUsage>,
}

/// Installs by size, with free space for each disk they sit on.
#[tauri::command]
pub async fn disk_usage(app: AppHandle) -> Result<UsageView> {
    Ok(tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        moves::recover(&state);
        build(&state)
    })
    .await?)
}

fn build(state: &AppState) -> UsageView {
    let records: Vec<_> = state.installs.lock().all().cloned().collect();
    let mut disks: Vec<(u64, DiskUsage)> = Vec::new();
    let library = state.settings().library_dir;
    disk_slot(&mut disks, &library);
    disks[0].1.library = true;

    let mut games: Vec<GameUsage> = records
        .into_iter()
        .map(|r| {
            let id = r.game.id.clone();
            let interrupted_parent = moves::read_journal(state, &id)
                .filter(|j| j.from == r.install_dir)
                .and_then(|j| j.to.parent().map(|p| p.display().to_string()));
            GameUsage {
                title: r.game.display_title().to_string(),
                install_dir: r.install_dir.display().to_string(),
                bytes: dir_bytes(&r.install_dir),
                disk: disk_slot(&mut disks, &r.install_dir),
                ready: r.version.is_some() && r.pending.is_none(),
                running: state.running.is_running(&id),
                busy: state.downloads.state_of(&id).is_some() || state.moving.is_moving(&id),
                interrupted_parent,
                game_id: id,
            }
        })
        .collect();
    games.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.title.cmp(&b.title)));
    UsageView {
        games,
        disks: disks.into_iter().map(|(_, d)| d).collect(),
    }
}

/// The index of the disk that holds `path`, adding it when it's new.
fn disk_slot(disks: &mut Vec<(u64, DiskUsage)>, path: &Path) -> usize {
    let id = device_of(path);
    if let Some(i) = disks.iter().position(|(d, _)| *d == id) {
        return i;
    }
    disks.push((
        id,
        DiskUsage {
            path: path.display().to_string(),
            free: disk::free_space(path),
            library: false,
        },
    ));
    disks.len() - 1
}

/// An id that is the same for every folder on one disk (0 when unknown).
#[cfg(unix)]
fn device_of(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut dir = path;
    loop {
        if let Ok(md) = fs::metadata(dir) {
            return md.dev();
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return 0,
        }
    }
}

#[cfg(not(unix))]
fn device_of(_path: &Path) -> u64 {
    0
}

/// What the files under `root` take on disk. Links aren't followed.
fn dir_bytes(root: &Path) -> u64 {
    let mut total = 0;
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(items) = fs::read_dir(&dir) else {
            continue;
        };
        for item in items.flatten() {
            let Ok(md) = item.metadata() else {
                continue;
            };
            if md.is_dir() {
                stack.push(item.path());
            } else if md.is_file() {
                total += disk::allocated_size(&md);
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_up_files_in_folders() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        fs::write(tmp.path().join("a/one"), vec![1u8; 10_000]).unwrap();
        fs::write(tmp.path().join("a/b/two"), vec![2u8; 10_000]).unwrap();
        let total = dir_bytes(tmp.path());
        assert!((0..=2 * 12288).contains(&total), "{total}");
        assert_eq!(dir_bytes(&tmp.path().join("missing")), 0);
    }

    #[test]
    fn folders_on_one_disk_share_a_slot() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("x")).unwrap();
        let mut disks = Vec::new();
        let a = disk_slot(&mut disks, tmp.path());
        let b = disk_slot(&mut disks, &tmp.path().join("x"));
        let c = disk_slot(&mut disks, &tmp.path().join("not/made/yet"));
        assert_eq!((a, b, c), (0, 0, 0));
        assert_eq!(disks.len(), 1);
    }
}
