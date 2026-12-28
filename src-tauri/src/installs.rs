//! What's installed where, persisted as `installs.json`. Every install folder
//! also gets a marker file so uninstall can never delete a folder Ferric
//! didn't create.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    api::{Game, Version},
    downloads::Kind,
    error::{Error, Result},
    fsutil, paths,
};

pub const MARKER: &str = ".ferric-install";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRecord {
    /// Snapshot of the game so installed games show up offline.
    pub game: Game,
    pub install_dir: PathBuf,
    /// The fully installed version. `None` until the first install finishes.
    pub version: Option<Version>,
    /// An install/update/verify that started but hasn't finished. While set,
    /// the files on disk may be a mix of versions, so the game can't launch.
    pub pending: Option<Pending>,
    /// The user picked a specific (non-current) version; don't offer updates.
    #[serde(default)]
    pub pinned: bool,
    /// `setup_command` still has to run before the first launch.
    #[serde(default)]
    pub needs_setup: bool,
    /// Windows builds on Linux: the compatibility tool for this game
    /// (`None` = the default from Settings).
    #[serde(default)]
    pub compat_tool: Option<String>,
    /// Windows builds on Linux: the game's Proton/Wine prefix. Fixed once set,
    /// because it holds the game's saves.
    #[serde(default)]
    pub prefix_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub target: Version,
    pub kind: Kind,
    /// For updates: the version the files on disk started from.
    pub from: Option<String>,
}

pub struct InstallDb {
    path: PathBuf,
    records: BTreeMap<String, InstallRecord>,
}

impl InstallDb {
    pub fn load(path: PathBuf) -> Self {
        let records = fsutil::read_json_or_default(&path);
        Self { path, records }
    }

    pub fn get(&self, game_id: &str) -> Option<&InstallRecord> {
        self.records.get(game_id)
    }

    pub fn all(&self) -> impl Iterator<Item = &InstallRecord> {
        self.records.values()
    }

    pub fn put(&mut self, record: InstallRecord) -> Result<()> {
        self.records.insert(record.game.id.clone(), record);
        self.save()
    }

    pub fn update(&mut self, game_id: &str, f: impl FnOnce(&mut InstallRecord)) -> Result<()> {
        if let Some(r) = self.records.get_mut(game_id) {
            f(r);
            self.save()?;
        }
        Ok(())
    }

    pub fn remove(&mut self, game_id: &str) -> Result<()> {
        if self.records.remove(game_id).is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Keeps the stored game metadata fresh (title, artwork, save paths).
    pub fn refresh_metadata(&mut self, games: &[Game]) -> Result<()> {
        let mut changed = false;
        for g in games {
            if let Some(r) = self.records.get_mut(&g.id) {
                if r.game != *g {
                    r.game = g.clone();
                    changed = true;
                }
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        Ok(fsutil::write_json_atomic(&self.path, &self.records)?)
    }
}

/// Picks and creates a fresh folder for a game inside the library.
pub fn allocate_install_dir(library: &Path, game: &Game) -> Result<PathBuf> {
    let base = paths::folder_name(game.slug.as_deref().unwrap_or(game.display_title()));
    let mut dir = library.join(&base);
    let mut n = 2;
    // Never reuse a folder that already has content we don't own.
    while dir.exists() && !owned_by(&dir, &game.id) && !is_empty_dir(&dir) {
        dir = library.join(format!("{base}-{n}"));
        n += 1;
    }
    fs::create_dir_all(&dir)?;
    write_marker(&dir, &game.id)?;
    Ok(dir)
}

pub fn write_marker(dir: &Path, game_id: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    let marker = dir.join(MARKER);
    if !owned_by(dir, game_id) {
        fs::write(marker, game_id)?;
    }
    Ok(())
}

pub fn owned_by(dir: &Path, game_id: &str) -> bool {
    fs::read_to_string(dir.join(MARKER)).is_ok_and(|s| s.trim() == game_id)
}

pub fn is_empty_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none())
}

/// Deletes an install folder, but only if its marker says it belongs to
/// `game_id`. A folder that's already gone is fine.
pub fn remove_install_dir(dir: &Path, game_id: &str) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    if !owned_by(dir, game_id) {
        return Err(Error::invalid(format!(
            "{} doesn't look like a Ferric install folder, so it was left alone. Delete it manually if you no longer need it.",
            dir.display()
        )));
    }
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: &str, slug: &str) -> Game {
        serde_json::from_value(serde_json::json!({ "id": id, "slug": slug })).unwrap()
    }

    #[test]
    fn allocates_unique_folders_and_guards_removal() {
        let lib = tempfile::tempdir().unwrap();
        // A pre-existing folder with someone else's files.
        fs::create_dir_all(lib.path().join("celeste")).unwrap();
        fs::write(lib.path().join("celeste/notes.txt"), "mine").unwrap();

        let dir = allocate_install_dir(lib.path(), &game("g1", "celeste")).unwrap();
        assert_eq!(dir, lib.path().join("celeste-2"));

        assert!(remove_install_dir(&lib.path().join("celeste"), "g1").is_err());
        assert!(remove_install_dir(&dir, "other").is_err());
        remove_install_dir(&dir, "g1").unwrap();
        assert!(!dir.exists());
    }
}
