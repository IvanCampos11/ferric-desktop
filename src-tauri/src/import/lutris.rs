//! Finds games installed with Lutris, so importing can offer their folders
//! (and Wine prefixes) instead of making people browse for them.
//!
//! Lutris keeps one YAML file per game. We only need three keys under the
//! top-level `game:` section, so this reads them line by line rather than
//! pulling in a YAML parser.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    /// Lutris' name for the game, from its config file name.
    pub name: String,
    pub dir: String,
    /// The Wine prefix (the folder containing `drive_c`), for Windows games.
    pub prefix: Option<String>,
    pub source: &'static str,
}

/// Every Lutris game whose folder still exists, best match for `title` first.
pub fn candidates(title: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    for dir in config_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "yml") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
            if let Some(c) = parse(&text, stem.as_deref().unwrap_or("")) {
                if Path::new(&c.dir).is_dir() && !out.iter().any(|o: &Candidate| o.dir == c.dir) {
                    out.push(c);
                }
            }
        }
    }
    let want = normalize(title);
    out.sort_by_key(|c| std::cmp::Reverse(similarity(&want, &normalize(&c.name))));
    out.truncate(12);
    out
}

fn config_dirs() -> Vec<PathBuf> {
    let mut dirs_ = Vec::new();
    if let Some(c) = dirs::config_dir() {
        dirs_.push(c.join("lutris/games"));
    }
    if let Some(d) = dirs::data_dir() {
        dirs_.push(d.join("lutris/games"));
    }
    dirs_
}

/// Reads `game: { exe, working_dir, prefix }` from a Lutris game config.
pub fn parse(text: &str, file_stem: &str) -> Option<Candidate> {
    let (mut exe, mut working_dir, mut prefix) = (None, None, None);
    let mut in_game = false;
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_game = line.trim_end() == "game:";
            continue;
        }
        if !in_game {
            continue;
        }
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let value = unquote(value.trim());
        if value.is_empty() {
            continue;
        }
        match key {
            "exe" => exe = Some(value),
            "working_dir" => working_dir = Some(value),
            "prefix" => prefix = Some(value),
            _ => {}
        }
    }
    let dir = working_dir.or_else(|| {
        exe.as_deref()
            .and_then(|e| Path::new(e).parent())
            .map(|p| p.display().to_string())
    })?;
    Some(Candidate {
        name: display_name(file_stem),
        dir,
        prefix,
        source: "Lutris",
    })
}

fn unquote(v: &str) -> String {
    v.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
        .unwrap_or(v)
        .to_string()
}

/// `some-game-1712345678` → `some game`.
fn display_name(stem: &str) -> String {
    let base = match stem.rsplit_once('-') {
        Some((head, tail)) if tail.len() >= 8 && tail.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => stem,
    };
    base.replace(['-', '_'], " ")
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Rough name similarity: 2 = one contains the other, 1 = they share a
/// 4-letter prefix, 0 = no obvious relation.
fn similarity(a: &str, b: &str) -> u8 {
    if a.is_empty() || b.is_empty() {
        0
    } else if a.contains(b) || b.contains(a) {
        2
    } else if a.chars().count() >= 4
        && b.chars().count() >= 4
        && a.chars().take(4).eq(b.chars().take(4))
    {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_game_section_only() {
        let yml = "game:\n  exe: /home/u/Games/space-game/drive_c/Program Files/Space Game/space.exe\n  prefix: '/home/u/Games/space-game'\nsystem:\n  exe: /usr/bin/nope\nwine:\n  version: lutris-ge\n";
        let c = parse(yml, "space-game-1712345678").unwrap();
        assert_eq!(c.name, "space game");
        assert_eq!(
            c.dir,
            "/home/u/Games/space-game/drive_c/Program Files/Space Game"
        );
        assert_eq!(c.prefix.as_deref(), Some("/home/u/Games/space-game"));
    }

    #[test]
    fn working_dir_wins_and_missing_game_is_none() {
        let yml = "game:\n  exe: /g/x/bin/run.sh\n  working_dir: \"/g/x\"\n";
        assert_eq!(parse(yml, "x").unwrap().dir, "/g/x");
        assert!(parse("system:\n  foo: bar\n", "y").is_none());
    }

    #[test]
    fn ranks_by_name() {
        assert_eq!(
            similarity(&normalize("Space Game"), &normalize("space game")),
            2
        );
        assert_eq!(
            similarity(&normalize("Spaceship Deluxe"), &normalize("Spacecraft")),
            1
        );
        assert_eq!(similarity(&normalize("Alpha"), &normalize("Omega")), 0);
    }
}
