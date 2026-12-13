//! Copies a game's saves out of another launcher's Wine prefix into the
//! prefix Ferric will use, so progress survives the move.
//!
//! Nothing is ever overwritten: files that already exist in Ferric's prefix
//! are skipped (and counted), and the old prefix is left untouched.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use crate::{
    api::Game,
    saves::{self, SaveContext},
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Copied {
    pub files: u64,
    pub skipped: u64,
}

/// Save locations of `from.platform` that exist under `from`, as
/// `(template, path)`. Locations inside the game folder move with it.
pub fn found(game: &Game, from: &SaveContext) -> Vec<(String, PathBuf)> {
    templates(game, &from.platform)
        .filter_map(|t| {
            let src = saves::resolve(t, from)?;
            let (dir, _) = split_at_glob(&src);
            dir.exists().then(|| (t.to_string(), dir))
        })
        .collect()
}

pub fn copy(game: &Game, from: &SaveContext, to: &SaveContext) -> io::Result<Copied> {
    let mut copied = Copied::default();
    for t in templates(game, &from.platform) {
        let (Some(src), Some(dst)) = (saves::resolve(t, from), saves::resolve(t, to)) else {
            continue;
        };
        let (src_dir, trailing) = split_at_glob(&src);
        let dst_dir = strip_components(&dst, trailing);
        if src_dir.is_file() {
            copy_file(&src_dir, &dst_dir, &mut copied)?;
        } else if src_dir.is_dir() {
            copy_tree(&src_dir, &dst_dir, &mut copied)?;
        }
    }
    Ok(copied)
}

fn templates<'a>(game: &'a Game, platform: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    game.save_locations
        .iter()
        .filter(move |s| s.platform == platform)
        .map(|s| s.path.as_str())
        .filter(|t| !t.trim_start().to_ascii_lowercase().starts_with("{game}"))
}

/// The longest leading part of `path` without wildcards, and how many
/// components were cut off after it.
fn split_at_glob(path: &Path) -> (PathBuf, usize) {
    let parts: Vec<Component<'_>> = path.components().collect();
    let first_glob = parts
        .iter()
        .position(|c| c.as_os_str().to_string_lossy().contains(['*', '?', '[']));
    match first_glob {
        Some(i) => (parts[..i].iter().collect(), parts.len() - i),
        None => (path.to_path_buf(), 0),
    }
}

fn strip_components(path: &Path, n: usize) -> PathBuf {
    let parts: Vec<Component<'_>> = path.components().collect();
    parts[..parts.len().saturating_sub(n)].iter().collect()
}

fn copy_file(src: &Path, dst: &Path, copied: &mut Copied) -> io::Result<()> {
    if dst.exists() {
        copied.skipped += 1;
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dst)?;
    copied.files += 1;
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path, copied: &mut Copied) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        // `file_type` doesn't follow symlinks; links are skipped.
        let ft = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_tree(&entry.path(), &to, copied)?;
        } else if ft.is_file() {
            copy_file(&entry.path(), &to, copied)?;
        }
    }
    Ok(())
}

/// The Windows user whose profile holds the saves in a foreign prefix:
/// the Linux user name if it exists, else `steamuser`, else the first one.
pub fn prefix_user(prefix: &Path) -> String {
    let mut users: Vec<String> = fs::read_dir(prefix.join("drive_c/users"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|u| u != "Public")
                .collect()
        })
        .unwrap_or_default();
    users.sort();
    let linux = std::env::var("USER").unwrap_or_default();
    for want in [linux.as_str(), "steamuser"] {
        if !want.is_empty() && users.iter().any(|u| u == want) {
            return want.to_string();
        }
    }
    users.into_iter().next().unwrap_or(linux)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saves::SaveEnv;

    fn game() -> Game {
        serde_json::from_value(serde_json::json!({
            "id": "g1",
            "slug": "demo",
            "save_locations": [
                { "platform": "windows", "path": "{AppData}\\Demo Studio\\Demo\\*.sav" },
                { "platform": "windows", "path": "{userprofile\\Documents}\\Demo\\settings.ini" },
                { "platform": "windows", "path": "{game}\\saves" },
                { "platform": "linux", "path": "{xdgdatahome}/demo" }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn copies_saves_between_prefixes_without_overwriting() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        let roaming = old
            .path()
            .join("drive_c/users/me/AppData/Roaming/Demo Studio/Demo");
        fs::create_dir_all(&roaming).unwrap();
        fs::write(roaming.join("slot1.sav"), "a").unwrap();
        fs::write(roaming.join("slot2.sav"), "b").unwrap();
        let docs = old.path().join("drive_c/users/me/Documents/Demo");
        fs::create_dir_all(&docs).unwrap();
        fs::write(docs.join("settings.ini"), "x").unwrap();

        let from = SaveContext {
            platform: "windows".into(),
            install_dir: None,
            env: SaveEnv::Wine {
                prefix: old.path().to_path_buf(),
                user: "me".into(),
            },
        };
        let to = SaveContext {
            platform: "windows".into(),
            install_dir: None,
            env: SaveEnv::Prefix {
                root: new.path().to_path_buf(),
                user: "steamuser".into(),
            },
        };
        assert_eq!(found(&game(), &from).len(), 2);

        // One save already exists on the Ferric side and must not be replaced.
        let new_roaming = new
            .path()
            .join("pfx/drive_c/users/steamuser/AppData/Roaming/Demo Studio/Demo");
        fs::create_dir_all(&new_roaming).unwrap();
        fs::write(new_roaming.join("slot1.sav"), "newer").unwrap();

        let c = copy(&game(), &from, &to).unwrap();
        assert_eq!(
            c,
            Copied {
                files: 2,
                skipped: 1
            }
        );
        assert_eq!(
            fs::read_to_string(new_roaming.join("slot1.sav")).unwrap(),
            "newer"
        );
        assert_eq!(
            fs::read_to_string(new_roaming.join("slot2.sav")).unwrap(),
            "b"
        );
        assert!(new
            .path()
            .join("pfx/drive_c/users/steamuser/Documents/Demo/settings.ini")
            .is_file());
    }

    #[test]
    fn splits_paths_at_the_first_wildcard() {
        let (dir, n) = split_at_glob(Path::new("/a/b/*.sav"));
        assert_eq!((dir, n), (PathBuf::from("/a/b"), 1));
        let (dir, n) = split_at_glob(Path::new("/a/b/c.ini"));
        assert_eq!((dir, n), (PathBuf::from("/a/b/c.ini"), 0));
        assert_eq!(
            strip_components(Path::new("/x/y/*.sav"), 1),
            PathBuf::from("/x/y")
        );
    }
}
