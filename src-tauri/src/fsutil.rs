//! Small blocking filesystem helpers. Call them from `spawn_blocking` when they
//! touch game data; the JSON helpers are fine on async threads (tiny files).
//! Chunk writes live in `downloads::transfer`.

use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};

/// Loads JSON state, falling back to `T::default()`. A corrupt file is moved
/// aside (`.corrupt`) instead of silently discarded.
pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return T::default(),
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            return T::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        log::warn!("{} is corrupt ({e}); moving it aside", path.display());
        let _ = fs::rename(path, path.with_extension("corrupt"));
        T::default()
    })
}

/// Writes JSON via temp file + fsync + rename, so a crash never leaves a
/// half-written file behind.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = File::create(&tmp)?;
        serde_json::to_writer_pretty(&mut f, value).map_err(io::Error::other)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Hashes `len` bytes at `offset`. Returns `None` if the file is missing or
/// too short.
pub fn hash_range(path: &Path, offset: u64, len: u64) -> io::Result<Option<String>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if f.metadata()?.len() < offset + len {
        return Ok(None);
    }
    f.seek(SeekFrom::Start(offset))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; (1 << 20).min(len.max(1) as usize)];
    let mut left = len;
    while left > 0 {
        let n = (left as usize).min(buf.len());
        f.read_exact(&mut buf[..n])?;
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(Some(hex::encode(hasher.finalize())))
}

pub fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, b"....abcd").unwrap();
        assert_eq!(hash_range(&p, 4, 4).unwrap().unwrap(), sha256_hex(b"abcd"));
        assert_eq!(hash_range(&p, 6, 4).unwrap(), None);
        assert_eq!(hash_range(&dir.path().join("missing"), 0, 1).unwrap(), None);
    }

    #[test]
    fn json_roundtrip_and_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.json");
        write_json_atomic(&p, &vec![1, 2]).unwrap();
        assert_eq!(read_json_or_default::<Vec<i32>>(&p), vec![1, 2]);
        fs::write(&p, "{nope").unwrap();
        assert!(read_json_or_default::<Vec<i32>>(&p).is_empty());
        assert!(p.with_extension("corrupt").exists());
    }
}
