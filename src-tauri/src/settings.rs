//! User settings, persisted as `settings.json` in the app config dir.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::fsutil;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Normalized server base URL, set after a successful pairing.
    pub server_url: Option<String>,
    /// Where new games are installed. Existing installs keep their folder.
    pub library_dir: PathBuf,
    /// Follow the `beta` channel when a game has one.
    pub beta: bool,
    pub max_parallel_downloads: u8,
    pub device_name: String,
    /// Default tool for Windows games on Linux (`None` = pick the best).
    pub compat_tool: Option<String>,
    /// Emulator id → program the user picked (Settings → Emulators).
    pub emulators: std::collections::BTreeMap<String, String>,
    /// Offer Ferric pre-releases (test builds) as updates, not only stable ones.
    pub app_prereleases: bool,
    /// Download Ferric updates in the background and install them when
    /// nothing is running (packages still wait for the user's go-ahead).
    pub auto_update: bool,
    /// Update installed games on their own (see `auto_update`). Each game
    /// can override it on its page.
    pub game_auto_update: bool,
    /// Only start those updates between the two times below.
    pub update_window: bool,
    /// Minutes after local midnight; the window may cross midnight.
    pub update_window_start: u16,
    pub update_window_end: u16,
    /// Download speed limit in bytes per second (0 = no limit).
    pub download_limit: u64,
    /// Desktop notifications for background events (see `notify`).
    pub notifications: bool,
    /// Download from other PCs on the network that have the version (`lan`).
    pub lan_download: bool,
    /// Share installed games with other PCs on the network.
    pub lan_share: bool,
    /// Upload limit for sharing, in MB/s (0 = no limit).
    pub lan_upload_limit_mbps: u32,
    /// TCP port for sharing (0 = any free port).
    pub lan_port: u16,
    /// Closing the window hides it to the tray (when there is one).
    pub close_to_tray: bool,
    /// Start Ferric when the user logs in.
    pub start_with_system: bool,
    /// When started with the system, stay in the tray instead of opening the window.
    pub start_minimized: bool,
    /// Open the fullscreen TV mode instead of the normal window.
    pub start_in_tv: bool,
    /// Send problem reports (a game that closed right after starting, a
    /// failed install...) to the server, when it takes them.
    pub problem_reports: bool,
    /// Back up game saves to the server (when it takes them). Off keeps
    /// saves on this PC only.
    pub cloud_saves: bool,
    /// The first-run setup after pairing was finished or skipped.
    pub setup_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            server_url: None,
            library_dir: home.join("Games").join("Ferric"),
            beta: false,
            max_parallel_downloads: 8,
            device_name: default_device_name(),
            compat_tool: None,
            app_prereleases: false,
            auto_update: true,
            game_auto_update: false,
            update_window: false,
            update_window_start: 2 * 60,
            update_window_end: 7 * 60,
            download_limit: 0,
            notifications: true,
            lan_download: true,
            lan_share: true,
            lan_upload_limit_mbps: 0,
            lan_port: 0,
            close_to_tray: true,
            start_with_system: false,
            start_minimized: false,
            start_in_tv: false,
            problem_reports: true,
            cloud_saves: true,
            setup_done: false,
            emulators: Default::default(),
        }
    }
}

/// Fields the frontend may change. Missing fields are left alone.
#[derive(Debug, Deserialize)]
pub struct SettingsPatch {
    pub library_dir: Option<String>,
    pub beta: Option<bool>,
    pub max_parallel_downloads: Option<u8>,
    pub device_name: Option<String>,
    /// A tool id, or `""` for automatic.
    pub compat_tool: Option<String>,
    pub app_prereleases: Option<bool>,
    pub auto_update: Option<bool>,
    pub game_auto_update: Option<bool>,
    pub update_window: Option<bool>,
    pub update_window_start: Option<u16>,
    pub update_window_end: Option<u16>,
    pub download_limit: Option<u64>,
    pub notifications: Option<bool>,
    pub lan_download: Option<bool>,
    pub lan_share: Option<bool>,
    pub lan_upload_limit_mbps: Option<u32>,
    pub lan_port: Option<u16>,
    pub close_to_tray: Option<bool>,
    pub start_with_system: Option<bool>,
    pub start_minimized: Option<bool>,
    pub start_in_tv: Option<bool>,
    pub problem_reports: Option<bool>,
    pub cloud_saves: Option<bool>,
    pub setup_done: Option<bool>,
}

impl Settings {
    /// Reads `settings.json`. A file written before the first-run setup
    /// existed belongs to someone who is already set up: it counts as done.
    pub fn load(path: &Path) -> Self {
        let mut s: Settings = fsutil::read_json_or_default(path);
        if !s.setup_done {
            let raw: serde_json::Value = fsutil::read_json_or_default(path);
            s.setup_done = predates_setup(&raw);
        }
        s
    }

    pub fn apply(&mut self, patch: SettingsPatch) -> Result<()> {
        if let Some(dir) = patch.library_dir {
            let dir = PathBuf::from(dir.trim());
            if !dir.is_absolute() || dir.parent().is_none() {
                return Err(Error::invalid("Choose a full folder path for the library."));
            }
            self.library_dir = dir;
        }
        if let Some(beta) = patch.beta {
            self.beta = beta;
        }
        if let Some(n) = patch.max_parallel_downloads {
            self.max_parallel_downloads = n.clamp(1, 16);
        }
        if let Some(name) = patch.device_name {
            let name = name.trim();
            if name.is_empty() || name.len() > 64 {
                return Err(Error::invalid("Device name must be 1–64 characters."));
            }
            self.device_name = name.to_string();
        }
        if let Some(p) = patch.app_prereleases {
            self.app_prereleases = p;
        }
        if let Some(v) = patch.auto_update {
            self.auto_update = v;
        }
        if let Some(v) = patch.game_auto_update {
            self.game_auto_update = v;
        }
        if let Some(v) = patch.update_window {
            self.update_window = v;
        }
        for (value, field) in [
            (patch.update_window_start, &mut self.update_window_start),
            (patch.update_window_end, &mut self.update_window_end),
        ] {
            if let Some(v) = value {
                if v >= 24 * 60 {
                    return Err(Error::invalid("Choose a time of day."));
                }
                *field = v;
            }
        }
        if let Some(v) = patch.download_limit {
            self.download_limit = crate::downloads::limit::normalize(v);
        }
        if let Some(n) = patch.notifications {
            self.notifications = n;
        }
        if let Some(v) = patch.lan_download {
            self.lan_download = v;
        }
        if let Some(v) = patch.lan_share {
            self.lan_share = v;
        }
        if let Some(v) = patch.lan_upload_limit_mbps {
            self.lan_upload_limit_mbps = v.min(10_000);
        }
        if let Some(port) = patch.lan_port {
            if port != 0 && port < 1024 {
                return Err(Error::invalid(
                    "Use a port from 1024 to 65535, or 0 to pick one automatically.",
                ));
            }
            if port == crate::lan::proto::DISCOVERY_PORT {
                return Err(Error::invalid(format!(
                    "Port {port} is used for finding other PCs. Choose another one."
                )));
            }
            self.lan_port = port;
        }
        if let Some(v) = patch.close_to_tray {
            self.close_to_tray = v;
        }
        if let Some(v) = patch.start_with_system {
            self.start_with_system = v;
        }
        if let Some(v) = patch.start_minimized {
            self.start_minimized = v;
        }
        if let Some(v) = patch.start_in_tv {
            self.start_in_tv = v;
        }
        if let Some(v) = patch.problem_reports {
            self.problem_reports = v;
        }
        if let Some(v) = patch.cloud_saves {
            self.cloud_saves = v;
        }
        if let Some(v) = patch.setup_done {
            self.setup_done = v;
        }
        if let Some(tool) = patch.compat_tool {
            self.compat_tool = Some(tool).filter(|t| !t.is_empty());
        }
        Ok(())
    }
}

fn default_device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    host.unwrap_or_else(|| format!("{} PC", crate::library::host_platform()))
}

/// A paired install whose settings were saved before `setup_done` existed.
fn predates_setup(raw: &serde_json::Value) -> bool {
    raw.get("server_url")
        .is_some_and(serde_json::Value::is_string)
        && raw.get("setup_done").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_installs_skip_the_setup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"server_url":"https://games.example.org"}"#).unwrap();
        assert!(Settings::load(&path).setup_done);
    }

    #[test]
    fn new_installs_get_the_setup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert!(!Settings::load(&path).setup_done);
        std::fs::write(
            &path,
            r#"{"server_url":"https://games.example.org","setup_done":false}"#,
        )
        .unwrap();
        assert!(!Settings::load(&path).setup_done);
        std::fs::write(&path, r#"{"library_dir":"/games"}"#).unwrap();
        assert!(!Settings::load(&path).setup_done);
    }

    #[test]
    fn game_updates_default_off_and_unlimited() {
        let s = Settings::default();
        assert!(!s.game_auto_update);
        assert_eq!(s.download_limit, 0);
    }

    #[test]
    fn cloud_saves_default_on() {
        assert!(Settings::default().cloud_saves);
    }
}
