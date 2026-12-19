//! Uploading a game version from this computer (admins only, API §4).
//!
//! 1. Scan the folder and build the version's manifest exactly the way the
//!    server indexes folders (same walk order, chunking and packing), so
//!    identical files produce identical chunk and pack hashes.
//! 2. Send the manifest. The server answers with the blobs (chunks and packs,
//!    named by SHA-256) it doesn't have yet in the library's storage.
//! 3. Send only those, then finish. Re-uploading something the server already
//!    has sends nothing; a patch sends only what changed.
//!
//! Each upload is saved locally (`<data>/uploads/<key>.json` plus the
//! manifest in `<key>.manifest.json`), so after a crash or restart it resumes
//! by asking the server what's still missing. Resuming is refused if a file
//! changed since the manifest was built.
//!
//! Emits `uploads:progress` (`UploadProgress`) about twice a second,
//! `uploads:changed` when an upload is registered with the server,
//! `uploads:finished` (`UploadDone`) at the end, and `library:changed`.

mod blobs;
mod list;
mod manifest;
mod progress;
mod records;
mod scan;
mod start;
#[cfg(test)]
mod tests;
mod transfer;

use self::{blobs::*, manifest::*, records::*, transfer::*};
pub use self::{list::*, progress::*, scan::*, start::*};

/// Blobs in flight at once (the API suggests 2–4).
const PARALLEL_BLOBS: usize = 3;
const MAX_NETWORK_RETRIES: u32 = 8;
const MAX_STORAGE_RETRIES: u32 = 6;
/// Server-written file at the top of a version folder; never part of a version.
const VERSION_FILE: &str = "ferric.version.toml";
/// A pack ends after a file whose path hash starts with this byte (1 in 256
/// files), so adding or removing a file reshapes only its own pack.
const PACK_BOUNDARY_BYTE: u8 = 0;
/// The id an upload has while its manifest is built, before the server
/// assigns one. Only one upload runs at a time.
pub const PREPARING: &str = "preparing";
