//! Per-game launch options: extra arguments, environment variables and, on
//! Linux, MangoHud and GameMode. Kept on this PC only, in
//! `<data dir>/launch_options.json`, and kept when a game is uninstalled.
//!
//! No shell is involved. Arguments are split into words here (see
//! [`parse_args`]) and handed to the program as they are.

pub mod commands;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tokio::process::Command;
use ts_rs::TS;

use crate::{
    error::{Error, Result},
    fsutil,
    launcher::split_words,
};

const FILE: &str = "launch_options.json";

/// Ferric relies on these to find the game's processes and saves.
const RESERVED: &[&str] = &[
    crate::sessions::ENV_GAME_ID,
    "WINEPREFIX",
    "STEAM_COMPAT_DATA_PATH",
];

// `arguments` is one line as typed; `environment` is one `NAME=value` per line.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct LaunchOptions {
    pub arguments: String,
    pub environment: String,
    pub mangohud: bool,
    pub gamemode: bool,
}

/// Options checked and ready to put on a command. The default changes nothing.
#[derive(Debug, Default)]
pub struct Prepared {
    /// Go after the arguments from the version's launch command.
    pub args: Vec<String>,
    env: Vec<(String, String)>,
    /// Programs that start the game, outermost first.
    wrappers: Vec<PathBuf>,
}

impl LaunchOptions {
    /// Checks the options. `find` locates a tool; one that's switched on but
    /// not found is left out, so it never stops a game from starting.
    pub fn prepare(&self, find: impl Fn(&str) -> Option<PathBuf>) -> Result<Prepared> {
        let mut wrappers = Vec::new();
        for (on, tool) in [(self.gamemode, "gamemoderun"), (self.mangohud, "mangohud")] {
            if !on {
                continue;
            }
            match find(tool) {
                Some(path) => wrappers.push(path),
                None => log::warn!("{tool} isn't installed; starting without it"),
            }
        }
        Ok(Prepared {
            args: parse_args(&self.arguments)?,
            env: parse_env(&self.environment)?,
            wrappers,
        })
    }
}

impl Prepared {
    /// Puts the wrappers in front of `cmd`, keeping its arguments, folder and
    /// environment. Call before setting up stdio. A Flatpak program is left
    /// alone: the wrappers don't reach into the sandbox.
    pub fn wrap(&self, cmd: Command) -> Command {
        let inner = cmd.as_std();
        let Some((first, rest)) = self.wrappers.split_first() else {
            return cmd;
        };
        if inner.get_program() == "flatpak" {
            return cmd;
        }
        let mut outer = Command::new(first);
        outer
            .args(rest)
            .arg(inner.get_program())
            .args(inner.get_args());
        if let Some(dir) = inner.get_current_dir() {
            outer.current_dir(dir);
        }
        for (name, value) in inner.get_envs() {
            match value {
                Some(value) => outer.env(name, value),
                None => outer.env_remove(name),
            };
        }
        outer
    }

    /// Sets the player's variables; they win over what's already on `cmd`.
    pub fn set_env(&self, cmd: &mut Command) {
        cmd.envs(self.env.iter().map(|(n, v)| (n, v)));
    }
}

/// Words are separated by spaces. `"..."` or `'...'` keeps spaces (and the
/// other kind of quote) inside a word. Backslashes are ordinary characters.
fn parse_args(line: &str) -> Result<Vec<String>> {
    if line.contains('\0') {
        return Err(Error::invalid("Arguments can't contain a null character."));
    }
    let (args, unclosed) = split_words(line);
    if let Some(quote) = unclosed {
        return Err(Error::invalid(format!(
            "The arguments have a {quote} without a matching one."
        )));
    }
    Ok(args)
}

/// One `NAME=value` per line; the value is everything after the first `=`,
/// taken literally. Messages give line numbers only, since values may be
/// private and errors can end up in problem reports.
fn parse_env(text: &str) -> Result<Vec<(String, String)>> {
    let mut vars = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.is_empty() {
            continue;
        }
        let n = i + 1;
        let (name, value) = line.split_once('=').ok_or_else(|| {
            Error::invalid(format!(
                "Environment line {n} isn't in the form NAME=value."
            ))
        })?;
        if !is_env_name(name) {
            return Err(Error::invalid(format!(
                "Environment line {n} has an invalid name. Use letters, digits and _, not starting with a digit."
            )));
        }
        if RESERVED.contains(&name) {
            return Err(Error::invalid(format!(
                "{name} is set by Ferric and can't be changed."
            )));
        }
        if value.contains('\0') {
            return Err(Error::invalid(format!(
                "Environment line {n} contains a null character."
            )));
        }
        vars.push((name.to_string(), value.to_string()));
    }
    Ok(vars)
}

fn is_env_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Where `tool` is, on Linux. The other platforms have no wrappers.
pub fn find_tool(tool: &str) -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        crate::compat::find_in_path(tool)
    } else {
        None
    }
}

/// The saved options for a game (the default when it has none).
pub fn load(data: &Path, game_id: &str) -> LaunchOptions {
    load_all(data).remove(game_id).unwrap_or_default()
}

fn load_all(data: &Path) -> BTreeMap<String, LaunchOptions> {
    fsutil::read_json_or_default(&data.join(FILE))
}

/// Checks and saves a game's options.
pub fn save(data: &Path, game_id: &str, options: LaunchOptions) -> Result<()> {
    parse_args(&options.arguments)?;
    parse_env(&options.environment)?;
    let mut all = load_all(data);
    if options == LaunchOptions::default() {
        all.remove(game_id);
    } else {
        all.insert(game_id.to_string(), options);
    }
    Ok(fsutil::write_json_atomic(&data.join(FILE), &all)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(arguments: &str, environment: &str) -> LaunchOptions {
        LaunchOptions {
            arguments: arguments.into(),
            environment: environment.into(),
            ..Default::default()
        }
    }

    fn found(tool: &str) -> Option<PathBuf> {
        Some(Path::new("/usr/bin").join(tool))
    }

    #[test]
    fn splits_arguments_without_a_shell() {
        assert_eq!(
            parse_args(r#"  -windowed --name "Big Bob" 'say "hi"' "" a"b c"d "#).unwrap(),
            ["-windowed", "--name", "Big Bob", "say \"hi\"", "", "ab cd"]
        );
        // Nothing is expanded or escaped.
        assert_eq!(
            parse_args(r"$HOME *.sav a;b C:\Games\x").unwrap(),
            ["$HOME", "*.sav", "a;b", r"C:\Games\x"]
        );
        assert!(parse_args("").unwrap().is_empty());
        assert!(parse_args("-name \"Bob").is_err());
        assert!(parse_args("it's").is_err());
        assert!(parse_args("a\0b").is_err());
    }

    #[test]
    fn reads_variables() {
        assert_eq!(
            parse_env("A=1\r\n\n  _b2=two words = \"quoted\" \nEMPTY=").unwrap(),
            [
                ("A".to_string(), "1".to_string()),
                ("_b2".to_string(), "two words = \"quoted\" ".to_string()),
                ("EMPTY".to_string(), String::new()),
            ]
        );
        for bad in [
            "A",
            "=1",
            "1A=1",
            "A B=1",
            "A =1",
            "A-B=1",
            "export A=1",
            "A=\0",
            "WINEPREFIX=/x",
            "STEAM_COMPAT_DATA_PATH=/x",
            "FERRIC_GAME_ID=x",
        ] {
            assert!(parse_env(bad).is_err(), "{bad:?}");
        }
        let message = parse_env("A=1\nsecret value").unwrap_err().to_string();
        assert!(message.contains("line 2") && !message.contains("secret"));
    }

    #[test]
    fn wraps_the_command() {
        let both = LaunchOptions {
            mangohud: true,
            gamemode: true,
            ..options("", "A=mine")
        };
        let mut inner = Command::new("/games/x/game");
        inner
            .arg("-a b")
            .current_dir("/games/x")
            .env("A", "runner")
            .env("B", "2");
        let prepared = both.prepare(found).unwrap();
        let mut cmd = prepared.wrap(inner);
        prepared.set_env(&mut cmd);
        let std = cmd.as_std();
        assert_eq!(std.get_program(), "/usr/bin/gamemoderun");
        assert_eq!(
            std.get_args().collect::<Vec<_>>(),
            ["/usr/bin/mangohud", "/games/x/game", "-a b"]
        );
        assert_eq!(std.get_current_dir(), Some(Path::new("/games/x")));
        let envs: Vec<_> = std.get_envs().collect();
        assert!(envs.contains(&("A".as_ref(), Some("mine".as_ref()))));
        assert!(envs.contains(&("B".as_ref(), Some("2".as_ref()))));
    }

    #[test]
    fn missing_tools_and_flatpak_are_not_wrapped() {
        let on = LaunchOptions {
            mangohud: true,
            gamemode: true,
            ..Default::default()
        };
        let cmd = on.prepare(|_| None).unwrap().wrap(Command::new("game"));
        assert_eq!(cmd.as_std().get_program(), "game");

        let only_hud = on
            .prepare(|t| (t == "mangohud").then(|| PathBuf::from("/usr/bin/mangohud")))
            .unwrap();
        let cmd = only_hud.wrap(Command::new("game"));
        assert_eq!(cmd.as_std().get_program(), "/usr/bin/mangohud");

        let cmd = on.prepare(found).unwrap().wrap(Command::new("flatpak"));
        assert_eq!(cmd.as_std().get_program(), "flatpak");
    }

    #[test]
    fn saves_per_game_and_rejects_bad_input() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert_eq!(load(data, "a"), LaunchOptions::default());
        save(data, "a", options("-x", "A=1")).unwrap();
        save(data, "b", options("-y", "")).unwrap();
        assert!(save(data, "a", options("\"", "")).is_err());
        assert!(save(data, "a", options("", "nope")).is_err());
        assert_eq!(load(data, "a"), options("-x", "A=1"));
        save(data, "a", LaunchOptions::default()).unwrap();
        assert!(!load_all(data).contains_key("a"));
        assert_eq!(load(data, "b"), options("-y", ""));
    }
}
