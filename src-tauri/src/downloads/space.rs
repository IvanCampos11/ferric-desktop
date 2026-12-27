//! How much more disk an install or update needs.

use std::{fs, path::PathBuf};

use crate::api::Manifest;

/// Bytes the files of `manifest` will still add to `dir`: every file at its
/// final size, minus what is already on disk there. Files are written in
/// place, so a changed file of the same size costs nothing extra, and a
/// half-finished install only counts what is left (its files exist at full
/// size but only the written parts are allocated).
pub(super) fn extra_bytes(dir: &std::path::Path, manifest: &Manifest, rel: &[PathBuf]) -> u64 {
    manifest
        .files
        .iter()
        .zip(rel)
        .map(|(f, rel)| f.size.saturating_sub(on_disk(&dir.join(rel))))
        .sum()
}

/// What an existing regular file really takes on disk (0 when it isn't one).
fn on_disk(path: &std::path::Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !md.is_file() {
        return 0;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ManifestFile;

    fn file(path: &str, size: u64) -> ManifestFile {
        ManifestFile {
            path: path.to_string(),
            size,
            executable: false,
            chunks: Vec::new(),
            pack: None,
        }
    }

    fn manifest(files: Vec<ManifestFile>) -> Manifest {
        Manifest {
            format: 1,
            chunk_size: 1 << 20,
            total_size: files.iter().map(|f| f.size).sum(),
            files,
            packs: Vec::new(),
        }
    }

    #[test]
    fn a_fresh_install_needs_everything() {
        let dir = tempfile::tempdir().unwrap();
        let m = manifest(vec![file("a.bin", 1000), file("sub/b.bin", 500)]);
        let rel = vec![PathBuf::from("a.bin"), PathBuf::from("sub/b.bin")];
        assert_eq!(extra_bytes(dir.path(), &m, &rel), 1500);
    }

    #[test]
    fn an_update_only_needs_the_growth() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), vec![1u8; 8192]).unwrap();
        // Bigger by 4 KiB, plus a new file.
        let m = manifest(vec![file("a.bin", 12288), file("new.bin", 100)]);
        let rel = vec![PathBuf::from("a.bin"), PathBuf::from("new.bin")];
        let extra = extra_bytes(dir.path(), &m, &rel);
        assert!((4196..=4196 + 8192).contains(&extra), "{extra}");
        // Shrinking never gives credit for other files.
        let m = manifest(vec![file("a.bin", 10)]);
        assert_eq!(extra_bytes(dir.path(), &m, &[PathBuf::from("a.bin")]), 0);
    }
}
