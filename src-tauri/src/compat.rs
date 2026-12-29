//! Running Windows games on Linux.
//!
//! The best available option wins:
//!
//! 1. **umu-launcher** (`umu-run`) with a Proton build. This runs Proton inside
//!    the Steam Linux Runtime container and applies protonfixes, the same way
//!    Steam does. If no Proton build is installed, umu downloads one itself.
//! 2. **Proton** called directly (`proton run game.exe`).
//! 3. **Wine** from the system.
//!
//! Proton builds are found where Steam, ProtonUp-Qt and distro packages put
//! them, plus Ferric's own `compatibilitytools.d` folder.
//!
//! Each game gets its own prefix in `<data dir>/prefixes/<name>/`. The Wine
//! prefix (with `drive_c`) is always at `<prefix>/pfx`, whichever runner made it,
//! so save paths can be resolved the same way for every runner.

use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
};

use serde::Serialize;
use tokio::process::Command;
use ts_rs::TS;

use crate::{
    api::Game,
    error::{Error, Result},
    fsutil, paths,
};

/// True when a build for `platform` needs a compatibility layer here.
pub fn needs_compat(platform: &str) -> bool {
    cfg!(target_os = "linux") && platform == "windows"
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ToolKind {
    Proton,
    Wine,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, rename = "CompatTool")]
pub struct Tool {
    /// Stable id stored in settings: `proton:<folder name>` or `wine`.
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    /// The Proton folder (containing `proton`) or the `wine` binary.
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct Tools {
    pub umu: Option<PathBuf>,
    /// Best first.
    pub tools: Vec<Tool>,
    #[serde(skip)]
    steam_root: Option<PathBuf>,
}

/// Scans the system for umu, Proton builds and Wine. Takes a few milliseconds.
pub fn detect(ferric_tools_dir: &Path) -> Tools {
    let home = dirs::home_dir().unwrap_or_default();
    let steam_roots = existing_unique(
        [
            ".local/share/Steam",
            ".steam/root",
            ".steam/steam",
            ".steam/debian-installation",
            ".var/app/com.valvesoftware.Steam/data/Steam",
        ]
        .iter()
        .map(|p| home.join(p)),
    );

    let mut tool_dirs: Vec<PathBuf> = vec![ferric_tools_dir.to_path_buf()];
    for root in &steam_roots {
        tool_dirs.push(root.join("compatibilitytools.d"));
    }
    tool_dirs.push("/usr/share/steam/compatibilitytools.d".into());
    tool_dirs.push("/usr/local/share/steam/compatibilitytools.d".into());
    let mut candidates: Vec<PathBuf> = tool_dirs.iter().flat_map(|d| subdirs(d)).collect();
    // Valve's own Proton builds live in Steam libraries.
    for lib in steam_libraries(&steam_roots) {
        candidates.extend(
            subdirs(&lib.join("steamapps/common"))
                .into_iter()
                .filter(|d| {
                    d.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("Proton"))
                }),
        );
    }

    let mut seen = HashSet::new();
    let mut protons: Vec<Tool> = existing_unique(
        candidates
            .into_iter()
            .filter(|d| d.join("proton").is_file()),
    )
    .into_iter()
    .filter_map(|dir| {
        let folder = dir.file_name()?.to_string_lossy().into_owned();
        // The same build is often reachable through several Steam symlinks.
        seen.insert(folder.clone()).then(|| Tool {
            id: format!("proton:{folder}"),
            name: display_name(&dir).unwrap_or(folder),
            kind: ToolKind::Proton,
            path: dir,
        })
    })
    .collect();
    protons.sort_by_cached_key(|t| std::cmp::Reverse(rank(&t.id)));

    let mut tools = protons;
    if let Some(wine) = find_in_path("wine") {
        tools.push(Tool {
            id: "wine".into(),
            name: "Wine (system)".into(),
            kind: ToolKind::Wine,
            path: wine,
        });
    }
    Tools {
        umu: find_in_path("umu-run"),
        tools,
        steam_root: steam_roots.into_iter().next(),
    }
}

/// How a Windows game will actually be started.
#[derive(Debug, Clone)]
pub enum Runner {
    Umu {
        umu: PathBuf,
        proton: Option<Tool>,
    },
    Proton {
        proton: Tool,
        steam_root: Option<PathBuf>,
    },
    Wine {
        wine: PathBuf,
    },
}

impl Runner {
    /// Proton-based runners name the Windows user `steamuser`.
    pub fn is_proton(&self) -> bool {
        !matches!(self, Self::Wine { .. })
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Umu {
                proton: Some(p), ..
            } => format!("{} (via umu-launcher)", p.name),
            Self::Umu { proton: None, .. } => {
                "UMU-Proton (via umu-launcher, downloaded on first launch)".into()
            }
            Self::Proton { proton, .. } => proton.name.clone(),
            Self::Wine { .. } => "Wine (system)".into(),
        }
    }

    /// The `wineserver` that owns this runner's prefixes, if we can find it.
    fn wineserver(&self) -> Option<PathBuf> {
        let from_proton = |p: &Tool| {
            ["files/bin/wineserver", "dist/bin/wineserver"]
                .iter()
                .map(|s| p.path.join(s))
                .find(|p| p.is_file())
        };
        match self {
            Self::Umu {
                proton: Some(p), ..
            }
            | Self::Proton { proton: p, .. } => from_proton(p),
            Self::Umu { proton: None, .. } => None,
            Self::Wine { wine } => wine
                .parent()
                .map(|d| d.join("wineserver"))
                .filter(|p| p.is_file())
                .or_else(|| find_in_path("wineserver")),
        }
    }
}

/// Picks the runner for `choice` (a tool id), or the best one when `None`.
pub fn resolve(tools: &Tools, choice: Option<&str>) -> Result<Runner> {
    let picked = match choice {
        Some(id) => Some(tools.tools.iter().find(|t| t.id == id).ok_or_else(|| {
            Error::invalid(format!(
                "The compatibility tool \"{}\" isn't installed anymore. Pick another one on the game page or in Settings.",
                id.trim_start_matches("proton:")
            ))
        })?),
        None => tools
            .tools
            .iter()
            .find(|t| t.kind == ToolKind::Proton)
            .or_else(|| tools.tools.iter().find(|t| t.kind == ToolKind::Wine).filter(|_| tools.umu.is_none())),
    };
    Ok(match (picked, &tools.umu) {
        (Some(t), _) if t.kind == ToolKind::Wine => Runner::Wine { wine: t.path.clone() },
        (Some(t), Some(umu)) => Runner::Umu { umu: umu.clone(), proton: Some(t.clone()) },
        (None, Some(umu)) => Runner::Umu { umu: umu.clone(), proton: None },
        (Some(t), None) => Runner::Proton { proton: t.clone(), steam_root: tools.steam_root.clone() },
        (None, None) => {
            return Err(Error::invalid(
                "This is a Windows game, and no way to run it was found. Install umu-launcher, or Proton (through Steam or ProtonUp-Qt), or Wine.",
            ))
        }
    })
}

/// Where a game's prefix lives by default: `<data>/prefixes/<slug>-<hash>`.
pub fn default_prefix(data_dir: &Path, game: &Game) -> PathBuf {
    let name = paths::folder_name(game.slug.as_deref().unwrap_or(game.display_title()));
    let hash = &fsutil::sha256_hex(game.id.as_bytes())[..8];
    data_dir.join("prefixes").join(format!("{name}-{hash}"))
}

/// The actual Wine prefix (the folder containing `drive_c`).
pub fn wine_prefix(prefix_root: &Path) -> PathBuf {
    prefix_root.join("pfx")
}

/// The Windows user name inside the prefix. Proton always uses `steamuser`;
/// Wine uses the Linux user name.
pub fn prefix_user(prefix_root: &Path, proton: bool) -> String {
    let users = wine_prefix(prefix_root).join("drive_c/users");
    let existing: Vec<String> = fs::read_dir(&users)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let linux_user = env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| env::var("LOGNAME").ok().filter(|u| !u.is_empty()))
        .unwrap_or_default();
    pick_prefix_user(&existing, &linux_user, proton)
}

/// The user folder the runner will use. A prefix can hold both `steamuser`
/// and the Linux user (umu links one to the other; a prefix first run by
/// Proton and then by Wine has two real folders): pick the one the runner
/// writes to, or saves are read from a folder the game never touches.
/// Proton always runs as `steamuser`; Wine as the Linux user.
fn pick_prefix_user(existing: &[String], linux_user: &str, proton: bool) -> String {
    if proton {
        return "steamuser".into();
    }
    if !linux_user.is_empty() {
        return linux_user.to_string();
    }
    existing
        .iter()
        .find(|u| *u != "Public" && *u != "steamuser")
        .cloned()
        .unwrap_or_else(|| "steamuser".into())
}

pub struct Launch<'a> {
    pub exe: &'a Path,
    pub args: Vec<String>,
    pub cwd: &'a Path,
    pub prefix_root: &'a Path,
    pub steam_app_id: Option<u64>,
}

/// Builds the command that runs a Windows program through `runner`.
pub fn command(runner: &Runner, l: Launch<'_>) -> Result<Command> {
    fs::create_dir_all(l.prefix_root)?;
    let pfx = wine_prefix(l.prefix_root);
    let mut cmd = match runner {
        Runner::Umu { umu, proton } => {
            let mut c = Command::new(umu);
            c.env("WINEPREFIX", &pfx)
                // Lets umu apply the protonfixes for this game, like Steam would.
                .env(
                    "GAMEID",
                    l.steam_app_id.map_or("0".into(), |id| format!("umu-{id}")),
                );
            if let Some(p) = proton {
                c.env("PROTONPATH", &p.path);
            }
            c.arg(l.exe);
            c
        }
        Runner::Proton { proton, steam_root } => {
            let mut c = Command::new(proton.path.join("proton"));
            c.arg("run")
                .arg(l.exe)
                .env("STEAM_COMPAT_DATA_PATH", l.prefix_root)
                .env(
                    "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                    steam_root.as_deref().unwrap_or(l.prefix_root),
                );
            if let Some(id) = l.steam_app_id {
                // Proton applies its built-in per-game fixes from these.
                c.env("SteamAppId", id.to_string())
                    .env("SteamGameId", id.to_string());
            }
            c
        }
        Runner::Wine { wine } => {
            let mut c = Command::new(wine);
            c.arg(l.exe).env("WINEPREFIX", &pfx);
            c
        }
    };
    cmd.args(l.args).current_dir(l.cwd);
    Ok(cmd)
}

/// A `wineserver` command for this prefix with `arg` (`-w` waits for every
/// Windows process to exit, `-k` kills them all).
pub fn wineserver(runner: &Runner, prefix_root: &Path, arg: &str) -> Option<Command> {
    let mut c = Command::new(runner.wineserver()?);
    c.arg(arg).env("WINEPREFIX", wine_prefix(prefix_root));
    Some(c)
}

fn rank(id: &str) -> (u8, Vec<u32>) {
    let name = id.to_ascii_lowercase();
    let family = if name.contains("ge-proton") || name.contains("-ge-") {
        3
    } else if name.contains("experimental") || name.contains("cachyos") {
        2
    } else {
        1
    };
    let numbers = name
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse().ok())
        .collect();
    (family, numbers)
}

/// `display_name` from a tool's `compatibilitytool.vdf`, if any.
fn display_name(dir: &Path) -> Option<String> {
    let text = fs::read_to_string(dir.join("compatibilitytool.vdf")).ok()?;
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("\"display_name\""))?;
    let value = line.rsplit('"').nth(1)?.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// Every Steam library folder, from each root's `libraryfolders.vdf`.
fn steam_libraries(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut libs = roots.to_vec();
    for root in roots {
        let Ok(text) = fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) else {
            continue;
        };
        for line in text
            .lines()
            .filter(|l| l.trim_start().starts_with("\"path\""))
        {
            if let Some(path) = line.rsplit('"').nth(1) {
                libs.push(PathBuf::from(path.replace("\\\\", "\\")));
            }
        }
    }
    existing_unique(libs.into_iter())
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

/// Keeps paths that exist, dropping duplicates reached through symlinks.
fn existing_unique(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .filter(|p| p.exists())
        .filter(|p| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

pub(crate) fn find_in_path(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(id: &str, kind: ToolKind) -> Tool {
        Tool {
            id: id.into(),
            name: id.into(),
            kind,
            path: PathBuf::from("/t").join(id),
        }
    }

    #[test]
    fn ranks_proton_builds() {
        let mut ids = vec![
            "proton:Proton 8.0",
            "proton:GE-Proton9-20",
            "proton:GE-Proton10-4",
            "proton:Proton - Experimental",
        ];
        ids.sort_by_cached_key(|id| std::cmp::Reverse(rank(id)));
        assert_eq!(
            ids,
            [
                "proton:GE-Proton10-4",
                "proton:GE-Proton9-20",
                "proton:Proton - Experimental",
                "proton:Proton 8.0"
            ]
        );
    }

    #[test]
    fn resolves_best_runner() {
        let ge = tool("proton:GE-Proton10-4", ToolKind::Proton);
        let wine = tool("wine", ToolKind::Wine);
        let tools = |umu: bool, list: Vec<Tool>| Tools {
            umu: umu.then(|| PathBuf::from("/usr/bin/umu-run")),
            tools: list,
            steam_root: None,
        };

        let all = tools(true, vec![ge.clone(), wine.clone()]);
        assert!(
            matches!(resolve(&all, None).unwrap(), Runner::Umu { proton: Some(p), .. } if p.id == ge.id)
        );
        assert!(matches!(
            resolve(&all, Some("wine")).unwrap(),
            Runner::Wine { .. }
        ));
        assert!(resolve(&all, Some("proton:gone")).is_err());

        // umu alone still works: it downloads Proton itself.
        assert!(matches!(
            resolve(&tools(true, vec![wine.clone()]), None).unwrap(),
            Runner::Umu { proton: None, .. }
        ));
        assert!(matches!(
            resolve(&tools(false, vec![ge]), None).unwrap(),
            Runner::Proton { .. }
        ));
        assert!(matches!(
            resolve(&tools(false, vec![wine]), None).unwrap(),
            Runner::Wine { .. }
        ));
        assert!(resolve(&tools(false, vec![]), None).is_err());
    }

    #[test]
    fn builds_umu_command() {
        let runner = Runner::Umu {
            umu: "/usr/bin/umu-run".into(),
            proton: Some(tool("proton:GE-Proton10-4", ToolKind::Proton)),
        };
        let dir = tempfile::tempdir().unwrap();
        let cmd = command(
            &runner,
            Launch {
                exe: Path::new("/games/x/bin/Game.exe"),
                args: vec!["-dx11".into()],
                cwd: Path::new("/games/x/bin"),
                prefix_root: dir.path(),
                steam_app_id: Some(504230),
            },
        )
        .unwrap();
        let std = cmd.as_std();
        let envs: Vec<_> = std.get_envs().collect();
        assert_eq!(std.get_program(), "/usr/bin/umu-run");
        assert_eq!(
            std.get_args().collect::<Vec<_>>(),
            ["/games/x/bin/Game.exe", "-dx11"]
        );
        assert!(envs.contains(&("GAMEID".as_ref(), Some("umu-504230".as_ref()))));
        assert!(envs.contains(&(
            "WINEPREFIX".as_ref(),
            Some(dir.path().join("pfx").as_os_str())
        )));
    }

    #[test]
    fn finds_prefix_user() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(prefix_user(dir.path(), true), "steamuser");
        fs::create_dir_all(dir.path().join("pfx/drive_c/users/Public")).unwrap();
        fs::create_dir_all(dir.path().join("pfx/drive_c/users/alice")).unwrap();
        assert_eq!(
            prefix_user(dir.path(), true),
            "steamuser",
            "Proton creates and uses steamuser whatever else is there"
        );
        fs::create_dir_all(dir.path().join("pfx/drive_c/users/steamuser")).unwrap();
        assert_eq!(prefix_user(dir.path(), true), "steamuser");
    }

    #[test]
    fn picks_the_user_folder_the_runner_writes_to() {
        let users = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Proton and umu always run as steamuser, even when the Linux user's
        // folder exists too (umu links it to steamuser).
        let both = users(&["Public", "alice", "steamuser"]);
        assert_eq!(pick_prefix_user(&both, "alice", true), "steamuser");
        // Plain Wine runs as the Linux user, even in a prefix Proton made first.
        assert_eq!(pick_prefix_user(&both, "alice", false), "alice");
        // A prefix made by Wine, then run by Proton: Proton makes steamuser.
        assert_eq!(
            pick_prefix_user(&users(&["Public", "bob"]), "alice", true),
            "steamuser"
        );
        // No prefix yet: what the runner will create.
        assert_eq!(pick_prefix_user(&[], "alice", true), "steamuser");
        assert_eq!(pick_prefix_user(&[], "alice", false), "alice");
        // Unknown Linux user: whatever Wine made before.
        assert_eq!(pick_prefix_user(&both, "", false), "alice");
        assert_eq!(pick_prefix_user(&[], "", false), "steamuser");
    }

    /// Prints what this machine has: `cargo test detect_here -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn detect_here() {
        let tools = detect(Path::new("/nonexistent"));
        println!("umu: {:?}", tools.umu);
        for t in &tools.tools {
            println!("{:<28} {:<32} {}", t.id, t.name, t.path.display());
        }
        println!(
            "automatic: {:?}",
            resolve(&tools, None).map(|r| r.describe())
        );
        println!(
            "wineserver: {:?}",
            resolve(&tools, None).ok().and_then(|r| r.wineserver())
        );
    }
}
