//! Staged restores: files are written next to their targets first and
//! moved in only when all of them are written.

use super::*;

/// Files written next to their targets, ready to be moved in. Dropping it
/// without committing removes them.
pub(super) struct Staged {
    /// (temp file, target)
    pub(super) moves: Vec<(PathBuf, PathBuf)>,
    /// Per restored location (position in `locs`): the files it will hold.
    pub(super) keep: Vec<(usize, HashSet<PathBuf>)>,
    pub(super) bytes: u64,
}

impl Drop for Staged {
    fn drop(&mut self) {
        for (tmp, _) in &self.moves {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Writes the archive's files next to where they go. Nothing the game uses
/// changes yet, so any failure (bad archive, disk full) leaves the saves as
/// they were.
pub(super) fn prepare_restore(
    archive: &Archive,
    platform: &str,
    locs: &[Location],
) -> Result<Staged> {
    let manifest = &archive.manifest;
    if manifest.format != 1 {
        return Err(Error::invalid(
            "The cloud save was made by a newer client. Update Ferric to restore it.",
        ));
    }
    if manifest.platform != platform {
        return Err(Error::invalid(format!(
            "The cloud save is from the {} version of the game, so it can't be restored here.",
            manifest.platform
        )));
    }
    let mapping = map_locations(&manifest.locations, locs);
    for (zi, files) in &archive.entries {
        if !files.is_empty() && !mapping.iter().any(|(z, _)| z == zi) {
            return Err(Error::invalid(format!(
                "The saves hold files for a save location that doesn't exist here ({}), so they weren't restored.",
                manifest
                    .locations
                    .iter()
                    .find(|l| l.index == *zi)
                    .map_or("unknown", |l| l.path.as_str())
            )));
        }
    }
    let mut staged = Staged {
        moves: Vec::new(),
        keep: Vec::new(),
        bytes: 0,
    };
    // Only locations the other device could resolve are in the snapshot;
    // the rest are left alone rather than emptied.
    for (zi, p) in &mapping {
        let loc = &locs[*p];
        let files: &[ArchiveFile] = archive
            .entries
            .get(zi)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for stray in walk(std::slice::from_ref(loc))?.stray {
            log::info!(
                "removing {} left by an interrupted restore",
                stray.display()
            );
            let _ = fs::remove_file(stray);
        }
        // A plain path that doesn't exist here may be a single file, which
        // the snapshot shows by holding just that name.
        let base = match &loc.rule {
            Rule::All { name }
                if !loc.base.is_dir() && files.len() == 1 && files[0].rel == Path::new(name) =>
            {
                loc.base.parent().map(Path::to_path_buf).unwrap_or_default()
            }
            _ => loc.base.clone(),
        };
        let mut keep = HashSet::new();
        for f in files {
            if loc.volatile(&f.rel_str) {
                continue;
            }
            let target = base.join(&f.rel);
            let tmp = tmp_path(&target);
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            let mut out = File::create(&tmp)?;
            staged.moves.push((tmp, target.clone()));
            out.write_all(&f.data)?;
            out.sync_all()?;
            staged.bytes += f.data.len() as u64;
            keep.insert(target);
        }
        staged.keep.push((*p, keep));
    }
    Ok(staged)
}

/// Moves the staged files in and removes the ones the snapshot doesn't have.
pub(super) fn commit_restore(mut staged: Staged, locs: &[Location]) -> Result<usize> {
    let moves = std::mem::take(&mut staged.moves);
    for (i, (tmp, target)) in moves.iter().enumerate() {
        if let Err(e) = fs::rename(tmp, target) {
            for (t, _) in &moves[i..] {
                let _ = fs::remove_file(t);
            }
            return Err(e.into());
        }
    }
    for (p, keep) in &staged.keep {
        for old in walk(std::slice::from_ref(&locs[*p]))?.files {
            if !keep.contains(&old.path) {
                log::info!(
                    "removing {} (not in the restored saves)",
                    old.path.display()
                );
                fsutil::remove_file_if_exists(&old.path)?;
            }
        }
    }
    Ok(moves.len())
}

/// Restores an archive in one go (tests and simple callers).
#[cfg(test)]
pub(super) fn restore(zip_bytes: &[u8], platform: &str, locs: &[Location]) -> Result<usize> {
    let archive = read_archive(zip_bytes)?;
    commit_restore(prepare_restore(&archive, platform, locs)?, locs)
}
