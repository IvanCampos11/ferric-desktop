//! Checks whether a folder really holds a version of a game from the server,
//! and what taking it over would mean (what's missing, what would be removed).
//! Pure functions over a file listing, so they can be tested without a server.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use globset::GlobSet;

use crate::{
    api::Manifest,
    error::{Error, Result},
    installs, paths,
};

/// Never walk more than this many files looking for a game.
const MAX_FILES: usize = 400_000;

/// `/`-separated relative path → size. Names that aren't valid text can't be
/// part of a manifest, so they're kept as extras under a lossy name.
pub type Listing = BTreeMap<String, u64>;

pub fn list(dir: &Path) -> Result<Listing> {
    let mut out = Listing::new();
    walk(dir, "", &mut out)?;
    Ok(out)
}

fn walk(dir: &Path, rel: &str, out: &mut Listing) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if rel.is_empty() {
            name
        } else {
            format!("{rel}/{name}")
        };
        // `file_type` doesn't follow symlinks; links are neither walked nor counted.
        let ft = entry.file_type()?;
        if ft.is_dir() {
            walk(&entry.path(), &path, out)?;
        } else if ft.is_file() {
            out.insert(path, entry.metadata()?.len());
            if out.len() > MAX_FILES {
                return Err(Error::invalid(
                    "That folder has far too many files to be a single game. Pick the game's own folder.",
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    pub total_files: u64,
    pub total_bytes: u64,
    /// Files present with the right size (contents are checked later).
    pub matched_files: u64,
    pub matched_bytes: u64,
    /// Bytes of files that are missing or the wrong size: at least this
    /// much will be downloaded.
    pub fetch_bytes: u64,
    /// Files that aren't part of the version and aren't saves: verifying
    /// removes them.
    pub extras: Vec<String>,
}

impl Comparison {
    /// Share of the version's bytes already here, 0–100.
    pub fn percent(&self) -> u64 {
        let by_bytes = (100 * self.matched_bytes).checked_div(self.total_bytes);
        let by_files = (100 * self.matched_files).checked_div(self.total_files);
        by_bytes.or(by_files).unwrap_or(0)
    }
}

pub fn compare(manifest: &Manifest, local: &Listing, protected: &GlobSet) -> Comparison {
    let mut c = Comparison::default();
    let mut wanted = std::collections::HashSet::new();
    for f in &manifest.files {
        c.total_files += 1;
        c.total_bytes += f.size;
        wanted.insert(f.path.as_str());
        match local.get(&f.path) {
            Some(&size) if size == f.size => {
                c.matched_files += 1;
                c.matched_bytes += f.size;
            }
            _ => c.fetch_bytes += f.size,
        }
    }
    c.extras = local
        .keys()
        .filter(|p| {
            !wanted.contains(p.as_str())
                && p.as_str() != installs::MARKER
                && !protected.is_match(Path::new(p.as_str()))
        })
        .cloned()
        .collect();
    c
}

/// Folders to try as the game's root: the one picked, its subfolders (in case
/// the game sits one level down) and a few parents (in case a subfolder was
/// picked). Returns the first where the version's launch program exists.
pub fn find_root(picked: &Path, launch_command: Option<&str>) -> Option<PathBuf> {
    let line = launch_command.map(str::trim).filter(|l| !l.is_empty())?;
    let has_program = |root: &Path| {
        crate::launcher::split_command(line, |p| {
            paths::safe_relative(p).is_ok_and(|rel| root.join(rel).is_file())
        })
        .and_then(|(program, _)| paths::safe_relative(&program).ok())
        .is_some_and(|rel| root.join(rel).is_file())
    };
    let mut tries = vec![picked.to_path_buf()];
    if let Ok(entries) = fs::read_dir(picked) {
        tries.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .take(64)
                .map(|e| e.path()),
        );
    }
    tries.extend(picked.ancestors().skip(1).take(3).map(Path::to_path_buf));
    tries.into_iter().find(|root| has_program(root))
}

/// Folders that must never be taken over (verifying would delete what isn't
/// part of the game). `owned` are the other games' install folders.
pub fn check_root(
    root: &Path,
    game_id: &str,
    protected_dirs: &[PathBuf],
    owned: &[PathBuf],
) -> Result<()> {
    let too_broad = root.parent().is_none()
        || dirs::home_dir().is_some_and(|h| h.as_path() == root || h.starts_with(root));
    if too_broad {
        return Err(Error::invalid(format!(
            "{} is too broad to hand over to Ferric. Pick the game's own folder.",
            root.display()
        )));
    }
    for p in protected_dirs {
        if root == p.as_path() || p.starts_with(root) {
            return Err(Error::invalid(format!(
                "{} contains Ferric's own folders. Pick the game's own folder.",
                root.display()
            )));
        }
    }
    for o in owned {
        if root == o.as_path() || root.starts_with(o) || o.starts_with(root) {
            return Err(Error::invalid(format!(
                "{} overlaps another game Ferric manages ({}).",
                root.display(),
                o.display()
            )));
        }
    }
    if let Ok(owner) = fs::read_to_string(root.join(installs::MARKER)) {
        if owner.trim() != game_id {
            return Err(Error::invalid(
                "That folder belongs to another Ferric game.",
            ));
        }
    }
    Ok(())
}

/// The Wine prefix a folder lives in (the folder that contains `drive_c`), if any.
pub fn enclosing_prefix(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "drive_c"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

/// Whether `a` and `b` are on the same filesystem, so a move is a rename.
pub fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        use std::path::Component;
        let drive = |p: &Path| match p.components().next() {
            Some(Component::Prefix(x)) => Some(x.as_os_str().to_ascii_lowercase()),
            _ => None,
        };
        drive(a).is_some() && drive(a) == drive(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(files: &[(&str, u64)]) -> Manifest {
        serde_json::from_value(serde_json::json!({
            "format": 1,
            "chunk_size": 1024,
            "files": files.iter().map(|(p, s)| serde_json::json!({ "path": p, "size": s })).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn protected(globs: &[&str]) -> GlobSet {
        let mut b = globset::GlobSetBuilder::new();
        for g in globs {
            b.add(globset::Glob::new(g).unwrap());
        }
        b.build().unwrap()
    }

    #[test]
    fn compares_listing_with_manifest() {
        let m = manifest(&[("game.bin", 100), ("data/a.pak", 300), ("data/b.pak", 600)]);
        let local: Listing = [
            ("game.bin".to_string(), 100),
            ("data/a.pak".to_string(), 299),
            ("readme-from-installer.txt".to_string(), 5),
            ("saves/slot1.sav".to_string(), 7),
            (installs::MARKER.to_string(), 2),
        ]
        .into();
        let c = compare(&m, &local, &protected(&["saves/**"]));
        assert_eq!((c.matched_files, c.matched_bytes), (1, 100));
        assert_eq!(c.fetch_bytes, 900);
        assert_eq!(c.extras, vec!["readme-from-installer.txt".to_string()]);
        assert_eq!(c.percent(), 10);
    }

    #[test]
    fn finds_root_from_subfolder_or_parent() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Game");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/game"), "x").unwrap();
        assert_eq!(
            find_root(d.path(), Some("bin/game -windowed")),
            Some(root.clone())
        );
        assert_eq!(
            find_root(&root.join("bin"), Some("bin/game")),
            Some(root.clone())
        );
        assert_eq!(find_root(&root, Some("bin/missing")), None);
        assert_eq!(find_root(&root, None), None);
    }

    #[test]
    fn refuses_dangerous_roots() {
        let d = tempfile::tempdir().unwrap();
        let lib = d.path().join("library");
        let game = d.path().join("game");
        fs::create_dir_all(&game).unwrap();
        assert!(check_root(Path::new("/"), "g", &[], &[]).is_err());
        if let Some(h) = dirs::home_dir() {
            assert!(check_root(&h, "g", &[], &[]).is_err());
        }
        assert!(check_root(d.path(), "g", std::slice::from_ref(&lib), &[]).is_err());
        assert!(check_root(&game, "g", std::slice::from_ref(&lib), &[game.join("x")]).is_err());
        fs::write(game.join(installs::MARKER), "other").unwrap();
        assert!(check_root(&game, "g", std::slice::from_ref(&lib), &[]).is_err());
        fs::write(game.join(installs::MARKER), "g").unwrap();
        assert!(check_root(&game, "g", &[lib], &[]).is_ok());
    }

    #[test]
    fn detects_enclosing_wine_prefix() {
        let p = Path::new("/home/u/Games/demo/drive_c/Program Files/Demo");
        assert_eq!(
            enclosing_prefix(p),
            Some(PathBuf::from("/home/u/Games/demo"))
        );
        assert_eq!(enclosing_prefix(Path::new("/home/u/Games/demo")), None);
    }
}
