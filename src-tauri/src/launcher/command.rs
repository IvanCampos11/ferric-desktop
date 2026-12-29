//! Turning a version's `launch_command` / `setup_command` into a program
//! inside the install folder and its arguments.

use std::path::{Path, PathBuf};

use tokio::process::Command;

use crate::{
    error::{Error, Result},
    paths,
};

/// `launch_command` / `setup_command`: the first word is a program path
/// relative to the install folder, the rest are arguments (per the API docs).
/// Program names with spaces work quoted (`"My Game.exe" -x`) or bare
/// (`My Game.exe -x`), see [`split_command`].
pub(super) fn parse_command(dir: &Path, command_line: &str) -> Result<(PathBuf, Vec<String>)> {
    let (program, args) = split_command(command_line, |p| {
        paths::safe_relative(p).is_ok_and(|rel| dir.join(rel).exists())
    })
    .ok_or_else(|| Error::invalid("Empty launch command."))?;
    let program = dir.join(paths::safe_relative(&program)?);
    Ok((program, args))
}

/// Splits a command line into its program (with `/` separators) and arguments.
///
/// A quoted first word is taken as is. Otherwise, since game executables
/// often have spaces in their names, the longest run of leading words that
/// `exists` accepts is the program; if none is, the first word is.
/// Arguments may be quoted with `"` or `'` to keep spaces in them.
pub(crate) fn split_command(
    line: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    let (program, rest) = match line.chars().next()? {
        q @ ('"' | '\'') => {
            let end = line[1..].find(q)? + 1;
            (line[1..end].to_string(), &line[end + 1..])
        }
        _ => {
            // Byte offsets where each whitespace-separated word ends.
            let ends: Vec<usize> = line
                .char_indices()
                .zip(line.chars().skip(1).map(Some).chain([None]))
                .filter(|((_, c), next)| {
                    !c.is_whitespace() && next.is_none_or(|n| n.is_whitespace())
                })
                .map(|((i, c), _)| i + c.len_utf8())
                .collect();
            let end = ends
                .iter()
                .rev()
                .copied()
                .find(|&e| exists(&line[..e].replace('\\', "/")))
                .unwrap_or(ends[0]);
            (line[..end].to_string(), &line[end..])
        }
    };
    let program = program.replace('\\', "/");
    if program.is_empty() {
        return None;
    }
    Some((program, split_words(rest).0))
}

/// Whitespace-separated words; `"..."` or `'...'` keeps spaces inside one.
/// Also returns the quote left open at the end, if any.
pub(crate) fn split_words(s: &str) -> (Vec<String>, Option<char>) {
    let mut args = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.get_or_insert_with(String::new).push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            }
            None if c.is_whitespace() => args.extend(word.take()),
            None => word.get_or_insert_with(String::new).push(c),
        }
    }
    args.extend(word);
    (args, quote)
}

pub(super) fn native_command(dir: &Path, program: &Path, args: Vec<String>) -> Command {
    #[cfg(target_os = "macos")]
    let mut cmd = if program.extension().is_some_and(|e| e == "app") && program.is_dir() {
        // `open -W` waits for the app to quit so playtime is tracked.
        let mut c = Command::new("open");
        c.arg("-W").arg(program).arg("--args");
        c
    } else {
        Command::new(program)
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(dir);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_inside_install_dir() {
        let (exe, args) = parse_command(Path::new("/games/x"), "bin/game -windowed  -x").unwrap();
        assert_eq!(exe, Path::new("/games/x/bin/game"));
        assert_eq!(args, ["-windowed", "-x"]);
        let (exe, _) = parse_command(Path::new("/games/x"), "Bin\\Game.exe").unwrap();
        assert_eq!(exe, Path::new("/games/x/Bin/Game.exe"));
        assert!(parse_command(Path::new("/g"), "../evil").is_err());
        assert!(parse_command(Path::new("/g"), "/bin/sh -c x").is_err());
        assert!(parse_command(Path::new("/g"), "   ").is_err());
        assert!(parse_command(Path::new("/g"), "\"../evil game\"").is_err());

        let cmd = native_command(Path::new("/games/x"), &exe, vec!["-a".into()]);
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/games/x")));
    }

    #[test]
    fn splits_programs_with_spaces() {
        let files = ["My Game.exe", "bin/Some Game/run game.exe", "Game"];
        let exists = |p: &str| files.contains(&p);
        let split = |line| split_command(line, exists).unwrap();
        assert_eq!(
            split("My Game.exe -w"),
            ("My Game.exe".into(), vec!["-w".into()])
        );
        assert_eq!(
            split("bin\\Some Game\\run game.exe"),
            ("bin/Some Game/run game.exe".into(), vec![])
        );
        // Quoted program and arguments.
        assert_eq!(
            split("\"My Game.exe\" -name \"Big Bob\" ''"),
            (
                "My Game.exe".into(),
                vec!["-name".into(), "Big Bob".into(), "".into()]
            )
        );
        // The longest existing prefix wins; unknown programs fall back to the first word.
        assert_eq!(split("Game -x"), ("Game".into(), vec!["-x".into()]));
        assert_eq!(split("Nope.exe -x"), ("Nope.exe".into(), vec!["-x".into()]));
        assert!(split_command("   ", exists).is_none());
        assert!(split_command("\"\" -x", exists).is_none());
        assert!(split_command("\"unclosed", exists).is_none());
    }
}
