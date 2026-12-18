//! Resolves PCGamingWiki-style save paths (`{xdgdatahome}/Game/*.sav`).
//! Entries we can't resolve are skipped, per the API docs.
//!
//! The save locations used are the ones for the platform of the build that's
//! installed. A Windows build running through Proton or Wine uses the
//! *Windows* entries, resolved inside the game's prefix: `{appdata}` becomes
//! `<prefix>/pfx/drive_c/users/steamuser/AppData/Roaming`, and so on.

use std::{
    fs,
    path::{Path, PathBuf},
};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Serialize;

use crate::{api::Game, compat};

#[derive(Debug, Serialize)]
pub struct SaveView {
    pub template: String,
    pub resolved: Option<String>,
    /// The folder "Open" would show (the part before any wildcard), if it exists.
    pub folder: Option<String>,
}

/// Where Windows-style variables point.
#[derive(Debug, Clone)]
pub enum SaveEnv {
    /// The real OS folders of this machine.
    Native,
    /// Inside a Wine/Proton prefix.
    Prefix { root: PathBuf, user: String },
    /// Inside a plain Wine prefix laid out by another launcher (Lutris...):
    /// `prefix` is the folder that contains `drive_c` itself.
    Wine { prefix: PathBuf, user: String },
}

pub struct SaveContext {
    /// The platform of the build (`linux`, `windows`...).
    pub platform: String,
    pub install_dir: Option<PathBuf>,
    pub env: SaveEnv,
}

/// Save locations for the build's platform, resolved where possible.
pub fn views(game: &Game, ctx: &SaveContext) -> Vec<SaveView> {
    templates(game, &ctx.platform)
        .into_iter()
        .map(|path| {
            let resolved = resolve(&path, ctx);
            let folder = resolved
                .as_deref()
                .and_then(existing_folder)
                .map(|p| p.display().to_string());
            SaveView {
                template: path.clone(),
                resolved: resolved.map(|p| p.display().to_string()),
                folder,
            }
        })
        .collect()
}

/// Save location templates for a build of `platform`: the server's list for
/// PC builds, the emulator's own layout for console builds (see `emulators`).
pub fn templates(game: &Game, platform: &str) -> Vec<String> {
    if crate::emulators::is_emulated(platform) {
        return crate::emulators::save_templates(game, platform);
    }
    game.save_locations
        .iter()
        .filter(|s| s.platform == platform)
        .map(|s| s.path.clone())
        .collect()
}

/// Substitutes `{variables}`. Returns `None` if any variable is unknown here
/// (registry keys, `{uid}`, `{steam}`, other OSes' folders...).
pub fn resolve(template: &str, ctx: &SaveContext) -> Option<PathBuf> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let end = start + rest[start..].find('}')?;
        let value = lookup(&rest[start + 1..end], ctx)?;
        out.push_str(&value.display().to_string());
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    match ctx.env {
        SaveEnv::Native => Some(PathBuf::from(out)),
        // Windows paths on a Linux filesystem: fix separators and letter case.
        SaveEnv::Prefix { .. } | SaveEnv::Wine { .. } => {
            Some(match_case(Path::new(&out.replace('\\', "/"))))
        }
    }
}

fn lookup(var: &str, ctx: &SaveContext) -> Option<PathBuf> {
    let var = var.to_ascii_lowercase().replace('/', "\\");
    if var == "game" {
        return ctx.install_dir.clone();
    }
    match &ctx.env {
        SaveEnv::Native => native_lookup(&var),
        SaveEnv::Prefix { root, user } => {
            prefix_lookup(&var, &compat::wine_prefix(root).join("drive_c"), user)
        }
        SaveEnv::Wine { prefix, user } => prefix_lookup(&var, &prefix.join("drive_c"), user),
    }
}

fn prefix_lookup(var: &str, drive_c: &Path, user: &str) -> Option<PathBuf> {
    let home = drive_c.join("users").join(user);
    Some(match var {
        "userprofile" => home,
        "userprofile\\documents" => home.join("Documents"),
        "userprofile\\appdata\\locallow" => home.join("AppData/LocalLow"),
        "appdata" => home.join("AppData/Roaming"),
        "localappdata" => home.join("AppData/Local"),
        "programdata" => drive_c.join("ProgramData"),
        "public" => drive_c.join("users/Public"),
        _ => return None,
    })
}

fn native_lookup(var: &str) -> Option<PathBuf> {
    match var {
        #[cfg(windows)]
        "userprofile" => dirs::home_dir(),
        #[cfg(windows)]
        "userprofile\\documents" => dirs::document_dir(),
        #[cfg(windows)]
        "userprofile\\appdata\\locallow" => {
            dirs::home_dir().map(|h| h.join("AppData").join("LocalLow"))
        }
        #[cfg(windows)]
        "appdata" => dirs::config_dir(),
        #[cfg(windows)]
        "localappdata" => dirs::data_local_dir(),
        #[cfg(windows)]
        "programdata" => std::env::var_os("PROGRAMDATA").map(PathBuf::from),
        #[cfg(windows)]
        "public" => std::env::var_os("PUBLIC").map(PathBuf::from),
        #[cfg(target_os = "linux")]
        "linuxhome" => dirs::home_dir(),
        #[cfg(target_os = "linux")]
        "xdgdatahome" => dirs::data_dir(),
        #[cfg(target_os = "linux")]
        "xdgconfighome" => dirs::config_dir(),
        #[cfg(target_os = "macos")]
        "osxhome" => dirs::home_dir(),
        _ => None,
    }
}

/// Windows paths are case-insensitive, Linux ones aren't. Walks `path` and
/// swaps each component for an existing one that differs only in case
/// (`Saved Games` vs `saved games`). Stops at the first wildcard or missing part.
fn match_case(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut parts = path.components();
    while let Some(part) = parts.next() {
        let name = part.as_os_str().to_string_lossy();
        let candidate = out.join(part);
        if candidate.exists() || name.contains(['*', '?', '[']) {
            out = candidate;
            continue;
        }
        let found = fs::read_dir(&out).ok().and_then(|d| {
            d.flatten()
                .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&name))
        });
        match found {
            Some(e) => out.push(e.file_name()),
            None => {
                out.push(part);
                out.extend(parts);
                break;
            }
        }
    }
    out
}

/// The deepest existing folder before the first wildcard.
fn existing_folder(resolved: &Path) -> Option<PathBuf> {
    let s = resolved.to_string_lossy();
    let cut = s.find(['*', '?', '[']).unwrap_or(s.len());
    let mut p = PathBuf::from(&s[..cut]);
    if cut < s.len() {
        // "dir/prefix*" → "dir"
        p.pop();
    }
    p.ancestors()
        .find(|a| a.is_dir())
        .map(Path::to_path_buf)
        .filter(|p| p.parent().is_some())
}

/// Globs (relative to the install folder) for saves stored inside it, for a
/// build of `platform`. Repair must never delete these.
pub fn protected_globs(game: &Game, platform: &str) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for s in game
        .save_locations
        .iter()
        .filter(|s| s.platform == platform)
    {
        let Some(rest) = strip_game_prefix(&s.path) else {
            continue;
        };
        let rest = rest.trim_start_matches(['/', '\\']).replace('\\', "/");
        if rest.is_empty() {
            continue;
        }
        for pattern in [rest.clone(), format!("{rest}/**")] {
            match GlobBuilder::new(&pattern)
                .case_insensitive(platform == "windows")
                .build()
            {
                Ok(g) => {
                    set.add(g);
                }
                Err(e) => log::warn!("ignoring save glob {pattern:?}: {e}"),
            }
        }
    }
    set.build().unwrap_or_else(|_| GlobSet::empty())
}

fn strip_game_prefix(path: &str) -> Option<&str> {
    let head = path.get(..6)?;
    head.eq_ignore_ascii_case("{game}").then(|| &path[6..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::host_platform;

    fn native(dir: Option<&Path>) -> SaveContext {
        SaveContext {
            platform: host_platform().into(),
            install_dir: dir.map(Into::into),
            env: SaveEnv::Native,
        }
    }

    #[test]
    fn resolves_known_and_skips_unknown() {
        let dir = Path::new("/games/x");
        let ctx = native(Some(dir));
        assert_eq!(
            resolve("{game}/saves/*.sav", &ctx).unwrap(),
            Path::new("/games/x/saves/*.sav")
        );
        assert!(resolve("{hkcu}\\Software\\X", &ctx).is_none());
        assert!(resolve("{uid}/x", &ctx).is_none());
        assert!(resolve("{game", &ctx).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resolves_xdg() {
        let r = resolve("{XDGDataHome}/Celeste/Saves", &native(None)).unwrap();
        assert!(r.ends_with("Celeste/Saves") && !r.to_string_lossy().contains('{'));
    }

    #[test]
    fn resolves_windows_paths_inside_prefix() {
        let root = tempfile::tempdir().unwrap();
        // The prefix exists and the game created its folder in a different case.
        let roaming = root
            .path()
            .join("pfx/drive_c/users/steamuser/AppData/Roaming");
        fs::create_dir_all(roaming.join("CELESTE/Saves")).unwrap();
        let ctx = SaveContext {
            platform: "windows".into(),
            install_dir: Some("/games/celeste".into()),
            env: SaveEnv::Prefix {
                root: root.path().to_path_buf(),
                user: "steamuser".into(),
            },
        };
        assert_eq!(
            resolve("{AppData}\\Celeste\\Saves\\*.celeste", &ctx).unwrap(),
            roaming.join("CELESTE/Saves/*.celeste")
        );
        assert_eq!(
            resolve("{userprofile\\Documents}\\My Games\\X", &ctx).unwrap(),
            root.path()
                .join("pfx/drive_c/users/steamuser/Documents/My Games/X")
        );
        assert_eq!(
            resolve("{game}\\save", &ctx).unwrap(),
            Path::new("/games/celeste/save")
        );
        assert!(resolve("{hkcu}\\Software\\X", &ctx).is_none());

        let game: Game = serde_json::from_value(serde_json::json!({
            "id": "g",
            "save_locations": [
                { "platform": "windows", "path": "{AppData}\\Celeste\\Saves" },
                { "platform": "linux", "path": "{xdgdatahome}/Celeste/Saves" },
            ]
        }))
        .unwrap();
        let v = views(&game, &ctx);
        assert_eq!(
            v.len(),
            1,
            "only the Windows entry applies to a Windows build"
        );
        assert_eq!(
            v[0].folder.as_deref(),
            Some(roaming.join("CELESTE/Saves").to_str().unwrap())
        );
    }

    #[test]
    fn protects_saves_inside_install() {
        let game: Game = serde_json::from_value(serde_json::json!({
            "id": "g",
            "save_locations": [
                { "platform": "linux", "path": "{game}/Saves" },
                { "platform": "windows", "path": "{game}\\SaveData" },
            ]
        }))
        .unwrap();
        let linux = protected_globs(&game, "linux");
        assert!(linux.is_match("Saves") && linux.is_match("Saves/slot1.dat"));
        assert!(!linux.is_match("data/x.pak") && !linux.is_match("SaveData/a"));
        let windows = protected_globs(&game, "windows");
        assert!(
            windows.is_match("savedata/slot1"),
            "Windows saves match case-insensitively"
        );
    }
}
