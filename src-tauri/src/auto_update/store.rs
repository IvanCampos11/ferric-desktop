//! `<data>/auto_update.json`: each game's own choice, and what not to try.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::{error::Result, fsutil};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameState {
    /// This game's own choice; `None` follows Settings.
    pub enabled: Option<bool>,
    /// A version not to update to on our own: it failed, or the player
    /// paused or removed it.
    pub skipped: Option<String>,
    /// The version an automatic update is bringing the game to. Still set
    /// after quitting midway, so it can carry on.
    pub started: Option<String>,
}

pub struct Store {
    path: PathBuf,
    games: Mutex<BTreeMap<String, GameState>>,
    /// When an automatic update last failed, since Ferric started.
    last_failure: Mutex<Option<Instant>>,
}

impl Store {
    pub fn load(path: PathBuf) -> Self {
        let games = Mutex::new(fsutil::read_json_or_default(&path));
        Self {
            path,
            games,
            last_failure: Mutex::new(None),
        }
    }

    pub fn failed(&self) {
        *self.last_failure.lock() = Some(Instant::now());
    }

    pub fn failed_within(&self, time: Duration) -> bool {
        self.last_failure.lock().is_some_and(|t| t.elapsed() < time)
    }

    pub fn get(&self, game_id: &str) -> GameState {
        self.games.lock().get(game_id).cloned().unwrap_or_default()
    }

    /// Whether any game has its own "on".
    pub fn any_on(&self) -> bool {
        self.games.lock().values().any(|g| g.enabled == Some(true))
    }

    pub fn update(&self, game_id: &str, f: impl FnOnce(&mut GameState)) -> Result<()> {
        let mut games = self.games.lock();
        let before = games.get(game_id).cloned().unwrap_or_default();
        let mut next = before.clone();
        f(&mut next);
        if next == before {
            return Ok(());
        }
        if next == GameState::default() {
            games.remove(game_id);
        } else {
            games.insert(game_id.to_string(), next);
        }
        Ok(fsutil::write_json_atomic(&self.path, &*games)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auto_update.json");
        let s = Store::load(path.clone());
        assert_eq!(s.get("g"), GameState::default(), "nothing is on by default");
        assert!(!s.any_on());
        s.update("g", |g| g.enabled = Some(true)).unwrap();
        assert!(Store::load(path.clone()).any_on());
        s.update("g", |g| g.enabled = None).unwrap();
        assert_eq!(Store::load(path).get("g"), GameState::default());
    }
}
