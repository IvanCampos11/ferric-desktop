//! Validation for paths that come from the server. Anything that ends up on
//! disk or gets executed goes through `safe_relative` first.

use std::path::PathBuf;

use crate::error::{Error, Result};

/// Converts a server-supplied `/`-separated relative path into a `PathBuf`,
/// rejecting anything that could escape the install folder.
pub fn safe_relative(path: &str) -> Result<PathBuf> {
    let bad = |why: &str| Error::invalid(format!("Unsafe path in manifest ({why}): {path:?}"));
    if path.is_empty() {
        return Err(bad("empty"));
    }
    if path.starts_with('/') {
        return Err(bad("absolute"));
    }
    if path.contains('\\') || path.contains('\0') {
        return Err(bad("invalid character"));
    }
    let mut out = PathBuf::new();
    for part in path.split('/') {
        match part {
            "" => return Err(bad("empty component")),
            "." | ".." => return Err(bad("relative component")),
            // Drive letters (C:) and NTFS alternate data streams (file:stream).
            p if p.contains(':') => return Err(bad("invalid character")),
            p if cfg!(windows) && is_windows_unsafe(p) => return Err(bad("reserved name")),
            p => out.push(p),
        }
    }
    Ok(out)
}

fn is_windows_unsafe(part: &str) -> bool {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = part.split('.').next().unwrap_or(part);
    part.ends_with('.')
        || part.ends_with(' ')
        || part
            .chars()
            .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || c < ' ')
        || RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem))
}

/// A folder name derived from a game's slug or title: lowercase ASCII letters,
/// digits and dashes only.
pub fn folder_name(source: &str) -> String {
    let mut out = String::new();
    for c in source.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let out: String = out.chars().take(64).collect();
    if out.is_empty() {
        "game".into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_paths() {
        assert_eq!(
            safe_relative("bin/game.x86_64").unwrap(),
            PathBuf::from("bin").join("game.x86_64")
        );
    }

    #[test]
    fn rejects_escapes() {
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "a/./b",
            "a/",
            "C:/x",
            "a\\b",
            "file:stream",
        ] {
            assert!(safe_relative(p).is_err(), "{p:?} should be rejected");
        }
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name("Celeste"), "celeste");
        assert_eq!(
            folder_name("Half-Life 2: Episode One"),
            "half-life-2-episode-one"
        );
        assert_eq!(folder_name("../.."), "game");
    }
}
