//! Free space on the disk that holds a folder.

use std::path::Path;

use crate::error::{Error, Result};

/// Bytes a normal user can still write on the disk that holds `path`.
/// The folder doesn't have to exist yet: the closest existing parent is
/// used. `None` when the platform can't say.
pub fn free_space(path: &Path) -> Option<u64> {
    let mut dir = path;
    while !dir.exists() {
        dir = dir.parent()?;
    }
    free_space_of(dir)
}

#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_cast)]
fn free_space_of(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain data that may be all zeroes.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is a valid NUL-terminated path and `st` is writable
    // memory of the right type.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(not(target_os = "linux"))]
fn free_space_of(_dir: &Path) -> Option<u64> {
    None
}

/// What a regular file really takes on disk: sparse files take less than
/// their length.
pub fn allocated_size(md: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.len().min(md.blocks().saturating_mul(512))
    }
    #[cfg(not(unix))]
    {
        md.len()
    }
}

/// Room kept free on top of what the files need: the journal, temporary
/// files and whatever else is writing at the same time. 2%, at least 256 MiB.
pub fn headroom(needed: u64) -> u64 {
    (needed / 50).max(256 << 20)
}

/// `1.5 GB`, `300 MB`: sizes the way a file manager shows them.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Refuses work that won't fit. `needed` is what the files add on disk;
/// `what` finishes the sentence "Not enough disk space to ...". When the free
/// space can't be told, the work goes ahead.
pub fn ensure_room(dir: &Path, needed: u64, what: &str) -> Result<()> {
    if needed == 0 {
        return Ok(());
    }
    match free_space(dir) {
        Some(free) => check_room(free, needed, dir, what),
        None => Ok(()),
    }
}

fn check_room(free: u64, needed: u64, dir: &Path, what: &str) -> Result<()> {
    let spare = headroom(needed);
    let required = needed.saturating_add(spare);
    if free >= required {
        return Ok(());
    }
    Err(Error::invalid(format!(
        "Not enough disk space to {what}. It needs {} ({} for the files and {} of working room), \
         but only {} is free on the disk that holds {}. Free up at least {} or choose another \
         install folder in Settings.",
        format_bytes(required),
        format_bytes(needed),
        format_bytes(spare),
        format_bytes(free),
        dir.display(),
        format_bytes(required - free),
    )))
}

/// Free space for the folder shown in the first-run setup and Settings.
/// `None` when it can't be told (the window then shows nothing).
#[tauri::command]
pub fn disk_free(path: String) -> Option<u64> {
    free_space(Path::new(path.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn reports_space_for_folders_that_do_not_exist_yet() {
        let dir = tempfile::tempdir().unwrap();
        let here = free_space(dir.path()).unwrap();
        let later = free_space(&dir.path().join("Games").join("Ferric")).unwrap();
        assert!(here > 0);
        // Same disk, so within a hair of each other.
        assert!(here.abs_diff(later) < 1 << 30);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(300 << 20), "300 MB");
        assert_eq!(format_bytes(5 << 30), "5.0 GB");
    }

    #[test]
    fn working_room_has_a_floor() {
        assert_eq!(headroom(1 << 20), 256 << 20);
        assert_eq!(headroom(100 << 30), (100u64 << 30) / 50);
    }

    #[test]
    fn says_what_is_missing() {
        let dir = Path::new("/games");
        assert!(check_room(30 << 30, 10 << 30, dir, "install").is_ok());
        // Exactly enough, working room included.
        let need = (10u64 << 30) + headroom(10 << 30);
        assert!(check_room(need, 10 << 30, dir, "install").is_ok());
        let err = check_room(need - 1, 10 << 30, dir, "update")
            .unwrap_err()
            .to_string();
        assert!(err.contains("Not enough disk space to update"), "{err}");
        assert!(err.contains("/games"), "{err}");
        assert!(err.contains("10.0 GB"), "{err}");
    }

    #[test]
    fn nothing_needed_always_fits() {
        assert!(ensure_room(Path::new("/definitely/not/here"), 0, "install").is_ok());
    }

    #[test]
    fn empty_path_has_no_answer() {
        assert_eq!(disk_free(String::new()), None);
    }
}
