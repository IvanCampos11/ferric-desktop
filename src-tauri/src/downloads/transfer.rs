//! The download pipeline: chunks and packs go from the network to disk in two
//! stages. A pack (format 2) bundles many small files into one request; once
//! its hash checks out, the writers split it back into files.
//!
//! ```text
//!   fetchers (N parallel HTTP/1.1 connections)        writers (4 blocking threads)
//!   GET chunk → hash while streaming → verified ──▶  pwrite → fsync → journal
//! ```
//!
//! - Each fetcher has its own TCP connection, so one slow or lossy connection
//!   doesn't drag the others down (as it would multiplexed over HTTP/2).
//! - The SHA-256 is computed as bytes arrive, so nothing waits for hashing.
//! - A dropped or stalled connection resumes where it stopped with a `Range`
//!   request (if the server answers `206`), instead of refetching the chunk.
//! - A fetcher gives up its connection slot as soon as its chunk is verified;
//!   disk writes happen in the writer, so the network never waits for the disk.
//! - Writers fsync each chunk, then journal it. Several writers in parallel
//!   keep the disk busy while one waits on fsync.
//! - Memory is bounded: a chunk reserves its size from `MEMORY_BUDGET` before
//!   it's fetched and releases it once written.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};

use reqwest::{header, StatusCode};
use sha2::{Digest, Sha256};
use tokio::{
    sync::{mpsc, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use super::{
    engine::Plan,
    journal::{ChunkRef, Journal},
    Progress,
};
use crate::{
    api::ApiClient,
    error::{Error, Result},
    fsutil,
    lan::{Miss, Peers},
};

/// Memory for chunks being fetched plus verified chunks waiting to be written.
const MEMORY_BUDGET: u64 = 768 << 20;
/// No bytes for this long means the connection is dead; reconnect.
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
/// Network retries per chunk. With Range resumption little is lost per retry.
const MAX_NETWORK_RETRIES: u32 = 8;
/// `503 storage_unavailable` retries: 30 s, 1, 2, 4, 5, 5 min (~17 min).
const MAX_STORAGE_RETRIES: u32 = 6;

/// Parallel disk writers. Concurrent I/O keeps SSDs and dm-crypt busy, and
/// one writer's fsync doesn't hold up the others.
const WRITERS: usize = 4;

pub struct Download<'a> {
    pub api: &'a ApiClient,
    pub version_id: &'a str,
    pub dir: &'a Path,
    pub plan: &'a Arc<Plan>,
    pub journal: &'a Arc<Journal>,
    pub max_parallel: usize,
    /// Other PCs on the network that have this version (tried first).
    pub peers: Option<Arc<Peers>>,
    pub cancel: &'a CancellationToken,
    pub progress: &'a Arc<Progress>,
}

/// One download request: a chunk of a large file, or a pack of small files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unit {
    Chunk(ChunkRef),
    Pack(usize),
}

struct Verified {
    unit: Unit,
    data: Vec<u8>,
    /// Memory reservation; released when the chunk is on disk.
    _memory: OwnedSemaphorePermit,
}

pub async fn download(d: Download<'_>, todo: Vec<Unit>) -> Result<()> {
    if todo.is_empty() {
        return Ok(());
    }
    let budget_kib = (MEMORY_BUDGET >> 10) as u32;
    let memory = Arc::new(Semaphore::new(budget_kib as usize));
    let connections = Arc::new(Semaphore::new(d.max_parallel.clamp(1, 32)));
    // Cancelled by the user, or by us when something fails for good.
    let stop = d.cancel.child_token();

    let (tx, rx) = mpsc::channel::<Verified>(64);
    let rx = Arc::new(parking_lot::Mutex::new(rx));
    let mut writers = JoinSet::new();
    for _ in 0..WRITERS {
        let (plan, journal, dir) = (d.plan.clone(), d.journal.clone(), d.dir.to_path_buf());
        let (rx, stop) = (rx.clone(), stop.clone());
        writers.spawn_blocking(move || {
            let result = write_loop(&plan, &journal, &dir, &rx);
            if result.is_err() {
                stop.cancel(); // no point downloading what can't be written
            }
            result
        });
    }

    let mut set = JoinSet::new();
    let mut first_err: Option<Error> = None;
    let mut note = |e: Error, stop: &CancellationToken| {
        stop.cancel();
        if first_err
            .as_ref()
            .is_none_or(|f| matches!(f, Error::Cancelled))
        {
            first_err = Some(e);
        }
    };

    for unit in todo {
        let len = d.plan.unit_len(unit);
        // A chunk bigger than the whole budget takes all of it.
        let kib = ((len >> 10) as u32 + 1).min(budget_kib);
        let (mem, conn) = tokio::select! {
            permits = async {
                let mem = memory.clone().acquire_many_owned(kib).await;
                let conn = connections.clone().acquire_owned().await;
                (mem, conn)
            } => permits,
            _ = stop.cancelled() => break,
        };
        let (mem, conn) = (mem.expect("never closed"), conn.expect("never closed"));
        // A speed limit (which can change mid-download) allows fewer at once.
        while set.len() >= d.progress.limit().connections(d.max_parallel.clamp(1, 32)) {
            let Some(r) = set.join_next().await else {
                break;
            };
            if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
                note(e, &stop);
            }
        }
        if stop.is_cancelled() {
            break;
        }
        let fetcher = Fetcher {
            api: d.api.clone(),
            version_id: d.version_id.to_string(),
            expected: match unit {
                Unit::Chunk(c) => d.plan.hash(c),
                Unit::Pack(p) => &d.plan.manifest.packs[p].sha256,
            }
            .to_ascii_lowercase(),
            progress: d.progress.clone(),
            peers: d.peers.clone(),
            cancel: stop.clone(),
            unit,
            len,
        };
        let (tx, plan) = (tx.clone(), d.plan.clone());
        set.spawn(async move {
            let mut data = fetcher.fetch().await?;
            drop(conn); // the next download can start while this one is written
            if let Unit::Pack(p) = unit {
                data =
                    tokio::task::spawn_blocking(move || check_pack_files(&plan, p, data)).await??;
            }
            tx.send(Verified {
                unit,
                data,
                _memory: mem,
            })
            .await
            .map_err(|_| Error::Internal("the disk writer stopped".into()))
        });
        while let Some(r) = set.try_join_next() {
            if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
                note(e, &stop);
            }
        }
    }
    while let Some(r) = set.join_next().await {
        if let Err(e) = r.map_err(Error::from).and_then(|r| r) {
            note(e, &stop);
        }
    }
    // Everything verified so far still gets written and journaled, even when
    // cancelling, so a resume doesn't fetch it again.
    drop(tx);
    while let Some(written) = writers.join_next().await {
        written??;
    }
    if d.cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    first_err.map_or(Ok(()), Err)
}

struct Fetcher {
    api: ApiClient,
    version_id: String,
    expected: String,
    progress: Arc<Progress>,
    peers: Option<Arc<Peers>>,
    cancel: CancellationToken,
    unit: Unit,
    len: u64,
}

impl Fetcher {
    /// Gets one chunk or pack from a peer on the network if one has it, and
    /// otherwise (or if the peer fails) from the server.
    async fn fetch(&self) -> Result<Vec<u8>> {
        if let Some(peers) = &self.peers {
            match peers
                .fetch(&self.expected, self.len, &self.progress, &self.cancel)
                .await
            {
                Ok(data) => {
                    self.progress.fetched(self.len, true);
                    return Ok(data);
                }
                Err(Miss::Cancelled) => return Err(Error::Cancelled),
                Err(Miss::Unavailable | Miss::Banned) => {}
            }
        }
        let data = self.fetch_from_server().await?;
        self.progress.fetched(self.len, false);
        Ok(data)
    }

    /// Downloads and verifies one chunk or pack, retrying and resuming as needed.
    async fn fetch_from_server(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(self.len as usize);
        let mut hasher = Sha256::new();
        let mut network_failures = 0;
        let mut storage_failures = 0;
        let mut hash_failures = 0;
        let mut failed_at = 0;
        loop {
            match self.fetch_into(&mut buf, &mut hasher).await {
                Ok(()) => {
                    if hex::encode(hasher.finalize_reset()) == self.expected {
                        return Ok(buf);
                    }
                    // Per the API docs: retry a hash mismatch once, then give up
                    // so the manifest gets re-fetched.
                    self.restart(&mut buf, &mut hasher);
                    hash_failures += 1;
                    if hash_failures > 1 {
                        return Err(Error::ManifestChanged);
                    }
                }
                Err(e) if e.is_storage_unavailable() && storage_failures < MAX_STORAGE_RETRIES => {
                    storage_failures += 1;
                    let delay = crate::error::storage_backoff(storage_failures);
                    log::warn!(
                        "storage unavailable for {:?}; retrying in {delay:?}",
                        self.unit
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.cancel.cancelled() => {
                            self.restart(&mut buf, &mut hasher);
                            return Err(Error::Cancelled);
                        }
                    }
                }
                Err(e) if e.is_retryable() && network_failures < MAX_NETWORK_RETRIES => {
                    // Under a speed limit a sender may give up on a slow
                    // connection; that's not failing while data still arrives.
                    if self.progress.limit().rate() > 0 && buf.len() > failed_at {
                        network_failures = 0;
                    }
                    failed_at = buf.len();
                    network_failures += 1;
                    let delay = Duration::from_secs((1 << network_failures).min(8));
                    log::warn!(
                        "chunk {:?} interrupted at {}/{} bytes ({e}); retrying in {delay:?}",
                        self.unit,
                        buf.len(),
                        self.len
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.cancel.cancelled() => {
                            self.restart(&mut buf, &mut hasher);
                            return Err(Error::Cancelled);
                        }
                    }
                }
                Err(e) => {
                    self.restart(&mut buf, &mut hasher);
                    return Err(e);
                }
            }
        }
    }

    /// Drops partial data (and its share of the progress bar).
    fn restart(&self, buf: &mut Vec<u8>, hasher: &mut Sha256) {
        self.progress.sub(buf.len() as u64);
        buf.clear();
        hasher.reset();
    }

    /// Streams the rest of the chunk into `buf`, resuming from `buf.len()`.
    async fn fetch_into(&self, buf: &mut Vec<u8>, hasher: &mut Sha256) -> Result<()> {
        let from = (!buf.is_empty()).then_some(buf.len() as u64);
        let request = async {
            match self.unit {
                Unit::Chunk(c) => {
                    self.api
                        .chunk(&self.version_id, c.file, c.chunk, from)
                        .await
                }
                Unit::Pack(p) => self.api.pack(&self.version_id, p, from).await,
            }
        };
        let mut resp = tokio::select! {
            r = request => match r {
                // The server can't resume this range: start over.
                Err(Error::Api { status: 416, .. }) => {
                    self.restart(buf, hasher);
                    return Err(Error::Transient("range not satisfiable".into()));
                }
                Err(e) if e.is_api("conflict") => return Err(Error::ManifestChanged),
                r => r?,
            },
            _ = self.cancel.cancelled() => return Err(Error::Cancelled),
        };

        if resp.status() == StatusCode::PARTIAL_CONTENT {
            let expected = format!("bytes {}-", buf.len());
            let ok = resp
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with(&expected));
            if !ok {
                self.restart(buf, hasher);
                return Err(Error::Transient("unexpected Content-Range".into()));
            }
        } else if !buf.is_empty() {
            // The server ignored the Range header and sent the whole chunk.
            self.restart(buf, hasher);
        }

        let remaining = self.len - buf.len() as u64;
        if resp.content_length().is_some_and(|n| n != remaining) {
            return Err(Error::ManifestChanged);
        }
        loop {
            let next = tokio::select! {
                r = tokio::time::timeout(STALL_TIMEOUT, resp.chunk()) => {
                    r.map_err(|_| Error::Transient("connection stalled".into()))??
                }
                _ = self.cancel.cancelled() => return Err(Error::Cancelled),
            };
            let Some(bytes) = next else { break };
            if (buf.len() + bytes.len()) as u64 > self.len {
                return Err(Error::ManifestChanged);
            }
            hasher.update(&bytes);
            buf.extend_from_slice(&bytes);
            self.progress.add(bytes.len() as u64);
            tokio::select! {
                _ = self.progress.limit().take(bytes.len() as u64) => {}
                _ = self.cancel.cancelled() => return Err(Error::Cancelled),
            }
        }
        if buf.len() as u64 != self.len {
            return Err(Error::Transient("connection closed early".into()));
        }
        Ok(())
    }
}

/// One writer thread: takes verified chunks off the queue and writes them.
fn write_loop(
    plan: &Plan,
    journal: &Journal,
    dir: &Path,
    rx: &parking_lot::Mutex<mpsc::Receiver<Verified>>,
) -> io::Result<()> {
    loop {
        let Some(v) = rx.lock().blocking_recv() else {
            return Ok(());
        };
        match v.unit {
            Unit::Chunk(c) => write_piece(plan, journal, dir, c, &v.data)?,
            Unit::Pack(p) => write_pack(plan, journal, dir, p, &v.data)?,
        }
    }
}

/// Writes one verified piece at its offset, syncs it, then journals it.
fn write_piece(
    plan: &Plan,
    journal: &Journal,
    dir: &Path,
    c: ChunkRef,
    data: &[u8],
) -> io::Result<()> {
    let (offset, _) = plan.range(c);
    let file = OpenOptions::new()
        .write(true)
        .open(dir.join(&plan.rel[c.file]))?;
    write_all_at(&file, data, offset)?;
    // Durable before journaled, so the journal never claims missing data.
    // Syncing each piece right away also keeps the kernel's dirty-page backlog
    // small, which measured fastest (see `bench_install`).
    file.sync_data()?;
    journal.record(c, plan.hash(c))
}

/// Writes every file in a pack, makes them durable together, then journals
/// them. Syncing per pack instead of per file matters: a pack can hold
/// thousands of tiny files.
///
/// Files are closed as soon as they're written: keeping a whole pack's files
/// open at once (times several writers) runs out of file descriptors under a
/// 1024 limit, which AppImages and many desktops start with.
fn write_pack(plan: &Plan, journal: &Journal, dir: &Path, p: usize, data: &[u8]) -> io::Result<()> {
    let pieces: Vec<ChunkRef> = plan.pack_pieces(p).collect();
    // On Linux one open file is enough: `syncfs` flushes its whole filesystem.
    let mut keep: Option<File> = None;
    for &c in &pieces {
        let f = &plan.manifest.files[c.file];
        let start = f.pack.as_ref().map_or(0, |r| r.offset) as usize;
        // Packed files are always written whole, so create or truncate them.
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(&plan.rel[c.file]))?;
        file.write_all(&data[start..start + f.size as usize])?;
        if cfg!(target_os = "linux") {
            keep.get_or_insert(file);
        } else {
            file.sync_data()?;
        }
    }
    if let Some(file) = &keep {
        sync_filesystem(file)?;
    }
    for c in pieces {
        journal.record(c, plan.hash(c))?;
    }
    Ok(())
}

/// Makes every file written so far on `file`'s filesystem durable. On Linux
/// that's one `syncfs`, far faster than an fsync per tiny file.
fn sync_filesystem(file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the fd belongs to `file`, which is open for this call.
        if unsafe { libc::syncfs(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        file.sync_data()
    }
}

/// The pack's own hash already matched; also check each file inside it against
/// its manifest hash, so a bad manifest can't journal wrong data.
fn check_pack_files(plan: &Plan, p: usize, data: Vec<u8>) -> Result<Vec<u8>> {
    for c in plan.pack_pieces(p) {
        let f = &plan.manifest.files[c.file];
        let start = f.pack.as_ref().map_or(0, |r| r.offset) as usize;
        let bytes = &data[start..start + f.size as usize];
        if !fsutil::sha256_hex(bytes).eq_ignore_ascii_case(plan.hash(c)) {
            return Err(Error::ManifestChanged);
        }
    }
    Ok(data)
}

fn write_all_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(data, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut done = 0;
        while done < data.len() {
            let n = file.seek_write(&data[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            done += n;
        }
        Ok(())
    }
}
