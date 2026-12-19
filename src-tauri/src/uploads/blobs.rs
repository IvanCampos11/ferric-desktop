//! Finding and reading the blobs (chunks and packs) of a manifest.

use super::*;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

use crate::{
    api::{Manifest, Pack},
    error::{Error, Result},
};

/// Where a blob's bytes come from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Blob {
    Chunk { file: usize, index: usize },
    Pack(usize),
}

/// Every blob of the manifest, by hash.
pub(super) fn blob_index(m: &Manifest) -> HashMap<String, Blob> {
    let mut blobs = HashMap::new();
    for (file, f) in m.files.iter().enumerate() {
        for (index, hash) in f.chunks.iter().enumerate() {
            blobs
                .entry(hash.clone())
                .or_insert(Blob::Chunk { file, index });
        }
    }
    for (p, pack) in m.packs.iter().enumerate() {
        blobs.entry(pack.sha256.clone()).or_insert(Blob::Pack(p));
    }
    blobs
}

/// Reads a blob's bytes from disk: a chunk is a slice of one file, a pack is
/// its files concatenated.
pub(super) fn read_blob(dir: &Path, m: &Manifest, blob: Blob) -> io::Result<Vec<u8>> {
    match blob {
        Blob::Chunk { file, index } => {
            let f = &m.files[file];
            let offset = index as u64 * m.chunk_size;
            let len = m.chunk_size.min(f.size.saturating_sub(offset));
            let mut file = File::open(dir.join(&f.path))?;
            file.seek(SeekFrom::Start(offset))?;
            let mut data = vec![0; len as usize];
            file.read_exact(&mut data)?;
            Ok(data)
        }
        Blob::Pack(p) => {
            let pack = &m.packs[p];
            let mut data = Vec::with_capacity(pack.size as usize);
            for &i in &pack.files {
                let f = &m.files[i];
                let bytes = fs::read(dir.join(&f.path))?;
                if bytes.len() as u64 != f.size {
                    return Err(io::Error::other(format!("{} changed size", f.path)));
                }
                data.extend_from_slice(&bytes);
            }
            Ok(data)
        }
    }
}

pub(super) fn blob_path(m: &Manifest, blob: Blob) -> &str {
    match blob {
        Blob::Chunk { file, .. } => &m.files[file].path,
        Blob::Pack(p) => m.packs[p]
            .files
            .first()
            .map_or("a small file", |&i| &m.files[i].path),
    }
}
