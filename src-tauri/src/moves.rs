//! Moving an install to another folder or drive: copy, verify, switch, then
//! delete the old copy.
//!
//! The game keeps pointing at the old folder until every file in the new one
//! has been compared byte for byte, so a crash, a full disk or a pulled cable
//! at any point leaves at least one complete copy. Starting the same move
//! again skips the files that already made it across.
//!
//! Events: `moves:progress` ([`Progress`]) while it runs, `moves:finished`
//! ([`Finished`]) when it ends.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::{
    disk,
    error::{Error, Result},
    fsutil, installs,
    state::AppState,
};

/// Games being moved right now. Launching, updating, verifying or removing
/// them waits until the move is over.
#[derive(Default)]
pub struct Moving(Mutex<HashSet<String>>);

impl Moving {
    pub fn is_moving(&self, game_id: &str) -> bool {
        self.0.lock().contains(game_id)
    }

    /// One move at a time: two copies would fight over the same disk.
    fn begin(&self, game_id: &str) -> bool {
        let mut set = self.0.lock();
        if !set.is_empty() {
            return false;
        }
        set.insert(game_id.to_string());
        true
    }

    fn end(&self, game_id: &str) {
        self.0.lock().remove(game_id);
    }
}

/// For commands that must not touch a game while its files are moving.
pub fn ensure_not_moving(state: &AppState, game_id: &str) -> Result<()> {
    if state.moving.is_moving(game_id) {
        return Err(Error::invalid(
            "This game is being moved. Wait for the move to finish.",
        ));
    }
    Ok(())
}

/// Written before the first byte is copied and removed once the old folder
/// is gone: what an interrupted move needs to be finished or resumed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub game_id: String,
    pub from: PathBuf,
    pub to: PathBuf,
}

fn journal_path(state: &AppState, game_id: &str) -> PathBuf {
    let key = &fsutil::sha256_hex(game_id.as_bytes())[..32];
    state.paths.data.join("moves").join(format!("{key}.json"))
}

pub fn read_journal(state: &AppState, game_id: &str) -> Option<Journal> {
    fsutil::read_json_or_default::<Option<Journal>>(&journal_path(state, game_id))
}

fn write_journal(state: &AppState, journal: &Journal) -> Result<()> {
    Ok(fsutil::write_json_atomic(
        &journal_path(state, &journal.game_id),
        journal,
    )?)
}

fn clear_journal(state: &AppState, game_id: &str) {
    if let Err(e) = fsutil::remove_file_if_exists(&journal_path(state, game_id)) {
        log::warn!("could not remove the move journal: {e}");
    }
}

/// Finishes what a crash cut short: when the game already points at the new
/// folder, the old one can go. A move that never got that far is left for the
/// player to resume.
pub fn recover(state: &AppState) {
    let records: Vec<_> = state.installs.lock().all().cloned().collect();
    for r in records {
        let Some(j) = read_journal(state, &r.game.id) else {
            continue;
        };
        if state.moving.is_moving(&r.game.id) || r.install_dir != j.to {
            continue;
        }
        match installs::remove_install_dir(&j.from, &r.game.id) {
            Ok(()) => clear_journal(state, &r.game.id),
            Err(e) => log::warn!("could not remove the old folder after a move: {e}"),
        }
    }
}

// ---- Copying ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
    Link,
}

#[derive(Debug)]
struct Entry {
    rel: PathBuf,
    kind: EntryKind,
    size: u64,
}

/// Everything under `root`, folders before what they hold. Symlinks are
/// listed, never followed; anything else (sockets, pipes) is skipped.
fn list(root: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        for item in fs::read_dir(root.join(&dir))? {
            let item = item?;
            let rel = dir.join(item.file_name());
            let md = item.metadata()?;
            if md.is_symlink() {
                out.push(Entry {
                    rel,
                    kind: EntryKind::Link,
                    size: 0,
                });
            } else if md.is_dir() {
                out.push(Entry {
                    rel: rel.clone(),
                    kind: EntryKind::Dir,
                    size: 0,
                });
                stack.push(rel);
            } else if md.is_file() {
                out.push(Entry {
                    rel,
                    kind: EntryKind::File,
                    size: md.len(),
                });
            }
        }
    }
    Ok(out)
}

fn file_bytes(entries: &[Entry]) -> u64 {
    entries.iter().map(|e| e.size).sum()
}

const BUF: usize = 1 << 20;

/// Copies every entry that isn't already complete in `to`. A file only gets
/// its final name once it is whole, so a file with its name and its size is
/// finished work from an earlier try.
fn copy_tree(
    from: &Path,
    to: &Path,
    entries: &[Entry],
    progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for e in entries {
        let (src, dst) = (from.join(&e.rel), to.join(&e.rel));
        match e.kind {
            EntryKind::Dir => fs::create_dir_all(&dst)?,
            EntryKind::Link => copy_link(&src, &dst)?,
            EntryKind::File => {
                let done =
                    fs::symlink_metadata(&dst).is_ok_and(|m| m.is_file() && m.len() == e.size);
                if done {
                    progress(e.size);
                } else {
                    copy_file(&src, &dst, progress)?;
                }
            }
        }
    }
    Ok(())
}

fn copy_file(src: &Path, dst: &Path, progress: &mut dyn FnMut(u64)) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut part = dst.as_os_str().to_owned();
    part.push(".ferric-part");
    let part = PathBuf::from(part);
    // A leftover from a crash may be read-only (permissions are copied last).
    let _ = fs::remove_file(&part);

    let mut input = File::open(src)?;
    let md = input.metadata()?;
    let mut output = File::create(&part)?;
    let mut buf = vec![0u8; BUF];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n])?;
        progress(n as u64);
    }
    output.set_permissions(md.permissions())?;
    output.set_modified(md.modified()?)?;
    output.sync_all()?;
    drop(output);
    fs::rename(&part, dst)
}

#[cfg(unix)]
fn copy_link(src: &Path, dst: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dst).is_ok() {
        return Ok(());
    }
    std::os::unix::fs::symlink(fs::read_link(src)?, dst)
}

#[cfg(not(unix))]
fn copy_link(_src: &Path, _dst: &Path) -> io::Result<()> {
    Ok(())
}

/// The first entry whose copy differs from the original, if any.
fn verify_tree(
    from: &Path,
    to: &Path,
    entries: &[Entry],
    progress: &mut dyn FnMut(u64),
) -> io::Result<Option<PathBuf>> {
    for e in entries {
        let (src, dst) = (from.join(&e.rel), to.join(&e.rel));
        let same = match e.kind {
            EntryKind::Dir => fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir()),
            EntryKind::Link => {
                cfg!(not(unix)) || fs::read_link(&dst).ok() == fs::read_link(&src).ok()
            }
            EntryKind::File => same_contents(&src, &dst, progress)?,
        };
        if !same {
            return Ok(Some(e.rel.clone()));
        }
    }
    Ok(None)
}

fn same_contents(a: &Path, b: &Path, progress: &mut dyn FnMut(u64)) -> io::Result<bool> {
    let mut fa = File::open(a)?;
    let Ok(mut fb) = File::open(b) else {
        return Ok(false);
    };
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut buf_a, mut buf_b) = (vec![0u8; BUF], vec![0u8; BUF]);
    loop {
        let n = read_full(&mut fa, &mut buf_a)?;
        let m = read_full(&mut fb, &mut buf_b)?;
        if n != m || buf_a[..n] != buf_b[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
        progress(n as u64);
    }
}

fn read_full(r: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = r.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

// ---- Running a move ----

#[derive(Clone, Serialize)]
pub struct Progress {
    game_id: String,
    /// `copying`, `verifying`, `switching` or `cleaning`.
    phase: &'static str,
    done: u64,
    total: u64,
}

#[derive(Clone, Serialize)]
pub struct Finished {
    game_id: String,
    title: String,
    ok: bool,
    error: Option<String>,
    /// Something to tell the player although the move worked.
    note: Option<String>,
}

struct Reporter<'a> {
    app: &'a AppHandle,
    state: Progress,
    last: Instant,
}

impl<'a> Reporter<'a> {
    fn new(app: &'a AppHandle, game_id: &str) -> Self {
        Self {
            app,
            state: Progress {
                game_id: game_id.to_string(),
                phase: "copying",
                done: 0,
                total: 0,
            },
            last: Instant::now(),
        }
    }

    fn phase(&mut self, phase: &'static str, total: u64) {
        self.state.phase = phase;
        self.state.done = 0;
        self.state.total = total;
        self.emit();
    }

    fn add(&mut self, n: u64) {
        self.state.done += n;
        if self.last.elapsed() >= Duration::from_millis(250) {
            self.emit();
        }
    }

    fn emit(&mut self) {
        self.last = Instant::now();
        let _ = self.app.emit("moves:progress", self.state.clone());
    }
}

/// The whole move, on a blocking thread. Returns a note for the player when
/// the game moved but the old folder is still there.
fn run(app: &AppHandle, game_id: &str, from: &Path, to: &Path) -> Result<Option<String>> {
    let state = app.state::<AppState>();
    let entries = list(from)?;
    let total = file_bytes(&entries);
    let mut rep = Reporter::new(app, game_id);

    rep.phase("copying", total);
    installs::write_marker(to, game_id)?;
    copy_tree(from, to, &entries, &mut |n| rep.add(n))?;

    rep.phase("verifying", total);
    if let Some(bad) = verify_tree(from, to, &entries, &mut |n| rep.add(n))? {
        // Drop the bad copy so the next try copies it again.
        let _ = fs::remove_file(to.join(&bad));
        return Err(Error::invalid(format!(
            "{} didn't copy correctly. The game is still in its old folder; try the move again.",
            bad.display()
        )));
    }

    rep.phase("switching", 0);
    let to_owned = to.to_path_buf();
    state
        .installs
        .lock()
        .update(game_id, move |r| r.install_dir = to_owned)?;
    let _ = app.emit("library:changed", ());

    rep.phase("cleaning", 0);
    match installs::remove_install_dir(from, game_id) {
        Ok(()) => {
            clear_journal(&state, game_id);
            Ok(None)
        }
        Err(e) => Ok(Some(format!(
            "The game moved, but the old folder couldn't be removed: {e}"
        ))),
    }
}

/// Moves a game's install folder into `parent` (another drive, say), keeping
/// the folder's name. Returns once the move has started.
#[tauri::command]
pub async fn install_move(
    app: AppHandle,
    state: State<'_, AppState>,
    game_id: String,
    parent: String,
) -> Result<()> {
    let parent = PathBuf::from(parent.trim());
    if !parent.is_absolute() || parent.parent().is_none() {
        return Err(Error::invalid("Choose a full folder path."));
    }
    let record = state
        .installs
        .lock()
        .get(&game_id)
        .cloned()
        .ok_or_else(|| Error::invalid("The game isn't installed."))?;
    if record.version.is_none() || record.pending.is_some() {
        return Err(Error::invalid("Finish installing the game first."));
    }
    if state.running.is_running(&game_id) {
        return Err(Error::invalid("Close the game before moving it."));
    }
    if state.downloads.state_of(&game_id).is_some() {
        return Err(Error::invalid(
            "Cancel the download before moving the game.",
        ));
    }
    let from = record.install_dir.clone();
    let name = from
        .file_name()
        .ok_or_else(|| Error::invalid("This install has no folder name."))?;
    let to = parent.join(name);
    if to == from {
        return Err(Error::invalid("The game is already in that folder."));
    }
    if to.starts_with(&from) || from.starts_with(&to) {
        return Err(Error::invalid(
            "Choose a folder outside the game's own folder.",
        ));
    }
    if to.exists() && !installs::owned_by(&to, &game_id) && !installs::is_empty_dir(&to) {
        return Err(Error::invalid(format!(
            "{} already exists. Choose another folder.",
            to.display()
        )));
    }

    // What still has to be written: all of it, less what an earlier try
    // already copied.
    let need = {
        let (from, to) = (from.clone(), to.clone());
        tokio::task::spawn_blocking(move || -> io::Result<u64> {
            let total = file_bytes(&list(&from)?);
            let have = if to.is_dir() {
                list(&to).map(|e| file_bytes(&e)).unwrap_or(0)
            } else {
                0
            };
            Ok(total.saturating_sub(have))
        })
        .await??
    };
    disk::ensure_room(&parent, need, "move this game")?;

    if !state.moving.begin(&game_id) {
        return Err(Error::invalid(
            "Another game is being moved. Wait for it to finish.",
        ));
    }
    // A download may have been queued while the folder was being measured.
    if state.downloads.state_of(&game_id).is_some() {
        state.moving.end(&game_id);
        return Err(Error::invalid(
            "Cancel the download before moving the game.",
        ));
    }
    let journal = Journal {
        game_id: game_id.clone(),
        from: from.clone(),
        to: to.clone(),
    };
    if let Err(e) = write_journal(&state, &journal) {
        state.moving.end(&game_id);
        return Err(e);
    }

    let title = record.game.display_title().to_string();
    tokio::task::spawn_blocking(move || {
        let outcome = run(&app, &game_id, &from, &to);
        app.state::<AppState>().moving.end(&game_id);
        let (ok, error, note) = match outcome {
            Ok(note) => (true, None, note),
            Err(e) => {
                log::warn!("moving an install failed: {e}");
                (false, Some(e.to_string()), None)
            }
        };
        let _ = app.emit(
            "moves:finished",
            Finished {
                game_id,
                title,
                ok,
                error,
                note,
            },
        );
        let _ = app.emit("library:changed", ());
    });
    Ok(())
}

#[cfg(test)]
mod tests;
