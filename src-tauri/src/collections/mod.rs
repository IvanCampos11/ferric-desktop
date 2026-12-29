//! Favourites and collections (server capability `collections`).
//!
//! The server is the truth. `collections.json` keeps its last answer plus the
//! changes it hasn't taken yet, so the lists can be read and edited offline.
//! A sync sends the queued changes in the order they were made, then reads
//! everything again. What the UI sees is the cached answer with the queue
//! applied on top.
//!
//! Emits `collections:changed` after a sync and `collections:problem` (a
//! message) when the server refuses a change because a limit is reached.

pub mod commands;

use std::{path::PathBuf, time::Duration};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    api::{cap, ApiClient, Collection, CollectionLimits},
    error::{Error, Result},
    fsutil,
    state::AppState,
};

/// The built-in list: always there, always first, never renamed or deleted.
pub const FAVOURITES: &str = "favourites";

/// How often queued changes are tried again.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    /// Create or rename.
    Put {
        id: String,
        name: String,
    },
    Delete {
        id: String,
    },
    Add {
        id: String,
        game_id: String,
    },
    Remove {
        id: String,
        game_id: String,
    },
}

/// Whose lists these are. Queued changes are never sent for anyone else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Owner {
    server: String,
    user: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Db {
    owner: Option<Owner>,
    /// The server listed the capability last time it was asked.
    supported: bool,
    collections: Vec<Collection>,
    limits: CollectionLimits,
    queue: Vec<Change>,
}

// What the UI renders.
#[derive(Debug, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CollectionsView {
    // False hides favourites and collections altogether.
    pub supported: bool,
    // Favourites first, then by name.
    pub collections: Vec<Collection>,
    pub limits: CollectionLimits,
    // Changes the server hasn't taken yet.
    pub pending: u32,
}

pub struct Collections {
    path: PathBuf,
    db: Mutex<Db>,
    /// One sync at a time; only the sync takes changes off the queue.
    syncing: tokio::sync::Mutex<()>,
}

impl Collections {
    pub fn load(path: PathBuf) -> Self {
        Self {
            db: Mutex::new(fsutil::read_json_or_default(&path)),
            path,
            syncing: Default::default(),
        }
    }

    /// The lists for the server at `server`, queued changes included.
    pub fn view(&self, server: Option<&str>) -> CollectionsView {
        let db = self.db.lock();
        let ours = db
            .owner
            .as_ref()
            .is_some_and(|o| Some(o.server.as_str()) == server);
        let supported = ours && db.supported;
        CollectionsView {
            supported,
            collections: if supported { current(&db) } else { Vec::new() },
            limits: db.limits,
            pending: if supported { db.queue.len() as u32 } else { 0 },
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.db.lock().queue.is_empty()
    }

    /// Checks a change against what the player sees and queues it.
    pub fn change(&self, change: Change) -> Result<()> {
        let mut db = self.db.lock();
        if !db.supported {
            return Err(Error::invalid("This server doesn't support collections."));
        }
        let change = check(change, &current(&db), &db.limits)?;
        db.queue.push(change);
        self.save(&db)
    }

    /// Sends the queued changes, then reads the lists again. Messages about
    /// refused changes land in `problems`, also when the sync fails later on.
    pub async fn sync(&self, api: &ApiClient, problems: &mut Vec<String>) -> Result<()> {
        let _one = self.syncing.lock().await;
        let me = api.me().await?;
        let supported = me
            .server
            .and_then(|s| s.capabilities)
            .is_some_and(|c| c.iter().any(|c| c == cap::COLLECTIONS));
        let owner = Owner {
            server: api.server().to_string(),
            user: me.user.and_then(|u| u.id).unwrap_or_default(),
        };
        {
            let mut db = self.db.lock();
            if db.owner.as_ref() != Some(&owner) {
                *db = Db {
                    owner: Some(owner),
                    ..Db::default()
                };
            }
            db.supported = supported;
            self.save(&db)?;
        }
        if !supported {
            return Ok(());
        }

        loop {
            let Some(change) = self.db.lock().queue.first().cloned() else {
                break;
            };
            let accepted = match send(api, &change).await {
                Ok(()) => true,
                // The server will never take these: drop them.
                Err(Error::Api {
                    status: status @ (400 | 404 | 409),
                    message,
                    ..
                }) => {
                    log::warn!("the server refused a collection change ({status}): {message}");
                    if status == 409 {
                        problems.push(message);
                    }
                    false
                }
                // Signed out, server trouble or no answer: try again later.
                Err(e) => return Err(e),
            };
            let mut db = self.db.lock();
            db.queue.remove(0);
            if accepted {
                apply(&mut db.collections, &change);
            }
            self.save(&db)?;
        }

        let list = api.collections().await?;
        let mut db = self.db.lock();
        db.collections = list.collections;
        db.limits = list.limits;
        self.save(&db)
    }

    fn save(&self, db: &Db) -> Result<()> {
        Ok(fsutil::write_json_atomic(&self.path, db)?)
    }
}

async fn send(api: &ApiClient, change: &Change) -> Result<()> {
    match change {
        Change::Put { id, name } => api.put_collection(id, name).await,
        Change::Delete { id } => api.delete_collection(id).await,
        Change::Add { id, game_id } => api.add_to_collection(id, game_id).await,
        Change::Remove { id, game_id } => api.remove_from_collection(id, game_id).await,
    }
}

/// The server's last answer with the queue applied, in display order.
fn current(db: &Db) -> Vec<Collection> {
    let mut lists = db.collections.clone();
    if !lists.iter().any(|c| c.id == FAVOURITES) {
        lists.push(Collection {
            id: FAVOURITES.into(),
            name: "Favourites".into(),
            game_ids: Vec::new(),
        });
    }
    for change in &db.queue {
        apply(&mut lists, change);
    }
    lists.sort_by_cached_key(|c| (c.id != FAVOURITES, c.name.to_lowercase()));
    lists
}

fn apply(lists: &mut Vec<Collection>, change: &Change) {
    match change {
        Change::Put { id, name } => match lists.iter_mut().find(|c| &c.id == id) {
            Some(c) => c.name = name.clone(),
            None => lists.push(Collection {
                id: id.clone(),
                name: name.clone(),
                game_ids: Vec::new(),
            }),
        },
        Change::Delete { id } => lists.retain(|c| &c.id != id),
        Change::Add { id, game_id } => {
            if let Some(c) = lists.iter_mut().find(|c| &c.id == id) {
                if !c.game_ids.contains(game_id) {
                    c.game_ids.push(game_id.clone());
                }
            }
        }
        Change::Remove { id, game_id } => {
            if let Some(c) = lists.iter_mut().find(|c| &c.id == id) {
                c.game_ids.retain(|g| g != game_id);
            }
        }
    }
}

/// The server's rules, applied up front so the player hears about them even
/// while offline. Returns the change with its name trimmed.
fn check(change: Change, lists: &[Collection], limits: &CollectionLimits) -> Result<Change> {
    let find = |id: &str| {
        lists
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| Error::invalid("That collection no longer exists."))
    };
    match change {
        Change::Put { id, name } => {
            if id == FAVOURITES {
                return Err(Error::invalid("Favourites can't be renamed."));
            }
            let name = name.trim().to_string();
            let max = limits.max_name_length as usize;
            if name.is_empty() || name.chars().count() > max || name.chars().any(char::is_control) {
                return Err(Error::invalid(format!(
                    "A collection name must be 1–{max} characters."
                )));
            }
            let custom = lists.iter().filter(|c| c.id != FAVOURITES).count();
            if find(&id).is_err() && custom >= limits.max_collections as usize {
                return Err(Error::invalid(format!(
                    "You already have {custom} collections, the most this server allows."
                )));
            }
            Ok(Change::Put { id, name })
        }
        Change::Delete { id } => {
            if id == FAVOURITES {
                return Err(Error::invalid("Favourites can't be deleted."));
            }
            Ok(Change::Delete { id })
        }
        Change::Add { id, game_id } => {
            let c = find(&id)?;
            if !c.game_ids.contains(&game_id)
                && c.game_ids.len() >= limits.max_games_per_collection as usize
            {
                return Err(Error::invalid("That collection is full."));
            }
            Ok(Change::Add { id, game_id })
        }
        Change::Remove { id, game_id } => {
            find(&id)?;
            Ok(Change::Remove { id, game_id })
        }
    }
}

/// Syncs with the server if signed in and tells the UI what came of it.
pub async fn refresh(app: &AppHandle) {
    let state = app.state::<AppState>();
    let Ok(api) = state.api() else { return };
    let mut problems = Vec::new();
    match app.state::<Collections>().sync(&api, &mut problems).await {
        Ok(()) => {}
        Err(Error::Unauthorized) => {
            state.forget_session();
            let _ = app.emit("session:expired", ());
        }
        Err(e) => log::info!("collections not synced: {e}"),
    }
    for message in problems {
        let _ = app.emit("collections:problem", message);
    }
    let _ = app.emit("collections:changed", ());
}

/// Loads the saved lists and keeps retrying queued changes. Call after
/// `AppState` is managed.
pub fn start(app: AppHandle) {
    let path = app.state::<AppState>().paths.data.join("collections.json");
    app.manage(Collections::load(path));
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(RETRY).await;
            if app.state::<Collections>().has_pending() {
                refresh(&app).await;
            }
        }
    });
}

#[cfg(test)]
mod tests;
