//! Knowing whether a game is really running, even across Ferric restarts.
//!
//! When a game starts, Ferric writes a small session file
//! (`<data>/running/<id>.json`) and gives the game the environment variable
//! `FERRIC_GAME_ID`, which every process it starts inherits. A process
//! belongs to the game if it carries that variable, runs a program from the
//! install folder, or (Windows builds) runs in the game's Wine prefix.
//!
//! If Ferric is closed while a game runs, the game keeps running. On the next
//! start, [`reattach`] reads the session files: games still running show as
//! running again (Stop works) and are watched until they exit; games that
//! ended in the meantime get their playtime reported (until the last write
//! to their log) and their cloud saves synced.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;

use crate::{fsutil, state::AppState};

/// Set on every game process Ferric starts.
pub const ENV_GAME_ID: &str = "FERRIC_GAME_ID";
const POLL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub game_id: String,
    /// Playtime session id: kept so a report is never sent twice.
    pub session_id: String,
    /// RFC 3339, UTC.
    pub started_at: String,
    pub install_dir: PathBuf,
    /// Compatibility prefix root (Windows builds), see `compat::wine_prefix`.
    pub prefix: Option<PathBuf>,
    pub log: PathBuf,
}

fn file(data: &Path, game_id: &str) -> PathBuf {
    let name = &fsutil::sha256_hex(game_id.as_bytes())[..16];
    data.join("running").join(format!("{name}.json"))
}

pub fn save(data: &Path, s: &Session) {
    let path = file(data, &s.game_id);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Err(e) = fsutil::write_json_atomic(&path, s) {
        log::warn!("couldn't record running game {}: {e}", s.game_id);
    }
}

pub fn remove(data: &Path, game_id: &str) {
    let _ = fsutil::remove_file_if_exists(&file(data, game_id));
}

fn load_all(data: &Path) -> Vec<Session> {
    let Ok(dir) = fs::read_dir(data.join("running")) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect()
}

/// Recognizes a game's processes.
#[derive(Debug, Clone)]
pub struct Matcher {
    env_marker: OsString,
    install_dir: PathBuf,
    prefix_markers: Vec<OsString>,
}

impl Matcher {
    pub fn new(game_id: &str, install_dir: &Path, prefix: Option<&Path>) -> Self {
        let prefix_markers = prefix
            .map(|root| {
                vec![
                    format!("WINEPREFIX={}", crate::compat::wine_prefix(root).display()).into(),
                    format!("STEAM_COMPAT_DATA_PATH={}", root.display()).into(),
                ]
            })
            .unwrap_or_default();
        Self {
            env_marker: format!("{ENV_GAME_ID}={game_id}").into(),
            install_dir: install_dir.to_path_buf(),
            prefix_markers,
        }
    }

    /// Whether a process with this program and environment belongs to the game.
    pub fn belongs(&self, exe: Option<&Path>, environ: &[OsString]) -> bool {
        exe.is_some_and(|e| e.starts_with(&self.install_dir))
            || environ
                .iter()
                .any(|v| v == &self.env_marker || self.prefix_markers.contains(v))
    }

    /// The game's live processes (never Ferric itself).
    pub fn find(&self, sys: &mut System) -> Vec<Pid> {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_exe(UpdateKind::OnlyIfNotSet)
                .with_environ(UpdateKind::OnlyIfNotSet),
        );
        let own = sysinfo::get_current_pid().ok();
        sys.processes()
            .iter()
            .filter(|(pid, _)| Some(**pid) != own)
            .filter(|(_, p)| self.belongs(p.exe(), p.environ()))
            .map(|(pid, _)| *pid)
            .collect()
    }
}

/// Polls until none of the game's processes are left; on `stop`, kills them.
pub async fn wait_until_gone(matcher: Matcher, stop: CancellationToken) {
    let sys = match System::new() {
        Ok(s) => std::sync::Arc::new(parking_lot::Mutex::new(s)),
        Err(e) => {
            log::warn!("can't list processes: {e}");
            return;
        }
    };
    loop {
        let kill = stop.is_cancelled();
        let (m, sys2) = (matcher.clone(), sys.clone());
        let left = tokio::task::spawn_blocking(move || {
            let mut sys = sys2.lock();
            let pids = m.find(&mut sys);
            if kill {
                for pid in &pids {
                    if let Some(p) = sys.process(*pid) {
                        p.kill();
                    }
                }
            }
            pids.len()
        })
        .await
        .unwrap_or(0);
        if left == 0 {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(POLL) => {}
            _ = stop.cancelled(), if !kill => {}
        }
    }
}

/// Picks up games that were running when Ferric last closed. Call once at start.
pub fn reattach(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        for session in load_all(&state.paths.data) {
            if state.installs.lock().get(&session.game_id).is_none() {
                remove(&state.paths.data, &session.game_id);
                continue;
            }
            let matcher = Matcher::new(
                &session.game_id,
                &session.install_dir,
                session.prefix.as_deref(),
            );
            let running = tokio::task::spawn_blocking({
                let m = matcher.clone();
                move || {
                    System::new()
                        .map(|mut s| !m.find(&mut s).is_empty())
                        .unwrap_or(false)
                }
            })
            .await
            .unwrap_or(false);
            if running {
                let stop = CancellationToken::new();
                state.running.insert(&session.game_id, stop.clone());
                let _ = app.emit("library:changed", ());
                let app2 = app.clone();
                tauri::async_runtime::spawn(async move {
                    wait_until_gone(matcher, stop).await;
                    let state = app2.state::<AppState>();
                    state.running.remove(&session.game_id);
                    let _ = app2.emit("library:changed", ());
                    crate::launcher::finish(&app2, &session, chrono::Utc::now()).await;
                });
            } else {
                // Ended while Ferric was closed: the log's last write is the
                // best guess for when.
                let ended = fs::metadata(&session.log)
                    .and_then(|m| m.modified())
                    .map(chrono::DateTime::<chrono::Utc>::from)
                    .unwrap_or_else(|_| chrono::Utc::now());
                crate::launcher::finish(&app, &session, ended).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_by_marker_program_or_prefix() {
        let m = Matcher::new(
            "g1",
            Path::new("/games/demo"),
            Some(Path::new("/data/prefixes/demo")),
        );
        assert!(m.belongs(Some(Path::new("/games/demo/bin/demo")), &[]));
        assert!(m.belongs(
            Some(Path::new("/usr/bin/sh")),
            &["FERRIC_GAME_ID=g1".into()]
        ));
        assert!(m.belongs(
            Some(Path::new("/opt/proton/files/bin/wine64-preloader")),
            &["WINEPREFIX=/data/prefixes/demo/pfx".into()]
        ));
        assert!(!m.belongs(
            Some(Path::new("/usr/bin/sh")),
            &["FERRIC_GAME_ID=g2".into()]
        ));
        assert!(!m.belongs(
            Some(Path::new("/games/demo-2/run")),
            &["WINEPREFIX=/other/pfx".into()]
        ));
        assert!(!m.belongs(None, &[]));
    }

    #[test]
    fn session_files_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let s = Session {
            game_id: "g1".into(),
            session_id: "s".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            install_dir: "/games/demo".into(),
            prefix: None,
            log: "/logs/demo.log".into(),
        };
        save(d.path(), &s);
        assert_eq!(load_all(d.path()).len(), 1);
        remove(d.path(), "g1");
        assert!(load_all(d.path()).is_empty());
    }
}
