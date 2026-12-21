//! Local backups of a game's saves, taken before anything replaces them:
//! `<data>/save-backups/<game hash>/<time>-<reason>.zip`, in the same layout
//! as cloud snapshots, so either can be restored the same way.

use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

use chrono::{NaiveDateTime, TimeZone, Utc};
use serde::Serialize;

use crate::error::{Error, Result};

/// Backups kept per game. Generous: they are the last resort when a sync
/// picked the wrong side, and saves are usually small.
pub const KEEP: usize = 10;

/// Milliseconds keep names unique and in time order.
const TIME_FORMAT: &str = "%Y%m%dT%H%M%S%3fZ";
/// Backups from before milliseconds were added.
const OLD_TIME_FORMAT: &str = "%Y%m%dT%H%M%SZ";

#[derive(Debug, Clone, Serialize)]
pub struct LocalBackup {
    /// File name, which identifies the backup.
    pub name: String,
    pub created_at: Option<String>,
    /// Why it was taken (`before-restore`, `before-cloud`...).
    pub reason: String,
    /// Size of the zip.
    pub size: u64,
    /// Save files in it, if the zip could be read.
    pub files: Option<usize>,
}

/// Writes a backup (temp file, fsync, rename) and drops the oldest beyond
/// `KEEP`. Returns its path.
pub fn write(dir: &Path, reason: &str, zip: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let existing: Vec<String> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut ms = Utc::now().timestamp_millis();
    let stamp = loop {
        let t = Utc
            .timestamp_millis_opt(ms)
            .single()
            .ok_or_else(|| Error::Internal("bad clock".into()))?;
        let stamp = t.format(TIME_FORMAT).to_string();
        if !existing.iter().any(|n| n.starts_with(&stamp)) {
            break stamp;
        }
        ms += 1;
    };
    let reason: String = reason
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let name = format!("{stamp}-{reason}.zip");
    let path = dir.join(&name);
    let tmp = dir.join(format!(".{name}.tmp"));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(zip)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &path)?;
    prune(dir);
    Ok(path)
}

fn zips(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|e| e == "zip")
                        && !p
                            .file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                })
                .collect()
        })
        .unwrap_or_default();
    // Names start with the time, so this is oldest first.
    all.sort();
    all
}

fn prune(dir: &Path) {
    let all = zips(dir);
    let excess = all.len().saturating_sub(KEEP);
    for p in &all[..excess] {
        log::info!("removing old save backup {}", p.display());
        let _ = fs::remove_file(p);
    }
}

/// Parses `<time>-<reason>[-n].zip`.
fn parse_name(name: &str) -> (Option<String>, String) {
    let stem = name.strip_suffix(".zip").unwrap_or(name);
    let (time, reason) = stem.split_once('-').unwrap_or((stem, ""));
    let created = NaiveDateTime::parse_from_str(time, TIME_FORMAT)
        .or_else(|_| NaiveDateTime::parse_from_str(time, OLD_TIME_FORMAT))
        .ok()
        .map(|t| {
            Utc.from_utc_datetime(&t)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });
    (created, reason.to_string())
}

/// The backups for a game, newest first.
pub fn list(dir: &Path, count_files: impl Fn(&Path) -> Option<usize>) -> Vec<LocalBackup> {
    let mut out: Vec<LocalBackup> = zips(dir)
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().into_owned();
            let (created_at, reason) = parse_name(&name);
            Some(LocalBackup {
                size: fs::metadata(&p).map(|m| m.len()).unwrap_or(0),
                files: count_files(&p),
                name,
                created_at,
                reason,
            })
        })
        .collect();
    out.reverse();
    out
}

/// The path of backup `name`, refusing anything that isn't one of them.
pub fn path(dir: &Path, name: &str) -> Result<PathBuf> {
    let valid = name.ends_with(".zip")
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && name != ".zip";
    let p = dir.join(name);
    if !valid || !p.is_file() {
        return Err(Error::invalid("That backup doesn't exist anymore."));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_lists_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("g");
        let first = write(&d, "before-restore", b"zip").unwrap();
        let second = write(&d, "before-restore", b"zip2").unwrap();
        assert_ne!(first, second, "same moment gets another name");
        assert!(second > first, "names sort in time order");
        let listed = list(&d, |_| Some(1));
        assert_eq!(listed.len(), 2);
        assert_eq!(
            listed[0].name,
            second.file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(listed[0].reason, "before-restore");
        assert!(listed[0].created_at.is_some());
        for _ in 0..KEEP + 3 {
            write(&d, "x", b"z").unwrap();
        }
        assert_eq!(list(&d, |_| None).len(), KEEP);
        assert!(!first.exists(), "the oldest go first");
    }

    #[test]
    fn refuses_names_outside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "r", b"z").unwrap();
        let name = p.file_name().unwrap().to_str().unwrap();
        assert!(path(dir.path(), name).is_ok());
        assert!(path(dir.path(), "../x.zip").is_err());
        assert!(path(dir.path(), "missing.zip").is_err());
        assert!(path(dir.path(), ".hidden.zip").is_err());
    }

    #[test]
    fn parses_names() {
        assert_eq!(
            parse_name("20261221T203000123Z-before-restore.zip"),
            (
                Some("2026-12-21T20:30:00Z".to_string()),
                "before-restore".to_string()
            )
        );
        // Backups from before reasons were recorded.
        assert_eq!(
            parse_name("20261221T203000Z.zip"),
            (Some("2026-12-21T20:30:00Z".to_string()), String::new())
        );
    }
}
