//! Scanning the folder to upload: file list, game-file detection, titles.

use super::*;
use std::{
    fs::{self, File},
    path::Path,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::{
    error::{Error, Result},
    paths,
};

/// A file in the folder being uploaded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LocalFile {
    /// `/`-separated, relative to the uploaded folder.
    pub path: String,
    pub size: u64,
    pub executable: bool,
    /// Modification time in nanoseconds since the Unix epoch, to detect edits.
    pub mtime: u64,
}

/// Lists every regular file under `dir` in the server's walk order: depth
/// first, each directory's entries sorted by name bytes. Symlinks and a
/// top-level `ferric.version.toml` are skipped, as the server does.
pub fn scan(dir: &Path) -> Result<Vec<LocalFile>> {
    if !dir.is_dir() {
        return Err(Error::invalid("Choose a folder to upload."));
    }
    let mut files = Vec::new();
    walk(dir, "", &mut files)?;
    Ok(files)
}

/// Lists only `paths` (relative to `dir`), in the server's walk order, for
/// uploading a single game file (and its companions) out of a bigger folder.
pub fn scan_only(dir: &Path, paths: &[String]) -> Result<Vec<LocalFile>> {
    let mut files = Vec::new();
    for path in paths {
        paths::safe_relative(path).map_err(|_| {
            Error::invalid(format!(
                "{path:?} has a name the server can't store (no \\, :, or reserved names)."
            ))
        })?;
        let md = fs::symlink_metadata(dir.join(path))
            .map_err(|_| Error::invalid(format!("{path} is missing.")))?;
        if !md.is_file() {
            return Err(Error::invalid(format!("{path} isn't a regular file.")));
        }
        files.push(LocalFile {
            path: path.clone(),
            size: md.len(),
            executable: is_executable(&md),
            mtime: mtime(&md),
        });
    }
    // Depth first, names compared as bytes: the same order `walk` produces.
    files.sort_by(|a, b| {
        a.path
            .split('/')
            .map(str::as_bytes)
            .cmp(b.path.split('/').map(str::as_bytes))
    });
    files.dedup_by(|a, b| a.path == b.path);
    Ok(files)
}

/// The files a console game image needs: the image itself plus whatever a
/// `.cue`, `.gdi` or `.m3u` playlist names (relative to the image's folder).
pub fn game_files(dir: &Path, file: &str) -> Vec<String> {
    let mut out = vec![file.to_string()];
    let mut i = 0;
    while i < out.len() && out.len() < 256 {
        let current = out[i].clone();
        i += 1;
        let ext = Path::new(&current)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "cue" | "gdi" | "m3u") {
            continue;
        }
        let Ok(text) = fs::read_to_string(dir.join(&current)) else {
            continue;
        };
        let base = Path::new(&current)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for name in referenced_files(&ext, &text) {
            let rel = if base.is_empty() {
                name
            } else {
                format!("{base}/{name}")
            };
            if !rel.split('/').any(|c| c == ".." || c.is_empty())
                && dir.join(&rel).is_file()
                && !out.contains(&rel)
            {
                out.push(rel);
            }
        }
    }
    out
}

/// File names a disc sheet or playlist refers to.
pub(super) fn referenced_files(ext: &str, text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let name = match ext {
            // FILE "Track 01.bin" BINARY
            "cue" => {
                let Some(rest) = line
                    .strip_prefix("FILE ")
                    .or_else(|| line.strip_prefix("file "))
                else {
                    continue;
                };
                let rest = rest.trim();
                if let Some(quoted) = rest.strip_prefix('"') {
                    quoted.split('"').next().unwrap_or_default().to_string()
                } else {
                    rest.rsplit_once(' ').map_or(rest, |(n, _)| n).to_string()
                }
            }
            // 1 4 0 "Track 01.bin" 0  (or unquoted)
            "gdi" => {
                if let Some((_, quoted)) = line.split_once('"') {
                    quoted.split('"').next().unwrap_or_default().to_string()
                } else {
                    line.split_whitespace()
                        .nth(4)
                        .unwrap_or_default()
                        .to_string()
                }
            }
            // One file per line; `#` starts a comment.
            _ => {
                if line.starts_with('#') {
                    continue;
                }
                line.to_string()
            }
        };
        let name = name.replace('\\', "/");
        if !name.is_empty() && !name.starts_with('/') {
            names.push(name);
        }
    }
    names
}

/// A display title from a game image's file name: the stem without
/// `(region)` / `[tag]` parts.
pub fn title_from_file(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut title = String::new();
    let mut depth = 0i32;
    for c in stem.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => title.push(c),
            _ => {}
        }
    }
    let title = title.replace('_', " ");
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        stem
    } else {
        title
    }
}

/// A folder name for a title: no characters folder names can't hold.
pub fn folder_from_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_string()
}

/// Summarizes one game file picked on its own: its folder becomes the
/// source, but only the file (and its companions) is uploaded.
pub fn summarize_file(path: &Path) -> Result<ScanSummary> {
    let dir = path
        .parent()
        .ok_or_else(|| Error::invalid("Choose a game file."))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Error::invalid("That file name isn't valid text."))?
        .to_string();
    let only = game_files(dir, &name);
    let files = scan_only(dir, &only)?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let title = title_from_file(&name);
    Ok(ScanSummary {
        dir: dir.display().to_string(),
        folder_name: folder_from_title(&title),
        file_count: files.len(),
        total_size: files.iter().map(|f| f.size).sum(),
        platform_guess: crate::emulators::system_for_extension(&ext)
            .unwrap_or("")
            .into(),
        launch_candidates: vec![name],
        only: files.into_iter().map(|f| f.path).collect(),
        title: Some(title),
    })
}

pub(super) fn walk(dir: &Path, rel: &str, out: &mut Vec<LocalFile>) -> Result<()> {
    let mut entries: Vec<(String, fs::DirEntry)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|n| {
            Error::invalid(format!(
                "{} has a file name that isn't valid text, so it can't be uploaded.",
                Path::new(rel).join(n).display()
            ))
        })?;
        entries.push((name, entry));
    }
    // Byte order, like the server's `sort_by_file_name` on Unix.
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    for (name, entry) in entries {
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        // `file_type` doesn't follow symlinks.
        let ft = entry.file_type()?;
        if ft.is_dir() {
            walk(&entry.path(), &path, out)?;
        } else if ft.is_file() {
            if path == VERSION_FILE {
                continue;
            }
            // The same rules downloads enforce, so the version can be installed.
            paths::safe_relative(&path).map_err(|_| {
                Error::invalid(format!(
                    "{path:?} has a name the server can't store (no \\, :, or reserved names)."
                ))
            })?;
            let md = entry.metadata()?;
            out.push(LocalFile {
                path,
                size: md.len(),
                executable: is_executable(&md),
                mtime: mtime(&md),
            });
        }
    }
    Ok(())
}

pub(super) fn mtime(md: &fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64)
}

#[cfg(unix)]
pub(super) fn is_executable(md: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub(super) fn is_executable(_: &fs::Metadata) -> bool {
    false
}

#[derive(Debug, Serialize)]
pub struct ScanSummary {
    pub dir: String,
    /// The folder's own name, a good default for a new game's folder.
    pub folder_name: String,
    pub file_count: usize,
    pub total_size: u64,
    /// `windows` if there are `.exe` files, else `linux`.
    pub platform_guess: String,
    /// Likely launch programs, most likely first.
    pub launch_candidates: Vec<String>,
    /// When a single game file was picked: the only files to upload.
    pub only: Vec<String>,
    /// A title guessed from a picked game file's name.
    pub title: Option<String>,
}

pub fn summarize(dir: &Path, files: &[LocalFile]) -> ScanSummary {
    let is_exe = |p: &str| p.to_ascii_lowercase().ends_with(".exe");
    let windows = files.iter().any(|f| is_exe(&f.path));
    // Skip installers and redistributables; prefer shallow, big programs.
    let noise = [
        "redist",
        "unins",
        "setup",
        "vcredist",
        "directx",
        "dotnet",
        "crashhandler",
        "crashreport",
    ];
    let mut candidates: Vec<&LocalFile> = files
        .iter()
        .filter(|f| {
            let lower = f.path.to_ascii_lowercase();
            let program = if windows {
                is_exe(&f.path)
            } else {
                f.executable || lower.ends_with(".sh") || lower.ends_with(".x86_64")
            };
            program && !noise.iter().any(|n| lower.contains(n))
        })
        .collect();
    candidates.sort_by_key(|f| (f.path.matches('/').count(), std::cmp::Reverse(f.size)));
    // A folder of console game images (no programs): offer the biggest image
    // as the launch file and guess the system from its extension.
    let ext_of = |p: &str| {
        Path::new(p)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mut roms: Vec<&LocalFile> = files
        .iter()
        .filter(|f| crate::emulators::is_rom_extension(&ext_of(&f.path)))
        .collect();
    roms.sort_by_key(|f| std::cmp::Reverse(f.size));
    let rom_system = if candidates.is_empty() {
        roms.iter()
            .find_map(|f| crate::emulators::system_for_extension(&ext_of(&f.path)))
    } else {
        None
    };
    if candidates.is_empty() {
        candidates = roms;
    }
    ScanSummary {
        dir: dir.display().to_string(),
        folder_name: dir
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        file_count: files.len(),
        total_size: files.iter().map(|f| f.size).sum(),
        platform_guess: rom_system
            .unwrap_or(if windows { "windows" } else { "linux" })
            .into(),
        launch_candidates: candidates
            .into_iter()
            .take(20)
            .map(|f| f.path.clone())
            .collect(),
        only: Vec::new(),
        title: None,
    }
}
