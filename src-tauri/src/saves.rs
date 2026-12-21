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

/// The folders Windows path variables point to, on a real Windows machine or
/// inside a Wine/Proton prefix. Both go through `windows_lookup`, so a
/// snapshot made on one lands in the same place on the other.
#[derive(Debug, Clone)]
pub struct WindowsFolders {
    /// `%USERPROFILE%`
    pub profile: PathBuf,
    pub documents: PathBuf,
    /// `%APPDATA%` (Roaming)
    pub appdata: PathBuf,
    /// `%LOCALAPPDATA%`
    pub localappdata: PathBuf,
    pub programdata: Option<PathBuf>,
    pub public: Option<PathBuf>,
    pub username: Option<String>,
}

fn windows_lookup(var: &str, f: &WindowsFolders) -> Option<PathBuf> {
    Some(match var {
        "userprofile" => f.profile.clone(),
        "userprofile\\documents" => f.documents.clone(),
        "userprofile\\appdata\\locallow" => f.profile.join("AppData").join("LocalLow"),
        "userprofile\\appdata\\roaming" => f.appdata.clone(),
        "userprofile\\appdata\\local" => f.localappdata.clone(),
        "appdata" => f.appdata.clone(),
        "localappdata" => f.localappdata.clone(),
        "programdata" | "allusersprofile" => f.programdata.clone()?,
        "public" => f.public.clone()?,
        "username" => PathBuf::from(f.username.clone()?),
        _ => return None,
    })
}

/// The user folders inside a prefix's `drive_c`. Older Wine prefixes use the
/// Windows XP names (`My Documents`, `Application Data`); use those when only
/// they exist, so saves go where the game actually looks.
pub fn prefix_folders(drive_c: &Path, user: &str) -> WindowsFolders {
    let home = drive_c.join("users").join(user);
    let pick = |modern: &str, legacy: &str| {
        let m = home.join(modern);
        let l = home.join(legacy);
        if !m.exists() && l.is_dir() {
            l
        } else {
            m
        }
    };
    WindowsFolders {
        documents: pick("Documents", "My Documents"),
        appdata: pick("AppData/Roaming", "Application Data"),
        localappdata: pick("AppData/Local", "Local Settings/Application Data"),
        programdata: Some(drive_c.join("ProgramData")),
        public: Some(drive_c.join("users/Public")),
        username: Some(user.to_string()),
        profile: home,
    }
}

fn prefix_lookup(var: &str, drive_c: &Path, user: &str) -> Option<PathBuf> {
    windows_lookup(var, &prefix_folders(drive_c, user))
}

#[cfg(windows)]
fn native_lookup(var: &str) -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let folders = WindowsFolders {
        documents: dirs::document_dir().unwrap_or_else(|| home.join("Documents")),
        appdata: dirs::config_dir().unwrap_or_else(|| home.join("AppData").join("Roaming")),
        localappdata: dirs::data_local_dir().unwrap_or_else(|| home.join("AppData").join("Local")),
        programdata: std::env::var_os("PROGRAMDATA").map(PathBuf::from),
        public: std::env::var_os("PUBLIC").map(PathBuf::from),
        username: std::env::var("USERNAME").ok(),
        profile: home,
    };
    windows_lookup(var, &folders)
}

#[cfg(not(windows))]
fn native_lookup(var: &str) -> Option<PathBuf> {
    match var {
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

/// Normalised form of a save location template, for matching a snapshot's
/// locations to this machine's: case, separators and a trailing separator
/// don't matter.
pub fn normalize_template(template: &str) -> String {
    let mut out = String::with_capacity(template.len());
    for c in template.trim().chars() {
        let c = if c == '\\' {
            '/'
        } else {
            c.to_ascii_lowercase()
        };
        if c == '/' && out.ends_with('/') {
            continue;
        }
        out.push(c);
    }
    while out.ends_with('/') {
        out.pop();
    }
    out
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

    fn prefix_ctx(root: &Path, user: &str) -> SaveContext {
        SaveContext {
            platform: "windows".into(),
            install_dir: Some("/games/x".into()),
            env: SaveEnv::Prefix {
                root: root.to_path_buf(),
                user: user.into(),
            },
        }
    }

    #[test]
    fn resolves_every_windows_variable_in_a_prefix() {
        let root = tempfile::tempdir().unwrap();
        let ctx = prefix_ctx(root.path(), "steamuser");
        let drive_c = root.path().join("pfx/drive_c");
        let home = drive_c.join("users/steamuser");
        for (template, want) in [
            ("{userprofile}\\x", home.join("x")),
            ("{userprofile\\documents}\\x", home.join("Documents/x")),
            (
                "{userprofile\\appdata\\locallow}\\x",
                home.join("AppData/LocalLow/x"),
            ),
            (
                "{userprofile}\\AppData\\LocalLow\\x",
                home.join("AppData/LocalLow/x"),
            ),
            ("{appdata}\\x", home.join("AppData/Roaming/x")),
            ("{localappdata}\\x", home.join("AppData/Local/x")),
            ("{programdata}\\x", drive_c.join("ProgramData/x")),
            ("{allusersprofile}\\x", drive_c.join("ProgramData/x")),
            ("{public}\\x", drive_c.join("users/Public/x")),
            (
                "{userprofile}\\Saved Games\\{username}",
                home.join("Saved Games/steamuser"),
            ),
        ] {
            assert_eq!(resolve(template, &ctx).unwrap(), want, "{template}");
        }
        // Other OSes' folders don't resolve in a Windows prefix.
        assert!(resolve("{xdgdatahome}/x", &ctx).is_none());
        assert!(resolve("{osxhome}/x", &ctx).is_none());
    }

    #[test]
    fn uses_xp_style_folders_in_old_prefixes() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("pfx/drive_c/users/alice");
        fs::create_dir_all(home.join("My Documents")).unwrap();
        fs::create_dir_all(home.join("Application Data")).unwrap();
        let ctx = prefix_ctx(root.path(), "alice");
        assert_eq!(
            resolve("{userprofile\\documents}\\My Games\\X", &ctx).unwrap(),
            home.join("My Documents/My Games/X")
        );
        assert_eq!(
            resolve("{appdata}\\X", &ctx).unwrap(),
            home.join("Application Data/X")
        );
        // Once the modern folder exists, it wins.
        fs::create_dir_all(home.join("Documents")).unwrap();
        assert_eq!(
            resolve("{userprofile\\documents}\\X", &ctx).unwrap(),
            home.join("Documents/X")
        );
    }

    #[test]
    fn the_same_template_resolves_alike_on_windows_and_in_prefixes() {
        // A Windows machine's folders, as `native_lookup` builds them there.
        let win = WindowsFolders {
            profile: "/c/Users/Bob".into(),
            documents: "/c/Users/Bob/OneDrive/Documents".into(),
            appdata: "/c/Users/Bob/AppData/Roaming".into(),
            localappdata: "/c/Users/Bob/AppData/Local".into(),
            programdata: Some("/c/ProgramData".into()),
            public: Some("/c/Users/Public".into()),
            username: Some("Bob".into()),
        };
        let pfx = prefix_folders(Path::new("/p/drive_c"), "steamuser");
        for (var, win_rel, pfx_rel) in [
            (
                "userprofile\\appdata\\locallow",
                "Bob/AppData/LocalLow",
                "steamuser/AppData/LocalLow",
            ),
            (
                "userprofile\\documents",
                "Bob/OneDrive/Documents",
                "steamuser/Documents",
            ),
            (
                "appdata",
                "Bob/AppData/Roaming",
                "steamuser/AppData/Roaming",
            ),
            (
                "localappdata",
                "Bob/AppData/Local",
                "steamuser/AppData/Local",
            ),
        ] {
            assert_eq!(
                windows_lookup(var, &win).unwrap(),
                Path::new("/c/Users").join(win_rel),
                "{var}"
            );
            assert_eq!(
                windows_lookup(var, &pfx).unwrap(),
                Path::new("/p/drive_c/users").join(pfx_rel),
                "{var}"
            );
        }
        assert!(windows_lookup("hkcu", &win).is_none());
    }

    #[test]
    fn normalizes_templates() {
        assert_eq!(
            normalize_template("{USERPROFILE\\AppData\\LocalLow}\\Studio\\Game\\Saves.mod\\"),
            "{userprofile/appdata/locallow}/studio/game/saves.mod"
        );
        assert_eq!(
            normalize_template(" {game}//Saves/ "),
            normalize_template("{game}\\Saves")
        );
    }

    #[test]
    fn trailing_separator_and_dots_in_folder_names() {
        let root = tempfile::tempdir().unwrap();
        let ctx = prefix_ctx(root.path(), "steamuser");
        let r = resolve(
            "{userprofile\\appdata\\locallow}\\Studio\\Some Game\\Saves.mod\\",
            &ctx,
        )
        .unwrap();
        assert_eq!(r.file_name().unwrap(), "Saves.mod");
        assert!(r.ends_with("AppData/LocalLow/Studio/Some Game/Saves.mod"));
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
