//! Everything the app keeps in memory, plus where it lives on disk.

use std::path::PathBuf;

use parking_lot::{Mutex, RwLock};
use tauri::{AppHandle, Manager};

use crate::{
    api::{normalize_server_url, ApiClient},
    auth,
    downloads::Downloads,
    error::{Error, Result},
    fsutil,
    installs::InstallDb,
    launcher::Running,
    library::LibraryCache,
    pairing::Pairing,
    settings::Settings,
};

pub struct AppPaths {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

impl AppPaths {
    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }
    pub fn installs(&self) -> PathBuf {
        self.data.join("installs.json")
    }
    pub fn library(&self) -> PathBuf {
        self.data.join("library.json")
    }
    pub fn cloud_saves(&self) -> PathBuf {
        self.data.join("cloud_saves.json")
    }
    pub fn pending_playtime(&self) -> PathBuf {
        self.data.join("pending_playtime.json")
    }
    pub fn journal(&self, game_id: &str) -> PathBuf {
        // Hash the id so it is always a safe file name.
        let key = &fsutil::sha256_hex(game_id.as_bytes())[..32];
        self.data.join("journals").join(format!("{key}.journal"))
    }
    /// Extra Proton builds the user drops in (alongside Steam's own folders).
    pub fn compat_tools(&self) -> PathBuf {
        self.data.join("compatibilitytools.d")
    }
    pub fn artwork(&self) -> PathBuf {
        self.cache.join("artwork")
    }
}

pub struct AppState {
    pub paths: AppPaths,
    settings: RwLock<Settings>,
    session: RwLock<Option<ApiClient>>,
    pub installs: Mutex<InstallDb>,
    pub library: Mutex<LibraryCache>,
    pub downloads: Downloads,
    pub auto_update: crate::auto_update::Store,
    pub running: Running,
    pub uploads: crate::uploads::Uploads,
    pub cloud: crate::cloudsaves::CloudSaves,
    pub moving: crate::moves::Moving,
    pub pairing: Mutex<Option<Pairing>>,
    /// Serializes access to the pending-playtime file.
    pub playtime_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn load(app: &AppHandle) -> Result<Self> {
        let p = app.path();
        let paths = AppPaths {
            config: p.app_config_dir()?,
            data: p.app_data_dir()?,
            cache: p.app_cache_dir()?,
        };
        let settings = Settings::load(&paths.settings());
        crate::emulators::set_overrides(settings.emulators.clone());
        let session = settings.server_url.as_deref().and_then(restore_session);
        let downloads = Downloads::default();
        downloads.limit.set(settings.download_limit);
        Ok(Self {
            installs: Mutex::new(InstallDb::load(paths.installs())),
            library: Mutex::new(fsutil::read_json_or_default(&paths.library())),
            settings: RwLock::new(settings),
            session: RwLock::new(session),
            downloads,
            auto_update: crate::auto_update::Store::load(paths.data.join("auto_update.json")),
            running: Running::default(),
            uploads: Default::default(),
            cloud: crate::cloudsaves::CloudSaves::load(&paths.cloud_saves()),
            moving: Default::default(),
            pairing: Mutex::new(None),
            playtime_lock: tokio::sync::Mutex::new(()),
            paths,
        })
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    pub fn update_settings(&self, f: impl FnOnce(&mut Settings) -> Result<()>) -> Result<Settings> {
        let mut s = self.settings.write();
        let mut next = s.clone();
        f(&mut next)?;
        fsutil::write_json_atomic(&self.paths.settings(), &next)?;
        *s = next.clone();
        Ok(next)
    }

    /// The signed-in API client.
    pub fn api(&self) -> Result<ApiClient> {
        self.session.read().clone().ok_or(Error::NotSignedIn)
    }

    pub fn set_session(&self, client: ApiClient) {
        *self.session.write() = Some(client);
    }

    /// Drops the token locally (keychain + memory). Installed games stay.
    pub fn forget_session(&self) {
        if let Some(client) = self.session.write().take() {
            if let Err(e) = auth::delete(client.server().as_str()) {
                log::warn!("could not remove token from keychain: {e}");
            }
        }
    }

    pub fn save_library(&self) -> Result<()> {
        let lib = self.library.lock();
        Ok(fsutil::write_json_atomic(&self.paths.library(), &*lib)?)
    }
}

fn restore_session(server: &str) -> Option<ApiClient> {
    let url = normalize_server_url(server).ok()?;
    match auth::load(url.as_str()) {
        Ok(Some(token)) => ApiClient::new(&url, Some(token)).ok(),
        Ok(None) => None,
        Err(e) => {
            log::warn!("could not read token from keychain: {e}");
            None
        }
    }
}
