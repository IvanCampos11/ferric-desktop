//! Remembers which pieces (chunks, or whole packed files) of a target version
//! are already on disk and verified, so interrupted installs, updates and repairs resume where they
//! stopped.
//!
//! Format: a header line `ferric-journal-v1 <version_id>`, then one
//! `<file_index> <chunk_index> <sha256>` line per finished chunk. An entry only
//! counts if its hash still matches the manifest, so a re-indexed version on
//! the server invalidates stale entries automatically.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use parking_lot::Mutex;

use crate::{api::Manifest, fsutil};

/// A piece of a file: chunk `chunk` of a chunked file, or (chunk 0) the whole
/// of a packed file. See `ManifestFile::piece_count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChunkRef {
    pub file: usize,
    pub chunk: usize,
}

pub struct Journal {
    path: PathBuf,
    file: Mutex<File>,
    done: HashSet<ChunkRef>,
}

impl Journal {
    /// Opens (or starts) the journal for `version_id`. Entries for files in
    /// `forget` (files that were just recreated) are dropped. With `reset`,
    /// everything is dropped (an explicit "verify" re-checks every byte).
    pub fn open(
        path: &Path,
        version_id: &str,
        manifest: &Manifest,
        forget: &HashSet<usize>,
        reset: bool,
    ) -> io::Result<Self> {
        let header = format!("ferric-journal-v1 {version_id}");
        let mut done = HashSet::new();
        if !reset {
            if let Ok(text) = fs::read_to_string(path) {
                let mut lines = text.lines();
                if lines.next() == Some(header.as_str()) {
                    done.extend(lines.filter_map(|l| parse_line(l, manifest)));
                }
            }
        }
        done.retain(|c| !forget.contains(&c.file));

        // Rewrite compacted, then append from here on.
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut text = header + "\n";
        for c in &done {
            let hash = manifest.files[c.file]
                .piece_hash(c.chunk)
                .unwrap_or_default();
            text.push_str(&format!("{} {} {hash}\n", c.file, c.chunk));
        }
        fs::write(path, text)?;
        let file = OpenOptions::new().append(true).open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            file: Mutex::new(file),
            done,
        })
    }

    pub fn contains(&self, c: ChunkRef) -> bool {
        self.done.contains(&c)
    }

    /// Records a chunk as done. Call only after its data is synced to disk.
    pub fn record(&self, c: ChunkRef, hash: &str) -> io::Result<()> {
        writeln!(self.file.lock(), "{} {} {hash}", c.file, c.chunk)
    }

    pub fn delete(self) {
        drop(self.file);
        let _ = fsutil::remove_file_if_exists(&self.path);
    }
}

fn parse_line(line: &str, manifest: &Manifest) -> Option<ChunkRef> {
    let mut parts = line.split(' ');
    let file: usize = parts.next()?.parse().ok()?;
    let chunk: usize = parts.next()?.parse().ok()?;
    let hash = parts.next()?;
    let expected = manifest.files.get(file)?.piece_hash(chunk)?;
    expected
        .eq_ignore_ascii_case(hash)
        .then_some(ChunkRef { file, chunk })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ManifestFile;

    fn manifest(hashes: &[&str]) -> Manifest {
        Manifest {
            format: 1,
            chunk_size: 4,
            total_size: 0,
            files: vec![ManifestFile {
                path: "a".into(),
                size: 4 * hashes.len() as u64,
                executable: false,
                chunks: hashes.iter().map(|s| s.to_string()).collect(),
                pack: None,
            }],
            packs: vec![],
        }
    }

    #[test]
    fn resumes_and_invalidates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("j");
        let m = manifest(&["aa", "bb"]);
        let none = HashSet::new();
        let j = Journal::open(&p, "v1", &m, &none, false).unwrap();
        j.record(ChunkRef { file: 0, chunk: 1 }, "bb").unwrap();
        drop(j);

        let j = Journal::open(&p, "v1", &m, &none, false).unwrap();
        assert!(j.contains(ChunkRef { file: 0, chunk: 1 }));
        assert!(!j.contains(ChunkRef { file: 0, chunk: 0 }));
        drop(j);

        // Server re-indexed: chunk 1's hash changed.
        let m2 = manifest(&["aa", "cc"]);
        let j = Journal::open(&p, "v1", &m2, &none, false).unwrap();
        assert!(!j.contains(ChunkRef { file: 0, chunk: 1 }));
        drop(j);

        // Different version → fresh journal.
        let j = Journal::open(&p, "v2", &m, &none, false).unwrap();
        assert!(!j.contains(ChunkRef { file: 0, chunk: 1 }));
    }
}
