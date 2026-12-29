//! Library view-model: which version to install, whether an update is
//! available, and the single `status` the UI renders from.

use serde::{Deserialize, Serialize};

use crate::{
    api::{Game, Version},
    compat,
    downloads::DlState,
    installs::InstallRecord,
    library_order::SortRanks,
};

pub fn host_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// The version this device should be on: the current `beta` build for beta
/// users when one exists, otherwise the current `stable` build.
pub fn current_version<'a>(
    versions: &'a [Version],
    platform: &str,
    beta: bool,
) -> Option<&'a Version> {
    let current = |channel: &str| {
        versions
            .iter()
            .find(|v| v.is_current && v.platform == platform && v.channel == channel)
    };
    if beta {
        current("beta").or_else(|| current("stable"))
    } else {
        current("stable")
    }
}

/// Platforms whose builds this machine can run, most preferred first. On
/// Linux, Windows builds run through Proton/Wine (see `compat`); console
/// builds run through an emulator (see `emulators`) and come last.
pub fn runnable_platforms() -> Vec<&'static str> {
    let native: &[&str] = if cfg!(target_os = "linux") {
        &["linux", "windows"]
    } else if cfg!(target_os = "windows") {
        &["windows"]
    } else {
        &["macos"]
    };
    native
        .iter()
        .copied()
        .chain(crate::emulators::systems())
        .collect()
}

pub fn is_runnable(platform: &str) -> bool {
    runnable_platforms().contains(&platform)
}

/// The version to install or update to. An installed game sticks to its
/// platform (a Windows build keeps updating to Windows builds); otherwise a
/// native build wins over one that needs a compatibility layer.
pub fn target_version<'a>(
    versions: &'a [Version],
    installed_platform: Option<&str>,
    beta: bool,
) -> Option<&'a Version> {
    installed_platform
        .and_then(|p| current_version(versions, p, beta))
        .or_else(|| {
            runnable_platforms()
                .iter()
                .find_map(|p| current_version(versions, p, beta))
        })
}

/// Versions installable on this device, newest first (server order).
pub fn host_versions(game: &Game) -> Vec<Version> {
    game.versions
        .iter()
        .filter(|v| is_runnable(&v.platform))
        .cloned()
        .collect()
}

/// The platform of what's installed (or being installed) for a game.
pub fn installed_platform(record: Option<&InstallRecord>) -> Option<&str> {
    let r = record?;
    r.version
        .as_ref()
        .or(r.pending.as_ref().map(|p| &p.target))
        .map(|v| v.platform.as_str())
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// No version exists for this platform.
    Unavailable,
    NotInstalled,
    Installed,
    UpdateAvailable,
    /// An install/update was interrupted and can be resumed.
    Interrupted,
    Queued,
    Downloading,
    Running,
}

#[derive(Debug, Serialize)]
pub struct GameEntry {
    pub game: Game,
    pub status: Status,
    /// The version `install` would pick right now.
    pub target: Option<Version>,
    pub installed: Option<InstalledInfo>,
    /// The build that's installed (or would be) runs through Proton/Wine.
    pub compat: bool,
    /// When the game's first build was added to the server (RFC 3339), for
    /// "Recently added" sorting.
    pub added_at: Option<String>,
    /// Size of the installed build, else of the one `install` would pick.
    pub size: u64,
    /// Places in the sort orders; filled in for the library list.
    pub ranks: SortRanks,
}

#[derive(Debug, Serialize)]
pub struct InstalledInfo {
    pub version: Option<Version>,
    pub pending_target: Option<Version>,
    pub install_dir: String,
    pub pinned: bool,
}

pub fn build_entry(
    game: Game,
    record: Option<&InstallRecord>,
    beta: bool,
    download: Option<DlState>,
    running: bool,
) -> GameEntry {
    let platform = installed_platform(record);
    let target = target_version(&game.versions, platform, beta).cloned();
    let compat = platform
        .or(target.as_ref().map(|t| t.platform.as_str()))
        .is_some_and(compat::needs_compat);
    let status = match (download, record) {
        _ if running => Status::Running,
        (Some(DlState::Active), _) => Status::Downloading,
        (Some(DlState::Queued), _) => Status::Queued,
        (None, Some(r)) if r.pending.is_some() || r.version.is_none() => Status::Interrupted,
        (None, Some(r)) => {
            let installed = r.version.as_ref().map(|v| v.id.as_str());
            let newer = target
                .as_ref()
                .is_some_and(|t| Some(t.id.as_str()) != installed);
            if newer && !r.pinned {
                Status::UpdateAvailable
            } else {
                Status::Installed
            }
        }
        (None, None) if target.is_none() => Status::Unavailable,
        (None, None) => Status::NotInstalled,
    };
    let installed = record.map(|r| InstalledInfo {
        version: r.version.clone(),
        pending_target: r.pending.as_ref().map(|p| p.target.clone()),
        install_dir: r.install_dir.display().to_string(),
        pinned: r.pinned,
    });
    let size = record
        .and_then(|r| r.version.as_ref())
        .or(target.as_ref())
        .map_or(0, |v| v.total_size);
    GameEntry {
        added_at: added_at(&game.versions),
        game,
        status,
        target,
        installed,
        compat,
        size,
        ranks: SortRanks::default(),
    }
}

/// The oldest build's `created_at`: roughly when the game joined the library.
pub fn added_at(versions: &[Version]) -> Option<String> {
    versions
        .iter()
        .filter_map(|v| v.created_at.as_deref())
        .filter_map(|t| chrono::DateTime::parse_from_rfc3339(t).ok().map(|d| (d, t)))
        .min_by_key(|(d, _)| *d)
        .map(|(_, t)| t.to_string())
}

/// Last library response, kept on disk so the app works offline.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LibraryCache {
    pub server_url: Option<String>,
    pub games: Vec<Game>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(id: &str, channel: &str, current: bool) -> Version {
        on(host_platform(), id, channel, current)
    }

    fn on(platform: &str, id: &str, channel: &str, current: bool) -> Version {
        Version {
            id: id.into(),
            name: None,
            platform: platform.into(),
            channel: channel.into(),
            is_current: current,
            launch_command: None,
            setup_command: None,
            total_size: 0,
            created_at: None,
        }
    }

    #[test]
    fn picks_channel() {
        let vs = vec![
            v("b2", "beta", true),
            v("s2", "stable", true),
            v("s1", "stable", false),
        ];
        assert_eq!(
            current_version(&vs, host_platform(), false).unwrap().id,
            "s2"
        );
        assert_eq!(
            current_version(&vs, host_platform(), true).unwrap().id,
            "b2"
        );
        let stable_only = vec![v("s2", "stable", true)];
        assert_eq!(
            current_version(&stable_only, host_platform(), true)
                .unwrap()
                .id,
            "s2"
        );
        assert!(current_version(&vs, "nonexistent", false).is_none());
    }

    #[test]
    fn update_detection_respects_pin() {
        let mut game: Game = serde_json::from_value(serde_json::json!({ "id": "g" })).unwrap();
        game.versions = vec![v("s2", "stable", true), v("s1", "stable", false)];
        let mut rec = InstallRecord {
            game: game.clone(),
            install_dir: "/x".into(),
            version: Some(v("s1", "stable", false)),
            pending: None,
            pinned: false,
            needs_setup: false,
            compat_tool: None,
            prefix_dir: None,
        };
        let e = build_entry(game.clone(), Some(&rec), false, None, false);
        assert_eq!(e.status, Status::UpdateAvailable);
        rec.pinned = true;
        let e = build_entry(game.clone(), Some(&rec), false, None, false);
        assert_eq!(e.status, Status::Installed);
        let e = build_entry(game, None, false, Some(DlState::Queued), false);
        assert_eq!(e.status, Status::Queued);
    }

    #[test]
    fn added_at_is_the_oldest_build() {
        let mut a = v("a", "stable", true);
        a.created_at = Some("2026-03-01T10:00:00Z".into());
        let mut b = v("b", "stable", false);
        b.created_at = Some("2026-01-15T08:00:00+02:00".into());
        let mut c = v("c", "stable", false);
        c.created_at = Some("not a date".into());
        assert_eq!(
            added_at(&[a.clone(), b, c]).as_deref(),
            Some("2026-01-15T08:00:00+02:00")
        );
        assert_eq!(added_at(&[v("x", "stable", true)]), None);
        assert_eq!(added_at(&[a]).as_deref(), Some("2026-03-01T10:00:00Z"));
    }

    #[test]
    fn size_prefers_the_installed_build() {
        let mut game: Game = serde_json::from_value(serde_json::json!({ "id": "g" })).unwrap();
        let mut new = v("s2", "stable", true);
        new.total_size = 2000;
        let mut old = v("s1", "stable", false);
        old.total_size = 1000;
        game.versions = vec![new, old.clone()];
        assert_eq!(
            build_entry(game.clone(), None, false, None, false).size,
            2000
        );
        let rec = InstallRecord {
            game: game.clone(),
            install_dir: "/x".into(),
            version: Some(old),
            pending: None,
            pinned: false,
            needs_setup: false,
            compat_tool: None,
            prefix_dir: None,
        };
        assert_eq!(build_entry(game, Some(&rec), false, None, false).size, 1000);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_prefers_native_then_windows() {
        let both = vec![
            on("windows", "w1", "stable", true),
            on("linux", "l1", "stable", true),
        ];
        assert_eq!(target_version(&both, None, false).unwrap().id, "l1");
        // An installed Windows build keeps following Windows releases.
        assert_eq!(
            target_version(&both, Some("windows"), false).unwrap().id,
            "w1"
        );
        // Windows-only games are installable, not "unavailable".
        let windows_only = vec![on("windows", "w1", "stable", true)];
        assert_eq!(target_version(&windows_only, None, false).unwrap().id, "w1");
        assert_eq!(
            target_version(&windows_only, Some("linux"), false)
                .unwrap()
                .id,
            "w1"
        );

        let mut game: Game = serde_json::from_value(serde_json::json!({ "id": "g" })).unwrap();
        game.versions = windows_only;
        let e = build_entry(game, None, false, None, false);
        assert_eq!(e.status, Status::NotInstalled);
        assert!(e.compat);
    }
}
