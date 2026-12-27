//! How a game's program gets started. The launcher only talks to `Runner`;
//! a new way to run games is a new implementation plus one line in
//! `Plan::new`.

use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::{
    compat::{self, Runner as CompatTool},
    error::Result,
    problems,
};

use super::command::native_command;

/// What a runner needs to know about the program to start.
pub(super) struct Program<'a> {
    /// The game's install folder.
    pub dir: &'a Path,
    /// The program, already checked to exist.
    pub exe: &'a Path,
    pub args: Vec<String>,
}

pub(super) trait Runner: Send + Sync {
    /// The command for one program of the game. The launcher adds stdio and
    /// environment afterwards.
    fn command(&self, program: Program<'_>) -> Result<Command>;

    /// Name and version for problem reports.
    fn info(&self) -> (String, Option<String>);

    /// The prefix folder the game's processes live in, if it has one.
    fn prefix(&self) -> Option<&Path> {
        None
    }

    /// A helper that waits for (`-w`) or kills (`-k`) every process of the
    /// game's prefix. Only Wine-based runners have one.
    fn prefix_server(&self, _arg: &str) -> Option<Command> {
        None
    }
}

/// Runs the program directly.
pub(super) struct Native;

impl Runner for Native {
    fn command(&self, p: Program<'_>) -> Result<Command> {
        Ok(native_command(p.dir, p.exe, p.args))
    }

    fn info(&self) -> (String, Option<String>) {
        ("native".into(), None)
    }
}

/// Console games: the launch file is the ROM, opened by an emulator.
pub(super) struct Emulator {
    pub system: String,
}

impl Runner for Emulator {
    fn command(&self, p: Program<'_>) -> Result<Command> {
        let mut c = crate::emulators::command(&self.system, p.exe)?;
        c.current_dir(p.dir);
        Ok(c)
    }

    fn info(&self) -> (String, Option<String>) {
        (format!("emulator ({})", self.system), None)
    }
}

/// Windows games on Linux: umu-launcher, Proton or Wine.
pub(super) struct Compat {
    pub tool: CompatTool,
    pub prefix: PathBuf,
    pub steam_app_id: Option<u64>,
}

impl Runner for Compat {
    fn command(&self, p: Program<'_>) -> Result<Command> {
        compat::command(
            &self.tool,
            compat::Launch {
                exe: p.exe,
                args: p.args,
                // Windows games expect to start in their own folder.
                cwd: p.exe.parent().unwrap_or(p.dir),
                prefix_root: &self.prefix,
                steam_app_id: self.steam_app_id,
            },
        )
    }

    fn info(&self) -> (String, Option<String>) {
        problems::runner_info(&self.tool)
    }

    fn prefix(&self) -> Option<&Path> {
        Some(&self.prefix)
    }

    fn prefix_server(&self, arg: &str) -> Option<Command> {
        compat::wineserver(&self.tool, &self.prefix, arg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_and_emulator_have_no_prefix() {
        assert!(Native.prefix().is_none());
        assert!(Native.prefix_server("-w").is_none());
        let emu = Emulator {
            system: "snes".into(),
        };
        assert!(emu.prefix().is_none());
        assert!(emu.prefix_server("-k").is_none());
    }

    #[test]
    fn reports_name_the_runner() {
        assert_eq!(Native.info(), ("native".to_string(), None));
        let emu = Emulator {
            system: "snes".into(),
        };
        assert_eq!(emu.info().0, "emulator (snes)");
    }
}
