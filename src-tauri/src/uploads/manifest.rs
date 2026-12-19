//! Building the version manifest (chunking and packing) like the server does.

use super::*;
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::{
    api::{Manifest, ManifestFile, Pack, PackRef, UploadLayout},
    error::{Error, Result},
};

pub(super) fn changed(path: &str) -> Error {
    Error::invalid(format!(
        "{path} changed or disappeared while uploading. Cancel the upload and start again."
    ))
}

/// Hashes every file into a format 2 manifest, the way the server's
/// `library::manifest::generate` does. Adds the bytes read to `progress`.
pub(super) fn generate(
    dir: &Path,
    files: &[LocalFile],
    layout: UploadLayout,
    progress: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<Manifest> {
    let mut out = Vec::with_capacity(files.len());
    let mut packer = Packer::new(layout.pack_size);
    let mut buffer = vec![0u8; 1 << 20];
    for (index, f) in files.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let path = dir.join(&f.path);
        let (chunks, pack) = if f.size > 0 && f.size < layout.pack_threshold {
            let bytes = fs::read(&path).map_err(|_| changed(&f.path))?;
            if bytes.len() as u64 != f.size {
                return Err(changed(&f.path));
            }
            progress.fetch_add(f.size, Ordering::Relaxed);
            (Vec::new(), Some(packer.add(index, &f.path, &bytes)))
        } else {
            let chunks = hash_chunks(
                &path,
                f.size,
                layout.chunk_size,
                &mut buffer,
                progress,
                cancel,
            )
            .map_err(|e| match e {
                Error::Cancelled => Error::Cancelled,
                _ => changed(&f.path),
            })?;
            (chunks, None)
        };
        out.push(ManifestFile {
            path: f.path.clone(),
            size: f.size,
            executable: f.executable,
            chunks,
            pack,
        });
    }
    Ok(Manifest {
        format: 2,
        chunk_size: layout.chunk_size,
        total_size: files.iter().map(|f| f.size).sum(),
        files: out,
        packs: packer.finish(),
    })
}

/// One SHA-256 per `chunk_size` piece; none for an empty file.
pub(super) fn hash_chunks(
    path: &Path,
    size: u64,
    chunk_size: u64,
    buffer: &mut [u8],
    progress: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<Vec<String>> {
    let mut file = File::open(path)?;
    let mut chunks = Vec::new();
    let mut total = 0u64;
    loop {
        let mut hasher = Sha256::new();
        let mut in_chunk = 0u64;
        while in_chunk < chunk_size {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let want = buffer.len().min((chunk_size - in_chunk) as usize);
            let read = file.read(&mut buffer[..want])?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            in_chunk += read as u64;
            progress.fetch_add(read as u64, Ordering::Relaxed);
        }
        if in_chunk == 0 {
            break;
        }
        total += in_chunk;
        chunks.push(hex::encode(hasher.finalize()));
        if in_chunk < chunk_size {
            break;
        }
    }
    if total != size {
        return Err(Error::Transient("size changed".into()));
    }
    Ok(chunks)
}

/// Groups small files into packs in walk order (mirrors the server).
pub(super) struct Packer {
    pub(super) max_size: u64,
    pub(super) done: Vec<Pack>,
    pub(super) open: Option<(Sha256, Pack)>,
}

impl Packer {
    pub(super) fn new(max_size: u64) -> Self {
        Self {
            max_size,
            done: Vec::new(),
            open: None,
        }
    }

    pub(super) fn add(&mut self, file_index: usize, path: &str, bytes: &[u8]) -> PackRef {
        let len = bytes.len() as u64;
        if self
            .open
            .as_ref()
            .is_some_and(|(_, pack)| pack.size + len > self.max_size)
        {
            self.close();
        }
        let index = self.done.len();
        let (hasher, pack) = self.open.get_or_insert_with(|| {
            (
                Sha256::new(),
                Pack {
                    size: 0,
                    sha256: String::new(),
                    files: Vec::new(),
                },
            )
        });
        let packed = PackRef {
            index,
            offset: pack.size,
            sha256: hex::encode(Sha256::digest(bytes)),
        };
        hasher.update(bytes);
        pack.size += len;
        pack.files.push(file_index);
        if Sha256::digest(path.as_bytes())[0] == PACK_BOUNDARY_BYTE {
            self.close();
        }
        packed
    }

    pub(super) fn close(&mut self) {
        if let Some((hasher, mut pack)) = self.open.take() {
            pack.sha256 = hex::encode(hasher.finalize());
            self.done.push(pack);
        }
    }

    pub(super) fn finish(mut self) -> Vec<Pack> {
        self.close();
        self.done
    }
}
