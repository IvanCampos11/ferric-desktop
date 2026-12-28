//! Downloads from other PCs on the local network.
//!
//! When another Ferric on the same network has the exact version installed,
//! chunks and packs come from it instead of the server. See `proto` for how
//! clients prove they belong to the same server and version, `server` for
//! what's shared, and `peers` for how downloaded bytes are checked.
//!
//! - Settings → "Download from other PCs on my network" (`lan_download`)
//!   makes downloads look for peers.
//! - Settings → "Share my installed games with other PCs on my network"
//!   (`lan_share`) runs the server: UDP `proto::DISCOVERY_PORT` for
//!   discovery, TCP `lan_port` (0 = any free port) for blobs.

mod peers;
pub mod proto;
mod server;
mod share;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Manager};

pub use peers::{Miss, Peers};
use proto::Key;
use server::{Catalog, Offer, Sharing};
use share::BlobIndex;

use crate::{api::Manifest, state::AppState};

/// Wait after start before fetching manifests of games installed before
/// sharing existed.
const BACKFILL_DELAY: Duration = Duration::from_secs(20);

pub struct Lan {
    /// Random id of this app run, so it ignores its own queries.
    instance: String,
    sharing: tokio::sync::Mutex<Option<(Sharing, u16)>>,
    status: Mutex<Status>,
    offers: Mutex<HashMap<String, Arc<Cached>>>,
}

impl Default for Lan {
    fn default() -> Self {
        Self {
            instance: proto::random_hex16(),
            sharing: Default::default(),
            status: Default::default(),
            offers: Default::default(),
        }
    }
}

/// For Settings: whether sharing runs and on which port.
#[derive(Debug, Clone, Default, Serialize, ts_rs::TS)]
#[ts(export, rename = "LanStatus")]
pub struct Status {
    pub sharing: bool,
    pub port: Option<u16>,
    pub error: Option<String>,
}

struct Cached {
    server_url: String,
    key: Key,
    index: Arc<BlobIndex>,
}

/// Looks for peers for one download.
pub struct Finder {
    pub server_url: String,
    pub instance: String,
    pub targets: Vec<SocketAddr>,
    pub wait: Duration,
}

impl Finder {
    /// `None` when "Download from other PCs" is off.
    pub fn for_app(app: &AppHandle, server_url: &str) -> Option<Self> {
        let state = app.state::<AppState>();
        state.settings().lan_download.then(|| Self {
            server_url: server_url.into(),
            instance: app.state::<Lan>().instance.clone(),
            targets: peers::broadcast_targets(proto::DISCOVERY_PORT),
            wait: peers::DISCOVERY_WAIT,
        })
    }

    /// Peers that proved they have this exact version.
    pub async fn find(&self, version_id: &str, manifest: &Manifest) -> Option<Arc<Peers>> {
        if !proto::valid_version_id(version_id) {
            return None;
        }
        let key = Key::derive(&self.server_url, version_id, manifest);
        let group = proto::group(&self.server_url);
        let found = peers::discover(
            &group,
            version_id,
            &key,
            &self.instance,
            &self.targets,
            self.wait,
        )
        .await;
        if !found.is_empty() {
            log::info!(
                "downloading {version_id} from {} PC(s) on the network",
                found.len()
            );
        }
        Peers::new(version_id, key, found)
    }
}

pub fn status(app: &AppHandle) -> Status {
    app.state::<Lan>().status.lock().clone()
}

/// Starts, restarts or stops sharing to match the settings. Call on start and
/// after the settings change.
pub fn apply(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { reconcile(&app).await });
}

async fn reconcile(app: &AppHandle) {
    let lan = app.state::<Lan>();
    let s = app.state::<AppState>().settings();
    let want = s.lan_share.then_some(s.lan_port);
    let mut running = lan.sharing.lock().await;
    match (running.as_ref().map(|(_, port)| *port), want) {
        (Some(have), Some(want)) if have == want => return,
        (None, None) => return,
        _ => {}
    }
    if running.take().is_some() {
        // Let the old sockets close before binding again.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let mut status = Status::default();
    if let Some(port) = want {
        let catalog = Arc::new(AppCatalog {
            app: app.clone(),
            instance: lan.instance.clone(),
        });
        match server::start(catalog, port, Some(proto::DISCOVERY_PORT)).await {
            Ok(sharing) => {
                log::info!(
                    "sharing installed games on the network (port {})",
                    sharing.port
                );
                status.sharing = true;
                status.port = Some(sharing.port);
                *running = Some((sharing, port));
            }
            Err(e) => {
                log::warn!("can't share games on the network: {e}");
                status.error = Some(format!("Couldn't start sharing: {e}"));
            }
        }
    }
    *lan.status.lock() = status;
}

/// Keeps a finished version's manifest so it can be shared.
pub fn remember(app: &AppHandle, server_url: &str, version_id: &str, manifest: &Manifest) {
    let state = app.state::<AppState>();
    if let Err(e) = share::save(&state.paths.data, server_url, version_id, manifest) {
        log::warn!("couldn't keep the manifest of {version_id} for sharing: {e}");
    }
    app.state::<Lan>().offers.lock().remove(version_id);
}

/// Fetches manifests for installed versions that don't have one kept (games
/// installed before sharing existed), and drops those no longer installed.
pub fn start_backfill(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(BACKFILL_DELAY).await;
        let state = app.state::<AppState>();
        let Ok(api) = state.api() else { return };
        let server = api.server().to_string();
        let installed: Vec<String> = state
            .installs
            .lock()
            .all()
            .filter(|r| r.pending.is_none())
            .filter_map(|r| r.version.as_ref().map(|v| v.id.clone()))
            .collect();
        let data = state.paths.data.clone();
        share::prune(
            &data,
            &installed.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        if !state.settings().lan_share {
            return;
        }
        for vid in installed.iter().filter(|v| proto::valid_version_id(v)) {
            let kept = share::load(&data, vid).is_some_and(|s| s.server_url == server);
            if kept {
                continue;
            }
            match api.manifest(vid).await {
                Ok(r) => remember(&app, &server, vid, &r.manifest),
                Err(e) => log::info!("couldn't fetch the manifest of {vid} for sharing: {e}"),
            }
        }
    });
}

struct AppCatalog {
    app: AppHandle,
    instance: String,
}

impl AppCatalog {
    fn server_url(&self) -> Option<String> {
        let state = self.app.state::<AppState>();
        if !state.settings().lan_share {
            return None;
        }
        Some(state.api().ok()?.server().to_string())
    }
}

impl Catalog for AppCatalog {
    fn group(&self) -> Option<String> {
        self.server_url().map(|s| proto::group(&s))
    }

    fn offer(&self, version_id: &str) -> Option<Offer> {
        let server = self.server_url()?;
        let state = self.app.state::<AppState>();
        // Fully installed only: no download, update or repair in progress.
        let dir = state
            .installs
            .lock()
            .all()
            .find(|r| r.pending.is_none() && r.version.as_ref().is_some_and(|v| v.id == version_id))
            .map(|r| r.install_dir.clone())?;
        let lan = self.app.state::<Lan>();
        let cached = lan
            .offers
            .lock()
            .get(version_id)
            .filter(|c| c.server_url == server)
            .cloned();
        let cached = match cached {
            Some(c) => c,
            None => {
                let stored = share::load(&state.paths.data, version_id)
                    .filter(|s| s.server_url == server)?;
                let c = Arc::new(Cached {
                    key: Key::derive(&server, version_id, &stored.manifest),
                    index: Arc::new(BlobIndex::new(&stored.manifest)),
                    server_url: server,
                });
                lan.offers.lock().insert(version_id.into(), c.clone());
                c
            }
        };
        Some(Offer {
            key: cached.key.clone(),
            dir,
            index: cached.index.clone(),
        })
    }

    fn upload_limit(&self) -> u64 {
        u64::from(
            self.app
                .state::<AppState>()
                .settings()
                .lan_upload_limit_mbps,
        ) * 1_000_000
    }

    fn instance(&self) -> &str {
        &self.instance
    }
}
