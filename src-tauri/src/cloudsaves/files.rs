//! Walking the save folders: the local files, their hashes and the
//! fingerprint that says whether they changed.

use super::*;

pub(super) struct LocalFile {
    /// `locations/<index>/<rel>`
    pub(super) zip_path: String,
    pub(super) path: PathBuf,
    pub(super) size: u64,
    pub(super) modified: Option<SystemTime>,
}

#[derive(Default)]
pub(super) struct Walked {
    pub(super) files: Vec<LocalFile>,
    pub(super) volatile: Vec<LocalFile>,
    /// Staged files left by an interrupted restore.
    pub(super) stray: Vec<PathBuf>,
}

pub(super) fn tmp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!(".{name}{TMP_SUFFIX}"))
}

/// The files on disk, sorted by zip path. Symlinks are never followed.
pub(super) fn walk(locs: &[Location]) -> Result<Walked> {
    let mut w = Walked::default();
    for loc in locs {
        let add = |w: &mut Walked, rel: String, path: PathBuf, meta: &fs::Metadata| {
            let file = LocalFile {
                zip_path: format!("locations/{}/{rel}", loc.index),
                path,
                size: meta.len(),
                modified: meta.modified().ok(),
            };
            if loc.volatile(&rel) {
                w.volatile.push(file);
            } else {
                w.files.push(file);
            }
        };
        if let Rule::File(name) = &loc.rule {
            let path = loc.base.join(name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() => add(&mut w, name.clone(), path.clone(), &meta),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let tmp = tmp_path(&path);
            if tmp.is_file() {
                w.stray.push(tmp);
            }
            continue;
        }
        // A plain path that is a file (a single-file location first seen
        // before it existed): the same as `Rule::File`.
        if let Rule::All { name } = &loc.rule {
            if let Ok(meta) = fs::symlink_metadata(&loc.base) {
                if meta.is_file() {
                    add(&mut w, name.clone(), loc.base.clone(), &meta);
                    let tmp = tmp_path(&loc.base);
                    if tmp.is_file() {
                        w.stray.push(tmp);
                    }
                    continue;
                }
            }
        }
        let mut stack = vec![(loc.base.clone(), String::new())];
        while let Some((dir, rel_dir)) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                let entry = entry?;
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let rel = if rel_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                let meta = entry.metadata()?;
                if meta.is_dir() {
                    stack.push((entry.path(), rel));
                } else if meta.is_file() && name.ends_with(TMP_SUFFIX) {
                    w.stray.push(entry.path());
                } else if meta.is_file() && loc.includes(&rel) {
                    add(&mut w, rel, entry.path(), &meta);
                }
            }
        }
    }
    w.files.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    w.volatile.sort_by(|a, b| a.zip_path.cmp(&b.zip_path));
    Ok(w)
}

/// What's on disk right now.
pub(super) struct Scan {
    /// Save files (volatile ones left out).
    pub(super) files: Vec<LocalFile>,
    pub(super) bytes: u64,
    /// Hash over the sorted (path, size, content hash) list of `files`.
    pub(super) fingerprint: String,
    /// The same over volatile files too: what older versions stored.
    pub(super) legacy_fingerprint: String,
}

pub(super) fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// `(zip path, size, content hash, volatile)` lines into a fingerprint.
pub(super) fn fingerprint(
    lines: &mut [(String, u64, String, bool)],
    with_volatile: bool,
) -> String {
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    let mut h = Sha256::new();
    for (path, size, hash, volatile) in lines.iter() {
        if with_volatile || !volatile {
            h.update(format!("{path}\0{size}\0{hash}\n"));
        }
    }
    hex::encode(h.finalize())
}

pub(super) fn scan(locs: &[Location]) -> Result<Scan> {
    let w = walk(locs)?;
    let mut lines = Vec::with_capacity(w.files.len() + w.volatile.len());
    for (f, volatile) in w
        .files
        .iter()
        .map(|f| (f, false))
        .chain(w.volatile.iter().map(|f| (f, true)))
    {
        lines.push((f.zip_path.clone(), f.size, hash_file(&f.path)?, volatile));
    }
    Ok(Scan {
        bytes: w.files.iter().map(|f| f.size).sum(),
        fingerprint: fingerprint(&mut lines, false),
        legacy_fingerprint: fingerprint(&mut lines, true),
        files: w.files,
    })
}

impl Scan {
    pub(super) fn newest(&self) -> Option<String> {
        self.files
            .iter()
            .filter_map(|f| f.modified)
            .max()
            .map(|t| DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub(super) fn describe(&self) -> String {
        format!(
            "{} files, {} bytes, fingerprint {}, newest change {}",
            self.files.len(),
            self.bytes,
            short(&self.fingerprint),
            self.newest().as_deref().unwrap_or("-")
        )
    }

    pub(super) fn view<'a>(&'a self, bases: &'a [String]) -> Local<'a> {
        Local {
            files: self.files.len(),
            fingerprint: &self.fingerprint,
            legacy_fingerprint: &self.legacy_fingerprint,
            bases,
        }
    }
}
