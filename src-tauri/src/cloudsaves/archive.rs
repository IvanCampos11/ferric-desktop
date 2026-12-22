//! The snapshot zip: building it from local files, reading one back and
//! mapping its locations onto this device's.

use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Manifest {
    pub(super) format: u32,
    #[serde(default)]
    pub(super) game_id: String,
    #[serde(default)]
    pub(super) platform: String,
    #[serde(default)]
    pub(super) locations: Vec<ManifestLocation>,
    #[serde(default)]
    pub(super) created_at: String,
    /// Extras for the conflict dialog; other clients may leave them out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) files: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) bytes: Option<u64>,
    /// Newest modification time of the save files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) newest_modified_at: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct ManifestLocation {
    pub(super) index: usize,
    #[serde(default)]
    pub(super) path: String,
}

pub(super) fn zip_error(e: zip::result::ZipError) -> Error {
    Error::Internal(format!("save archive: {e}"))
}

/// Zips the scanned files with the shared manifest.
pub(super) fn build_zip(
    game_id: &str,
    platform: &str,
    locs: &[Location],
    scan: &Scan,
) -> Result<Vec<u8>> {
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
    let manifest = Manifest {
        format: 1,
        game_id: game_id.to_string(),
        platform: platform.to_string(),
        locations: locs
            .iter()
            .map(|l| ManifestLocation {
                index: l.index,
                path: l.template.clone(),
            })
            .collect(),
        created_at: now(),
        files: Some(scan.files.len()),
        bytes: Some(scan.bytes),
        newest_modified_at: scan.newest(),
    };
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(MANIFEST, opts).map_err(zip_error)?;
    zip.write_all(
        &serde_json::to_vec_pretty(&manifest).map_err(|e| Error::Internal(e.to_string()))?,
    )?;
    for f in &scan.files {
        zip.start_file(f.zip_path.as_str(), opts)
            .map_err(zip_error)?;
        zip.write_all(&fs::read(&f.path)?)?;
    }
    Ok(zip.finish().map_err(zip_error)?.into_inner())
}

pub(super) struct ArchiveFile {
    /// `/`-separated, checked by `paths::safe_relative`.
    pub(super) rel_str: String,
    pub(super) rel: PathBuf,
    pub(super) data: Vec<u8>,
}

/// A snapshot or backup, read and checked.
pub(super) struct Archive {
    pub(super) manifest: Manifest,
    pub(super) entries: BTreeMap<usize, Vec<ArchiveFile>>,
}

impl Archive {
    pub(super) fn save_files(&self) -> usize {
        self.entries
            .values()
            .flatten()
            .filter(|f| !is_volatile(&f.rel_str))
            .count()
    }

    pub(super) fn save_bytes(&self) -> u64 {
        self.entries
            .values()
            .flatten()
            .filter(|f| !is_volatile(&f.rel_str))
            .map(|f| f.data.len() as u64)
            .sum()
    }
}

/// Reads everything first, so a bad archive changes nothing on disk.
pub(super) fn read_archive(zip_bytes: &[u8]) -> Result<Archive> {
    let mut zip = zip::ZipArchive::new(Cursor::new(zip_bytes)).map_err(zip_error)?;
    let manifest: Manifest = {
        let mut f = zip
            .by_name(MANIFEST)
            .map_err(|_| Error::invalid("The cloud save isn't a Ferric save archive."))?;
        let mut buf = Vec::new();
        f.by_ref().take(1 << 20).read_to_end(&mut buf)?;
        serde_json::from_slice(&buf)
            .map_err(|_| Error::invalid("The cloud save's description is unreadable."))?
    };
    let mut entries: BTreeMap<usize, Vec<ArchiveFile>> = BTreeMap::new();
    let mut unpacked = 0u64;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(zip_error)?;
        let name = f.name().map_err(zip_error)?.into_owned();
        if f.is_dir() || name == MANIFEST {
            continue;
        }
        // Saves are plain files. Links, encrypted entries or anything else
        // could only come from a tampered archive, so refuse the whole thing.
        if f.is_symlink() || f.encrypted() || !f.is_file() {
            return Err(Error::invalid(
                "The cloud save holds links or other entries that aren't plain files.",
            ));
        }
        let Some((index, rel)) = name
            .strip_prefix("locations/")
            .and_then(|r| r.split_once('/'))
            .and_then(|(i, rel)| Some((i.parse::<usize>().ok()?, rel)))
        else {
            log::warn!("ignoring unexpected entry {name:?} in a save archive");
            continue;
        };
        let rel_path = paths::safe_relative(rel)?;
        unpacked = unpacked.saturating_add(f.size());
        if unpacked > MAX_UNPACKED {
            return Err(Error::invalid("The cloud save is too large to unpack."));
        }
        let size = f.size();
        let mut data = Vec::with_capacity(size as usize);
        f.by_ref().take(size + 1).read_to_end(&mut data)?;
        if data.len() as u64 != size {
            return Err(Error::invalid("The cloud save archive is damaged."));
        }
        entries.entry(index).or_default().push(ArchiveFile {
            rel_str: rel.to_string(),
            rel: rel_path,
            data,
        });
    }
    Ok(Archive { manifest, entries })
}

/// Save files in a zip on disk (for the backup list).
pub(super) fn count_zip_files(path: &Path) -> Option<usize> {
    let zip = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    let names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok().map(|n| n.to_string()))
        .collect();
    Some(
        names
            .iter()
            .filter(|n| *n != MANIFEST && !n.ends_with('/') && !is_volatile(n))
            .count(),
    )
}

/// Pairs each location in a snapshot with the local one it belongs to, as
/// `(index in the snapshot, position in locs)`. The same template wins (the
/// server's list may have been reordered or grown since); otherwise the same
/// index, for a template whose text changed.
pub(super) fn map_locations(
    manifest: &[ManifestLocation],
    locs: &[Location],
) -> Vec<(usize, usize)> {
    let mut used = vec![false; locs.len()];
    let mut out = Vec::new();
    let mut unmatched = Vec::new();
    for m in manifest {
        let want = saves::normalize_template(&m.path);
        let found = (0..locs.len()).find(|&p| {
            !used[p] && !want.is_empty() && saves::normalize_template(&locs[p].template) == want
        });
        match found {
            Some(p) => {
                used[p] = true;
                out.push((m.index, p));
            }
            None => unmatched.push(m),
        }
    }
    for m in unmatched {
        match (0..locs.len()).find(|&p| !used[p] && locs[p].index == m.index) {
            Some(p) => {
                log::warn!(
                    "save location {} {:?} in the archive matched {:?} here by position only",
                    m.index,
                    m.path,
                    locs[p].template
                );
                used[p] = true;
                out.push((m.index, p));
            }
            None => log::warn!(
                "save location {} {:?} in the archive has no counterpart here",
                m.index,
                m.path
            ),
        }
    }
    out
}

/// The fingerprint the archive's files would have once restored here.
pub(super) fn archive_fingerprint(archive: &Archive, locs: &[Location]) -> String {
    let mapping = map_locations(&archive.manifest.locations, locs);
    let mut lines = Vec::new();
    for (zi, p) in &mapping {
        let loc = &locs[*p];
        for f in archive.entries.get(zi).into_iter().flatten() {
            if !loc.volatile(&f.rel_str) {
                lines.push((
                    format!("locations/{}/{}", loc.index, f.rel_str),
                    f.data.len() as u64,
                    fsutil::sha256_hex(&f.data),
                    false,
                ));
            }
        }
    }
    // Files with no place here make it differ from anything local.
    for (zi, files) in &archive.entries {
        if !files.is_empty() && !mapping.iter().any(|(z, _)| z == zi) {
            lines.push((format!("unplaced/{zi}"), 0, String::new(), false));
        }
    }
    fingerprint(&mut lines, false)
}
