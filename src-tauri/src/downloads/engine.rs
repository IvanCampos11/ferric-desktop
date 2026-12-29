//! Brings an install folder to exactly match a version's manifest.
//!
//! One routine covers every case from the API docs:
//!
//! 1. Fetch and validate the manifest.
//! 2. Create every file at its final size (fixing anything in the way).
//! 3. Decide which chunks to fetch:
//!    - install: every chunk,
//!    - update: the chunks listed by `/delta`,
//!    - verify/repair (or update without a usable delta): chunks whose local
//!      hash doesn't match.
//!
//!    Small files in format 2 manifests come in packs. Each is tracked as a
//!    single "piece" (the whole file, checked against its own hash), and the
//!    pieces to fetch are grouped into pack downloads at the end.
//!
//!    Chunks already in the journal are skipped, which makes all three
//!    resumable.
//! 4. Download chunks in parallel, verify each SHA-256 *before* writing it,
//!    write it at its offset, fsync, then journal it (see `transfer`).
//! 5. Fix executable bits and delete files that don't belong.

use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use globset::GlobSet;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::{
    journal::{ChunkRef, Journal},
    transfer::{self, Unit},
    Kind, Phase, Progress,
};
use crate::{
    api::{ApiClient, Delta, Manifest},
    error::{Error, Result},
    fsutil, installs, paths,
};

/// The API caps packs at 16 MiB; allow some slack.
const MAX_PACK_SIZE: u64 = 64 << 20;
/// Larger chunks than this are refused (they'd need too much memory).
const MAX_CHUNK_SIZE: u64 = 1 << 30;

pub struct Job<'a> {
    pub api: &'a ApiClient,
    pub version_id: &'a str,
    pub kind: Kind,
    /// Installed version, for updates.
    pub from: Option<&'a str>,
    pub dir: &'a Path,
    pub journal: &'a Path,
    /// Ignore previous progress and re-hash everything.
    pub reset_journal: bool,
    /// Paths (relative to `dir`) that cleanup must never delete (saves).
    pub protected: &'a GlobSet,
    pub max_parallel: usize,
    /// Looks for other PCs on the network to download from.
    pub lan: Option<&'a crate::lan::Finder>,
    pub cancel: &'a CancellationToken,
    pub progress: &'a Arc<Progress>,
}

/// Validated manifest plus each file's safe relative path.
pub(super) struct Plan {
    pub manifest: Manifest,
    pub rel: Vec<PathBuf>,
}

impl Plan {
    /// Offset and length of a piece within its file (a packed file is one
    /// piece covering the whole file).
    pub fn range(&self, c: ChunkRef) -> (u64, u64) {
        let f = &self.manifest.files[c.file];
        if f.pack.is_some() {
            return (0, f.size);
        }
        let offset = c.chunk as u64 * self.manifest.chunk_size;
        (offset, self.manifest.chunk_size.min(f.size - offset))
    }

    /// Expected SHA-256 of a piece. Validation guarantees it exists.
    pub fn hash(&self, c: ChunkRef) -> &str {
        self.manifest.files[c.file]
            .piece_hash(c.chunk)
            .unwrap_or_default()
    }

    fn all_chunks(&self) -> impl Iterator<Item = ChunkRef> + '_ {
        self.manifest
            .files
            .iter()
            .enumerate()
            .flat_map(|(file, f)| (0..f.piece_count()).map(move |chunk| ChunkRef { file, chunk }))
    }

    fn bytes(&self, chunks: &[ChunkRef]) -> u64 {
        chunks.iter().map(|c| self.range(*c).1).sum()
    }

    /// What to request for these pieces: chunks as they are, packed files
    /// grouped into their packs (each pack once).
    fn units(&self, pieces: &[ChunkRef]) -> Vec<Unit> {
        let mut seen_packs = HashSet::new();
        pieces
            .iter()
            .filter_map(|&c| match &self.manifest.files[c.file].pack {
                Some(p) => seen_packs.insert(p.index).then_some(Unit::Pack(p.index)),
                None => Some(Unit::Chunk(c)),
            })
            .collect()
    }

    /// Bytes to download for a unit.
    pub fn unit_len(&self, u: Unit) -> u64 {
        match u {
            Unit::Chunk(c) => self.range(c).1,
            Unit::Pack(p) => self.manifest.packs[p].size,
        }
    }

    /// The pieces of every file in pack `p`.
    pub fn pack_pieces(&self, p: usize) -> impl Iterator<Item = ChunkRef> + '_ {
        self.manifest.packs[p]
            .files
            .iter()
            .map(|&file| ChunkRef { file, chunk: 0 })
    }
}

/// Returns the manifest the install now matches.
pub async fn run(job: Job<'_>) -> Result<Manifest> {
    job.progress.set_phase(Phase::Preparing, 0);
    let manifest = job.api.manifest(job.version_id).await?.manifest;
    let plan = Arc::new(validate(manifest)?);
    check_cancel(job.cancel)?;
    // Fail early, with the numbers, instead of halfway through.
    if job.kind != Kind::Verify {
        let needed = super::space::extra_bytes(job.dir, &plan.manifest, &plan.rel);
        let what = if job.kind == Kind::Update {
            "update"
        } else {
            "install"
        };
        crate::disk::ensure_room(job.dir, needed, what)?;
    }

    job.progress.touch_files();
    let fresh = blocking({
        let (plan, dir) = (plan.clone(), job.dir.to_path_buf());
        move || Ok(prepare_files(&dir, &plan)?)
    })
    .await?;
    let journal = Arc::new(Journal::open(
        job.journal,
        job.version_id,
        &plan.manifest,
        &fresh,
        job.reset_journal,
    )?);

    let mut kind = job.kind;
    let mut removed = Vec::new();
    let mut chunks = match kind {
        Kind::Install => Some(plan.all_chunks().collect()),
        Kind::Update => {
            let delta = delta_chunks(&job, &plan).await?;
            delta.map(|(chunks, rm)| {
                removed = rm;
                chunks
            })
        }
        Kind::Verify => None,
    };
    if chunks.is_none() {
        kind = Kind::Verify;
        chunks = Some(verify_chunks(&job, &plan, &fresh, &journal).await?);
    }
    let todo: Vec<ChunkRef> = chunks
        .unwrap_or_default()
        .into_iter()
        .filter(|c| !journal.contains(*c))
        .collect();

    let units = plan.units(&todo);
    let total = units.iter().map(|u| plan.unit_len(*u)).sum();
    let peers = match job.lan {
        Some(finder) if !units.is_empty() => finder.find(job.version_id, &plan.manifest).await,
        _ => None,
    };
    check_cancel(job.cancel)?;
    job.progress.set_phase(Phase::Downloading, total);
    transfer::download(
        transfer::Download {
            api: job.api,
            version_id: job.version_id,
            dir: job.dir,
            plan: &plan,
            journal: &journal,
            max_parallel: job.max_parallel,
            peers,
            cancel: job.cancel,
            progress: job.progress,
        },
        units,
    )
    .await?;

    job.progress.set_phase(Phase::Finalizing, 0);
    blocking({
        let (plan, dir, protected) = (plan.clone(), job.dir.to_path_buf(), job.protected.clone());
        move || {
            Ok(finalize(
                &dir,
                &plan,
                &removed,
                kind == Kind::Verify,
                &protected,
            )?)
        }
    })
    .await?;

    if let Ok(j) = Arc::try_unwrap(journal) {
        j.delete();
    }
    Ok(match Arc::try_unwrap(plan) {
        Ok(p) => p.manifest,
        Err(p) => p.manifest.clone(),
    })
}

fn validate(manifest: Manifest) -> Result<Plan> {
    let bad = |m: String| Error::invalid(format!("The server sent an invalid manifest: {m}"));
    if !matches!(manifest.format, 1 | 2) {
        return Err(Error::invalid(
            "This version uses a newer download format. Please update Ferric.",
        ));
    }
    if manifest.format == 1
        && (!manifest.packs.is_empty() || manifest.files.iter().any(|f| f.pack.is_some()))
    {
        return Err(bad("packs in a format 1 manifest".into()));
    }
    let cs = manifest.chunk_size;
    if cs == 0 || cs > MAX_CHUNK_SIZE {
        return Err(bad(format!("chunk size {cs}")));
    }
    let mut rel = Vec::with_capacity(manifest.files.len());
    let mut seen = HashSet::new();
    for f in &manifest.files {
        let p = paths::safe_relative(&f.path)?;
        // Case-insensitive so the same plan works on Windows/macOS filesystems.
        if !seen.insert(f.path.to_lowercase()) {
            return Err(bad(format!("duplicate path {:?}", f.path)));
        }
        let chunks_ok = match &f.pack {
            // Packed: one whole-file hash; position checked with the packs below.
            Some(p) => f.chunks.is_empty() && f.size > 0 && p.index < manifest.packs.len(),
            None => f.chunks.len() as u64 == f.size.div_ceil(cs),
        };
        if !chunks_ok {
            return Err(bad(format!("wrong chunks or pack for {:?}", f.path)));
        }
        if !(0..f.piece_count()).all(|i| f.piece_hash(i).is_some_and(is_sha256)) {
            return Err(bad(format!("bad hash for {:?}", f.path)));
        }
        rel.push(p);
    }
    // Each pack is exactly its files' bytes, back to back, and every packed
    // file is in the pack it names. This keeps every write inside the pack.
    let mut packed = vec![false; manifest.files.len()];
    for (pi, pack) in manifest.packs.iter().enumerate() {
        if pack.size > MAX_PACK_SIZE || !is_sha256(&pack.sha256) {
            return Err(bad(format!("pack {pi} has a bad size or hash")));
        }
        let mut offset = 0;
        for &fi in &pack.files {
            let f = manifest.files.get(fi);
            match f.and_then(|f| f.pack.as_ref()) {
                Some(r) if r.index == pi && r.offset == offset && !packed[fi] => {
                    packed[fi] = true;
                    offset += f.map_or(0, |f| f.size);
                }
                _ => return Err(bad(format!("pack {pi} doesn't match its files"))),
            }
        }
        if offset != pack.size {
            return Err(bad(format!("pack {pi} size doesn't match its files")));
        }
    }
    if let Some(f) = manifest
        .files
        .iter()
        .zip(&packed)
        .find(|(f, p)| f.pack.is_some() && !**p)
    {
        return Err(bad(format!("{:?} isn't in its pack", f.0.path)));
    }

    // A path can't be both a file and a folder ("data" and "data/x").
    for p in &rel {
        for a in p.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()) {
            let a = a.to_string_lossy().replace('\\', "/").to_lowercase();
            if seen.contains(&a) {
                return Err(bad(format!("{a:?} is both a file and a folder")));
            }
        }
    }
    Ok(Plan { manifest, rel })
}

/// Creates every folder, and every file at its final size. Returns the indices
/// of files that didn't exist before (no point hashing those).
///
/// Packed files that don't exist yet are left for the pack writer, which
/// creates them as it writes them: with tens of thousands of small files,
/// touching each one twice is most of the install time.
fn prepare_files(dir: &Path, plan: &Plan) -> io::Result<HashSet<usize>> {
    fs::create_dir_all(dir)?;
    // Each folder once, parents first (paths sort parent-before-child).
    let folders: BTreeSet<&Path> = plan
        .rel
        .iter()
        .flat_map(|rel| rel.ancestors().skip(1))
        .filter(|a| !a.as_os_str().is_empty())
        .collect();
    for folder in folders {
        let p = dir.join(folder);
        match fs::symlink_metadata(&p) {
            Ok(md) if md.is_dir() => {}
            // A file or symlink where a folder needs to be: never write through it.
            Ok(_) => {
                fs::remove_file(&p)?;
                fs::create_dir(&p)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&p)?,
            Err(e) => return Err(e),
        }
    }

    let mut fresh = HashSet::new();
    for (i, (f, rel)) in plan.manifest.files.iter().zip(&plan.rel).enumerate() {
        let path = dir.join(rel);
        let existed = match fs::symlink_metadata(&path) {
            Ok(md) if md.is_file() => true,
            Ok(md) if md.is_dir() => {
                fs::remove_dir_all(&path)?;
                false
            }
            // Never write through a symlink.
            Ok(_) => {
                fs::remove_file(&path)?;
                false
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        if !existed {
            fresh.insert(i);
            if f.pack.is_some() {
                continue;
            }
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        if file.metadata()?.len() != f.size {
            file.set_len(f.size)?;
        }
    }
    Ok(fresh)
}

/// Chunks to fetch according to `/delta`, plus paths to delete. `None` means
/// "no usable delta, fall back to verifying".
async fn delta_chunks(job: &Job<'_>, plan: &Plan) -> Result<Option<(Vec<ChunkRef>, Vec<String>)>> {
    let Some(from) = job.from else {
        return Ok(None);
    };
    let delta = match job.api.delta(job.version_id, from).await {
        Ok(d) => d,
        Err(e) if e.is_api("not_found") => {
            log::info!("delta from {from} not available; verifying instead");
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    match delta_plan(plan, &delta) {
        Some(chunks) => Ok(Some((chunks, delta.removed))),
        None => {
            log::warn!("delta from {from} doesn't match the manifest; verifying instead");
            Ok(None)
        }
    }
}

fn is_sha256(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
}

fn delta_plan(plan: &Plan, delta: &Delta) -> Option<Vec<ChunkRef>> {
    if delta.chunk_size != plan.manifest.chunk_size {
        return None;
    }
    let mut out = Vec::new();
    for df in &delta.files {
        let f = plan.manifest.files.get(df.index)?;
        if f.path != df.path {
            return None;
        }
        for &chunk in &df.chunks {
            if f.pack.is_some() || chunk >= f.chunks.len() {
                return None;
            }
            out.push(ChunkRef {
                file: df.index,
                chunk,
            });
        }
    }
    // Every file in a listed pack gets rewritten (unchanged ones harmlessly).
    for &p in &delta.packs {
        if p >= plan.manifest.packs.len() {
            return None;
        }
        out.extend(plan.pack_pieces(p));
    }
    Some(out)
}

/// Hashes local chunks in parallel and returns the ones that need fetching.
/// Good chunks are journaled so an interrupted verify resumes quickly.
async fn verify_chunks(
    job: &Job<'_>,
    plan: &Arc<Plan>,
    fresh: &HashSet<usize>,
    journal: &Arc<Journal>,
) -> Result<Vec<ChunkRef>> {
    let (mut needed, to_hash): (Vec<_>, Vec<_>) = plan
        .all_chunks()
        .filter(|c| !journal.contains(*c))
        .partition(|c| fresh.contains(&c.file));
    job.progress
        .set_phase(Phase::Verifying, plan.bytes(&to_hash));

    let to_hash = Arc::new(to_hash);
    let next = Arc::new(AtomicUsize::new(0));
    let workers = std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .min(4);
    let mut set = JoinSet::new();
    for _ in 0..workers {
        let (plan, journal, to_hash, next) =
            (plan.clone(), journal.clone(), to_hash.clone(), next.clone());
        let (dir, cancel, progress) = (
            job.dir.to_path_buf(),
            job.cancel.clone(),
            job.progress.clone(),
        );
        set.spawn_blocking(move || -> Result<Vec<ChunkRef>> {
            let mut bad = Vec::new();
            loop {
                check_cancel(&cancel)?;
                let Some(&c) = to_hash.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    return Ok(bad);
                };
                let (offset, len) = plan.range(c);
                let expected = plan.hash(c);
                let local = fsutil::hash_range(&dir.join(&plan.rel[c.file]), offset, len)?;
                if local.is_some_and(|h| h.eq_ignore_ascii_case(expected)) {
                    journal.record(c, expected)?;
                } else {
                    bad.push(c);
                }
                progress.add(len);
            }
        });
    }
    while let Some(r) = set.join_next().await {
        needed.extend(r??);
    }
    Ok(needed)
}

fn finalize(
    dir: &Path,
    plan: &Plan,
    removed: &[String],
    cleanup: bool,
    protected: &GlobSet,
) -> io::Result<()> {
    #[cfg(unix)]
    for (f, rel) in plan.manifest.files.iter().zip(&plan.rel) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(rel);
        let mode = fs::metadata(&path)?.permissions().mode();
        let want = if f.executable {
            mode | 0o111
        } else {
            mode & !0o111
        };
        if want != mode {
            fs::set_permissions(&path, fs::Permissions::from_mode(want))?;
        }
    }

    let keep: HashSet<&Path> = plan.rel.iter().map(PathBuf::as_path).collect();
    for p in removed {
        match paths::safe_relative(p) {
            Ok(rel) if !keep.contains(rel.as_path()) && !protected.is_match(&rel) => {
                let path = dir.join(&rel);
                if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
                    fsutil::remove_file_if_exists(&path)?;
                }
            }
            Ok(_) => {}
            Err(e) => log::warn!("ignoring removed path: {e}"),
        }
    }
    if cleanup {
        remove_extraneous(dir, Path::new(""), &keep, protected)?;
    }
    Ok(())
}

/// Deletes files the manifest doesn't know about (repair), sparing saves and
/// our marker file. Symlinks are deleted, never followed.
fn remove_extraneous(
    root: &Path,
    rel: &Path,
    keep: &HashSet<&Path>,
    protected: &GlobSet,
) -> io::Result<()> {
    for entry in fs::read_dir(root.join(rel))? {
        let entry = entry?;
        let r = rel.join(entry.file_name());
        if r.as_os_str() == installs::MARKER || protected.is_match(&r) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            remove_extraneous(root, &r, keep, protected)?;
        } else if !keep.contains(r.as_path()) {
            log::info!("repair: removing {}", r.display());
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ManifestFile;

    fn file(path: &str, size: u64, n: usize) -> ManifestFile {
        ManifestFile {
            path: path.into(),
            size,
            executable: false,
            chunks: vec!["a".repeat(64); n],
            pack: None,
        }
    }

    fn manifest(files: Vec<ManifestFile>) -> Manifest {
        Manifest {
            format: 1,
            chunk_size: 10,
            total_size: 0,
            files,
            packs: vec![],
        }
    }

    fn packed(path: &str, size: u64, index: usize, offset: u64) -> ManifestFile {
        ManifestFile {
            pack: Some(crate::api::PackRef {
                index,
                offset,
                sha256: "b".repeat(64),
            }),
            ..file(path, size, 0)
        }
    }

    /// Format 2: one big chunked file plus two packed files in pack 0.
    fn packed_manifest(pack_files: Vec<usize>, pack_size: u64) -> Manifest {
        Manifest {
            format: 2,
            chunk_size: 10,
            total_size: 0,
            files: vec![
                file("big", 25, 3),
                packed("s/a", 3, 0, 0),
                packed("s/b", 4, 0, 3),
            ],
            packs: vec![crate::api::Pack {
                size: pack_size,
                sha256: "c".repeat(64),
                files: pack_files,
            }],
        }
    }

    #[test]
    fn validates_packs() {
        let plan = validate(packed_manifest(vec![1, 2], 7)).unwrap();
        assert_eq!(plan.all_chunks().count(), 5, "3 chunks + 2 packed files");
        assert_eq!(plan.range(ChunkRef { file: 2, chunk: 0 }), (0, 4));
        let all: Vec<_> = plan.all_chunks().collect();
        assert_eq!(
            plan.units(&all),
            [
                Unit::Chunk(ChunkRef { file: 0, chunk: 0 }),
                Unit::Chunk(ChunkRef { file: 0, chunk: 1 }),
                Unit::Chunk(ChunkRef { file: 0, chunk: 2 }),
                Unit::Pack(0),
            ]
        );
        assert_eq!(plan.unit_len(Unit::Pack(0)), 7);

        assert!(
            validate(packed_manifest(vec![2, 1], 7)).is_err(),
            "out of order"
        );
        assert!(
            validate(packed_manifest(vec![1, 2], 8)).is_err(),
            "size mismatch"
        );
        assert!(
            validate(packed_manifest(vec![1], 3)).is_err(),
            "file missing from pack"
        );
        assert!(
            validate(packed_manifest(vec![1, 1, 2], 10)).is_err(),
            "file twice"
        );
        let mut m = packed_manifest(vec![1, 2], 7);
        m.format = 1;
        assert!(validate(m).is_err(), "packs need format 2");
        let mut m = packed_manifest(vec![1, 2], 7);
        m.format = 3;
        assert!(validate(m).is_err(), "unknown format");
    }

    #[test]
    fn delta_packs() {
        let plan = validate(packed_manifest(vec![1, 2], 7)).unwrap();
        let delta = Delta {
            chunk_size: 10,
            files: vec![],
            packs: vec![0],
            removed: vec![],
        };
        assert_eq!(
            delta_plan(&plan, &delta).unwrap(),
            [
                ChunkRef { file: 1, chunk: 0 },
                ChunkRef { file: 2, chunk: 0 }
            ]
        );
        let bad = Delta {
            packs: vec![1],
            ..delta
        };
        assert!(delta_plan(&plan, &bad).is_none());
    }

    #[test]
    fn validates_manifests() {
        assert!(validate(manifest(vec![file("a", 25, 3), file("b/c", 0, 0)])).is_ok());
        assert!(
            validate(manifest(vec![file("a", 25, 2)])).is_err(),
            "chunk count"
        );
        assert!(
            validate(manifest(vec![file("../a", 1, 1)])).is_err(),
            "escape"
        );
        assert!(
            validate(manifest(vec![file("a", 1, 1), file("A", 1, 1)])).is_err(),
            "dupe"
        );
        assert!(
            validate(manifest(vec![file("a", 1, 1), file("a/b", 1, 1)])).is_err(),
            "file+dir"
        );
    }

    #[test]
    fn chunk_ranges() {
        let plan = validate(manifest(vec![file("a", 25, 3)])).unwrap();
        assert_eq!(plan.range(ChunkRef { file: 0, chunk: 0 }), (0, 10));
        assert_eq!(plan.range(ChunkRef { file: 0, chunk: 2 }), (20, 5));
    }

    #[test]
    fn delta_must_match_manifest() {
        let plan = validate(manifest(vec![file("a", 25, 3)])).unwrap();
        let delta = |path: &str, chunks: Vec<usize>| Delta {
            chunk_size: 10,
            files: vec![crate::api::DeltaFile {
                index: 0,
                path: path.into(),
                chunks,
            }],
            packs: vec![],
            removed: vec![],
        };
        assert_eq!(delta_plan(&plan, &delta("a", vec![0, 2])).unwrap().len(), 2);
        assert!(delta_plan(&plan, &delta("a", vec![3])).is_none());
        assert!(delta_plan(&plan, &delta("b", vec![0])).is_none());
    }

    #[test]
    fn prepare_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::write(d.join("data"), "old file where a folder is needed").unwrap();
        fs::create_dir_all(d.join("Saves")).unwrap();
        fs::write(d.join("Saves/slot1"), "precious").unwrap();
        fs::write(d.join("stray.txt"), "x").unwrap();
        fs::write(d.join(installs::MARKER), "g").unwrap();

        let plan = validate(manifest(vec![file("data/x", 15, 2), file("empty", 0, 0)])).unwrap();
        let fresh = prepare_files(d, &plan).unwrap();
        assert_eq!(fresh.len(), 2);
        assert_eq!(fs::metadata(d.join("data/x")).unwrap().len(), 15);
        assert!(d.join("empty").is_file());

        let game: crate::api::Game = serde_json::from_value(serde_json::json!({
            "id": "g",
            "save_locations": [{ "platform": crate::library::host_platform(), "path": "{game}/Saves" }]
        }))
        .unwrap();
        finalize(
            d,
            &plan,
            &[],
            true,
            &crate::saves::protected_globs(&game, crate::library::host_platform()),
        )
        .unwrap();
        assert!(!d.join("stray.txt").exists());
        assert!(d.join("Saves/slot1").exists());
        assert!(d.join(installs::MARKER).exists());
    }
}
