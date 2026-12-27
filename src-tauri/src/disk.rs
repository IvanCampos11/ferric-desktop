//! Free space on the disk that holds a folder.

use std::path::Path;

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
    fn empty_path_has_no_answer() {
        assert_eq!(disk_free(String::new()), None);
    }
}
