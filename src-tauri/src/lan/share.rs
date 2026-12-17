//! The sharing side's view of an installed version: which blobs it has and
//! where their bytes are on disk.
//!
//! A blob is a chunk of a large file or a pack of small files, named by its
//! SHA-256 in the manifest. Chunks are read from their file at their offset.
//! Packs aren't stored as such, so they're rebuilt the way the download code
//! splits them: the pack's files, whole, back to back in the pack's order.
//! Every blob is hashed after reading and only sent if it matches, so files
//! changed since install (a game writing into its folder) are never shared.
//!
//! The manifest of every installed version is kept in
//! `<data>/lan/<hash of version id>.json`, next to the server it came from.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{api::Manifest, fsutil, paths};

/// Larger blobs aren't shared (they'd be held in memory while sent).
pub const MAX_BLOB: u64 = 64 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Blob {
    Chunk {
        rel: PathBuf,
        offset: u64,
        len: u64,
    },
    Pack {
        parts: Vec<(PathBuf, u64)>,
        len: u64,
    },
}

impl Blob {
    pub fn size(&self) -> u64 {
        match self {
            Blob::Chunk { len, .. } | Blob::Pack { len, .. } => *len,
        }
    }
}

/// Blob hash → where to read it.
#[derive(Debug, Default)]
pub struct BlobIndex(HashMap<String, Blob>);

impl BlobIndex {
    /// Indexes a manifest. Files with unsafe paths, malformed packs and blobs
    /// over `MAX_BLOB` are left out (those come from the server).
    pub fn new(m: &Manifest) -> Self {
        let mut out = HashMap::new();
        let rel: Vec<Option<PathBuf>> = m
            .files
            .iter()
            .map(|f| paths::safe_relative(&f.path).ok())
            .collect();
        if m.chunk_size > 0 {
            for (f, rel) in m.files.iter().zip(&rel) {
                let Some(rel) = rel.as_ref().filter(|_| f.pack.is_none()) else {
                    continue;
                };
                for (i, hash) in f.chunks.iter().enumerate() {
                    let offset = i as u64 * m.chunk_size;
                    let len = m.chunk_size.min(f.size.saturating_sub(offset));
                    if len > 0 && len <= MAX_BLOB {
                        out.entry(hash.to_ascii_lowercase())
                            .or_insert_with(|| Blob::Chunk {
                                rel: rel.clone(),
                                offset,
                                len,
                            });
                    }
                }
            }
        }
        'packs: for (pi, pack) in m.packs.iter().enumerate() {
            let mut parts = Vec::with_capacity(pack.files.len());
            let mut offset = 0;
            for &fi in &pack.files {
                let (Some(f), Some(Some(rel))) = (m.files.get(fi), rel.get(fi)) else {
                    continue 'packs;
                };
                match &f.pack {
                    Some(r) if r.index == pi && r.offset == offset => {}
                    _ => continue 'packs,
                }
                parts.push((rel.clone(), f.size));
                offset += f.size;
            }
            if offset == pack.size && offset <= MAX_BLOB && !parts.is_empty() {
                out.entry(pack.sha256.to_ascii_lowercase())
                    .or_insert(Blob::Pack { parts, len: offset });
            }
        }
        Self(out)
    }

    pub fn get(&self, sha256: &str) -> Option<&Blob> {
        self.0.get(sha256)
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.0.len()
    }
}

/// Reads a blob from an install folder and returns it only if its hash is
/// `sha256`. `None` when it's missing, changed, or reached through a link.
pub fn read_blob(dir: &Path, blob: &Blob, sha256: &str) -> io::Result<Option<Vec<u8>>> {
    let root = dir.canonicalize()?;
    let mut data = Vec::with_capacity(blob.size() as usize);
    let parts: Vec<(&Path, u64, u64)> = match blob {
        Blob::Chunk { rel, offset, len } => vec![(rel.as_path(), *offset, *len)],
        Blob::Pack { parts, .. } => parts
            .iter()
            .map(|(r, len)| (r.as_path(), 0, *len))
            .collect(),
    };
    for (rel, offset, len) in parts {
        let Some(mut file) = open_inside(&root, rel)? else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(offset))?;
        let before = data.len();
        file.take(len).read_to_end(&mut data)?;
        if (data.len() - before) as u64 != len {
            return Ok(None);
        }
    }
    Ok(fsutil::sha256_hex(&data)
        .eq_ignore_ascii_case(sha256)
        .then_some(data))
}

/// Opens `root/rel` if it's a regular file that really is inside `root`
/// (no symlinked file or folder pointing elsewhere).
fn open_inside(root: &Path, rel: &Path) -> io::Result<Option<File>> {
    let path = root.join(rel);
    match fs::symlink_metadata(&path) {
        Ok(md) if md.is_file() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    if !path.canonicalize()?.starts_with(root) {
        return Ok(None);
    }
    File::open(&path).map(Some)
}

/// A manifest kept for sharing.
#[derive(Debug, Serialize, Deserialize)]
pub struct Stored {
    pub server_url: String,
    pub version_id: String,
    pub manifest: Manifest,
}

fn store_dir(data: &Path) -> PathBuf {
    data.join("lan")
}

fn stored_path(data: &Path, version_id: &str) -> PathBuf {
    let key = &fsutil::sha256_hex(version_id.as_bytes())[..32];
    store_dir(data).join(format!("{key}.json"))
}

pub fn save(
    data: &Path,
    server_url: &str,
    version_id: &str,
    manifest: &Manifest,
) -> io::Result<()> {
    let stored = Stored {
        server_url: server_url.into(),
        version_id: version_id.into(),
        manifest: manifest.clone(),
    };
    fsutil::write_json_atomic(&stored_path(data, version_id), &stored)
}

pub fn load(data: &Path, version_id: &str) -> Option<Stored> {
    let bytes = fs::read(stored_path(data, version_id)).ok()?;
    serde_json::from_slice::<Stored>(&bytes)
        .ok()
        .filter(|s| s.version_id == version_id)
}

/// Deletes kept manifests of versions not in `keep`.
pub fn prune(data: &Path, keep: &[&str]) {
    let keep: Vec<PathBuf> = keep.iter().map(|v| stored_path(data, v)).collect();
    let Ok(entries) = fs::read_dir(store_dir(data)) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "json") && !keep.contains(&p) {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsutil::sha256_hex;

    /// `big` (10 bytes, chunks of 4) and two packed files `s/a`, `s/b`.
    fn manifest() -> Manifest {
        let big = b"0123456789";
        serde_json::from_value(serde_json::json!({
            "format": 2, "chunk_size": 4,
            "files": [
                { "path": "big", "size": 10, "chunks": big.chunks(4).map(sha256_hex).collect::<Vec<_>>() },
                { "path": "s/a", "size": 3, "pack": { "index": 0, "offset": 0, "sha256": sha256_hex(b"aaa") } },
                { "path": "s/b", "size": 2, "pack": { "index": 0, "offset": 3, "sha256": sha256_hex(b"bb") } },
            ],
            "packs": [{ "size": 5, "sha256": sha256_hex(b"aaabb"), "files": [1, 2] }],
        }))
        .unwrap()
    }

    fn install() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big"), b"0123456789").unwrap();
        fs::create_dir(dir.path().join("s")).unwrap();
        fs::write(dir.path().join("s/a"), b"aaa").unwrap();
        fs::write(dir.path().join("s/b"), b"bb").unwrap();
        dir
    }

    #[test]
    fn indexes_chunks_and_packs() {
        let idx = BlobIndex::new(&manifest());
        assert_eq!(idx.count(), 4, "3 chunks + 1 pack");
        assert_eq!(
            idx.get(&sha256_hex(b"89")),
            Some(&Blob::Chunk {
                rel: "big".into(),
                offset: 8,
                len: 2
            })
        );
        assert_eq!(idx.get(&sha256_hex(b"aaabb")).unwrap().size(), 5);
        assert!(
            idx.get(&sha256_hex(b"aaa")).is_none(),
            "packed files aren't blobs"
        );
    }

    #[test]
    fn skips_bad_packs_and_paths() {
        let mut m = manifest();
        m.packs[0].files = vec![2, 1];
        m.files[0].path = "../escape".into();
        assert_eq!(BlobIndex::new(&m).count(), 0);
    }

    #[test]
    fn reads_and_checks_blobs() {
        let dir = install();
        let idx = BlobIndex::new(&manifest());
        let chunk = sha256_hex(b"4567");
        let got = read_blob(dir.path(), idx.get(&chunk).unwrap(), &chunk).unwrap();
        assert_eq!(got.as_deref(), Some(&b"4567"[..]));
        let pack = sha256_hex(b"aaabb");
        let got = read_blob(dir.path(), idx.get(&pack).unwrap(), &pack).unwrap();
        assert_eq!(
            got.as_deref(),
            Some(&b"aaabb"[..]),
            "pack rebuilt from files"
        );

        // Changed on disk: not served.
        fs::write(dir.path().join("s/b"), b"BB").unwrap();
        assert_eq!(
            read_blob(dir.path(), idx.get(&pack).unwrap(), &pack).unwrap(),
            None
        );
        fs::remove_file(dir.path().join("big")).unwrap();
        assert_eq!(
            read_blob(dir.path(), idx.get(&chunk).unwrap(), &chunk).unwrap(),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_links_out() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("big"), b"0123456789").unwrap();
        let dir = install();
        fs::remove_file(dir.path().join("big")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("big"), dir.path().join("big")).unwrap();
        let idx = BlobIndex::new(&manifest());
        let chunk = sha256_hex(b"0123");
        assert_eq!(
            read_blob(dir.path(), idx.get(&chunk).unwrap(), &chunk).unwrap(),
            None
        );
    }

    #[test]
    fn stores_manifests() {
        let data = tempfile::tempdir().unwrap();
        save(data.path(), "https://s/", "v1", &manifest()).unwrap();
        save(data.path(), "https://s/", "v2", &manifest()).unwrap();
        let s = load(data.path(), "v1").unwrap();
        assert_eq!(
            (s.server_url.as_str(), s.manifest),
            ("https://s/", manifest())
        );
        prune(data.path(), &["v2"]);
        assert!(load(data.path(), "v1").is_none());
        assert!(load(data.path(), "v2").is_some());
    }
}
