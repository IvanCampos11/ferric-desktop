//! What to do with a game's saves, as pure functions of what is known: the
//! sync record this device keeps, the save files on disk and the cloud
//! version. `cloudsaves` gathers the facts, asks here, then acts and logs
//! the decision with its reason.
//!
//! The rules, beyond the table in the client API docs:
//!
//! * A device that never synced a game, or whose save folders moved since it
//!   last did (another prefix, user folder or install folder), doesn't know
//!   how its files relate to the cloud. With no local files it restores the
//!   cloud version; with local files it asks, and never uploads over an
//!   existing cloud version on its own.
//! * Every local save file gone is never synced without asking.
//! * A restore that was interrupted is finished before anything else, so a
//!   half-restored folder is never uploaded.

use serde::{Deserialize, Serialize};

/// Fingerprint scheme of the current client: volatile files (logs, crash
/// dumps, analytics) are left out. Version 0 hashed every file.
pub const FINGERPRINT_VERSION: u32 = 2;

/// Per game sync record, in `<data>/cloud_saves.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSync {
    /// The snapshot this device last uploaded or restored.
    pub synced_id: Option<String>,
    /// Fingerprint of the local save files at that moment.
    pub synced_fingerprint: Option<String>,
    pub synced_at: Option<String>,
    /// Another device uploaded since `synced_id` and this one has changes too.
    pub conflict: bool,
    /// Scheme of `synced_fingerprint` (see `FINGERPRINT_VERSION`).
    pub fingerprint_version: u32,
    /// The resolved save locations (`<index>=<path>`) at the last sync.
    /// `None` for records from before this was kept.
    pub synced_bases: Option<Vec<String>>,
    /// The snapshot being restored while files are replaced: still set after
    /// a crash midway.
    pub restoring: Option<String>,
    /// Local changes still have to be uploaded (the last try failed).
    pub pending_upload: bool,
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
    /// Uploads that failed in a row.
    pub failed_uploads: u32,
    /// Seconds played since the save files last changed.
    pub played_unchanged_secs: u64,
    /// No save files existed after the last play session.
    pub missing_after_play: bool,
    /// An upload in pieces that isn't finished yet, to resume.
    pub pieces: Option<super::chunked::PendingPieces>,
}

/// The local save files, as far as decisions go.
#[derive(Debug, Clone, Copy)]
pub struct Local<'a> {
    pub files: usize,
    pub fingerprint: &'a str,
    /// Over every file, volatile ones included (scheme 0).
    pub legacy_fingerprint: &'a str,
    /// Resolved save locations now, like `GameSync::synced_bases`.
    pub bases: &'a [String],
}

/// The cloud version.
#[derive(Debug, Clone, Copy)]
pub struct Cloud<'a> {
    pub id: &'a str,
    /// Made by the same platform's build, so it can be restored here.
    pub same_platform: bool,
}

/// How the sync record relates to the files on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Baseline {
    /// This device never synced the game.
    Never,
    /// It did, but the save folders resolve somewhere else now.
    Moved,
    Known,
}

pub fn baseline(sync: &GameSync, bases: &[String]) -> Baseline {
    if sync.synced_id.is_none() {
        return Baseline::Never;
    }
    match &sync.synced_bases {
        Some(old) if !same_bases(old, bases) => Baseline::Moved,
        _ => Baseline::Known,
    }
}

/// Paths compare without case: a folder the game created in another case
/// than the template is the same place (Wine looks names up without case).
pub fn same_bases(a: &[String], b: &[String]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.to_lowercase() == y.to_lowercase())
}

/// The local files differ from the last synced ones (`Known` baseline).
pub fn local_changed(sync: &GameSync, local: &Local) -> bool {
    let now = if sync.fingerprint_version >= FINGERPRINT_VERSION {
        local.fingerprint
    } else {
        local.legacy_fingerprint
    };
    sync.synced_fingerprint.as_deref() != Some(now)
}

/// Why the player is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// Local saves this device never synced (or found in a new place), and
    /// a cloud version too.
    FirstSync,
    /// Both changed since the last sync.
    BothChanged,
    /// Every local save file is gone.
    LocalMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    /// Launch; nothing to sync.
    Nothing(&'static str),
    /// Upload the local saves, then launch.
    Upload {
        parent: Option<String>,
        why: &'static str,
    },
    /// Restore the cloud version, then launch.
    Restore(&'static str),
    /// The cloud version is from another platform's build: leave both alone.
    OtherPlatform,
    Ask(Ask),
}

/// Before a launch.
pub fn before_launch(sync: &GameSync, local: &Local, cloud: Option<Cloud>) -> Before {
    if sync.restoring.is_some() {
        return match cloud {
            Some(c) if c.same_platform => Before::Restore("finishing an interrupted restore"),
            _ => Before::Nothing("an interrupted restore can't be finished: no cloud version"),
        };
    }
    match baseline(sync, local.bases) {
        b @ (Baseline::Never | Baseline::Moved) => {
            let moved = b == Baseline::Moved;
            match (local.files, cloud) {
                (0, Some(c)) if c.same_platform => Before::Restore(if moved {
                    "the save folders moved and are empty"
                } else {
                    "first sync on this device and no local saves"
                }),
                (0, Some(_)) => Before::OtherPlatform,
                (0, None) => Before::Nothing("no saves here or in the cloud"),
                (_, None) => Before::Upload {
                    parent: None,
                    why: "local saves and nothing in the cloud",
                },
                (_, Some(_)) => Before::Ask(Ask::FirstSync),
            }
        }
        Baseline::Known => {
            let changed = local_changed(sync, local);
            let synced = sync.synced_id.as_deref();
            if changed && local.files == 0 {
                return match cloud {
                    Some(_) => Before::Ask(Ask::LocalMissing),
                    None => Before::Nothing("the saves were deleted here and the cloud is empty"),
                };
            }
            match (changed, cloud) {
                (false, None) => Before::Nothing("unchanged, no cloud version"),
                (false, Some(c)) if Some(c.id) == synced => Before::Nothing("in sync"),
                (false, Some(c)) if c.same_platform => {
                    Before::Restore("the cloud version is newer")
                }
                (false, Some(_)) => Before::OtherPlatform,
                (true, None) => Before::Upload {
                    parent: None,
                    why: "local changes, no cloud version",
                },
                (true, Some(c)) if Some(c.id) == synced => Before::Upload {
                    parent: sync.synced_id.clone(),
                    why: "local changes",
                },
                (true, Some(_)) => Before::Ask(Ask::BothChanged),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    Nothing(&'static str),
    /// Upload; the server refuses it (conflict) if the cloud moved on from
    /// `parent`.
    Upload {
        parent: Option<String>,
        why: &'static str,
    },
    /// Every save file is gone: don't sync, ask next time.
    SavesGone,
    /// Don't touch anything (half-restored files).
    Blocked(&'static str),
}

/// After a play session.
pub fn after_exit(sync: &GameSync, local: &Local) -> After {
    if sync.restoring.is_some() {
        return After::Blocked("an earlier restore was interrupted");
    }
    match baseline(sync, local.bases) {
        Baseline::Never if local.files == 0 => After::Nothing("no save files"),
        // `parent` stays out: if the cloud has anything, the server refuses
        // and the player chooses.
        Baseline::Never => After::Upload {
            parent: None,
            why: "first upload from this device",
        },
        Baseline::Moved if local.files == 0 => After::Nothing("no save files in the new place"),
        Baseline::Moved => After::Upload {
            parent: None,
            why: "the save folders moved",
        },
        Baseline::Known if !local_changed(sync, local) => After::Nothing("unchanged"),
        Baseline::Known if local.files == 0 => After::SavesGone,
        Baseline::Known => After::Upload {
            parent: sync.synced_id.clone(),
            why: "the saves changed",
        },
    }
}

/// Which side the conflict dialog suggests (and focuses on a gamepad).
pub fn suggestion(ask: Ask, cloud_empty: bool, same_platform: bool) -> Option<Keep> {
    if !same_platform {
        return None;
    }
    match ask {
        _ if cloud_empty => Some(Keep::Local),
        // The local files are backed up before the cloud version replaces
        // them, so this keeps both.
        Ask::FirstSync | Ask::LocalMissing => Some(Keep::Cloud),
        Ask::BothChanged => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Keep {
    Cloud,
    Local,
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &str = "empty";

    fn bases(p: &str) -> Vec<String> {
        vec![format!("0={p}")]
    }

    /// A device that synced snapshot `s1` with fingerprint `f1` in `/pfx/a`.
    fn synced() -> GameSync {
        GameSync {
            synced_id: Some("s1".into()),
            synced_fingerprint: Some("f1".into()),
            fingerprint_version: FINGERPRINT_VERSION,
            synced_bases: Some(bases("/pfx/a")),
            ..Default::default()
        }
    }

    #[derive(Clone, Copy)]
    enum Rec {
        Never,
        Synced,
        /// Synced before the folders were recorded and with the old scheme.
        Legacy,
        Restoring,
    }

    #[derive(Clone, Copy)]
    enum Files {
        None,
        /// Same as at the last sync.
        Same,
        Changed,
        /// Only a log changed: same fingerprint, other legacy one.
        LogOnly,
    }

    fn record(r: Rec) -> GameSync {
        match r {
            Rec::Never => GameSync::default(),
            Rec::Synced => synced(),
            Rec::Legacy => GameSync {
                synced_fingerprint: Some("legacy1".into()),
                fingerprint_version: 0,
                synced_bases: None,
                ..synced()
            },
            Rec::Restoring => GameSync {
                restoring: Some("s2".into()),
                ..synced()
            },
        }
    }

    fn local(f: Files, b: &[String]) -> Local<'_> {
        let (files, fp, legacy) = match f {
            Files::None => (0, EMPTY, EMPTY),
            Files::Same => (3, "f1", "legacy1"),
            Files::Changed => (3, "f2", "legacy2"),
            Files::LogOnly => (3, "f1", "legacy2"),
        };
        Local {
            files,
            fingerprint: fp,
            legacy_fingerprint: legacy,
            bases: b,
        }
    }

    /// Name, record, local files, folders now, cloud version, expected.
    type BeforeRow<'a> = (&'a str, Rec, Files, &'a [String], Option<Cloud<'a>>, Before);
    /// Name, record, local files, folders now, expected.
    type AfterRow<'a> = (&'a str, Rec, Files, &'a [String], After);

    fn cloud(id: &str) -> Option<Cloud<'_>> {
        Some(Cloud {
            id,
            same_platform: true,
        })
    }

    fn other_platform(id: &str) -> Option<Cloud<'_>> {
        Some(Cloud {
            id,
            same_platform: false,
        })
    }

    fn up(parent: Option<&str>) -> Before {
        Before::Upload {
            parent: parent.map(Into::into),
            why: "",
        }
    }

    /// Compares ignoring the free-text reasons.
    fn kind(b: &Before) -> Before {
        match b {
            Before::Nothing(_) => Before::Nothing(""),
            Before::Restore(_) => Before::Restore(""),
            Before::Upload { parent, .. } => Before::Upload {
                parent: parent.clone(),
                why: "",
            },
            other => other.clone(),
        }
    }

    #[test]
    fn before_launch_table() {
        let here = bases("/pfx/a");
        let moved = bases("/pfx/b");
        let nothing = Before::Nothing("");
        let restore = Before::Restore("");
        use Files as F;
        use Rec as R;
        #[rustfmt::skip]
        let table: Vec<BeforeRow> = vec![
            // New device.
            ("new device, nothing anywhere", R::Never, F::None, &here[..], None, nothing.clone()),
            ("new device, cloud has saves: restore before playing", R::Never, F::None, &here[..], cloud("s1"), restore.clone()),
            ("new device, cloud from another platform", R::Never, F::None, &here[..], other_platform("s1"), Before::OtherPlatform),
            ("new device with local saves, empty cloud: upload", R::Never, F::Changed, &here[..], None, up(None)),
            ("new device with local saves and a cloud version: ask", R::Never, F::Changed, &here[..], cloud("s1"), Before::Ask(Ask::FirstSync)),
            ("new device with local saves, other platform cloud: ask", R::Never, F::Changed, &here[..], other_platform("s1"), Before::Ask(Ask::FirstSync)),
            // The docs' table.
            ("in sync", R::Synced, F::Same, &here[..], cloud("s1"), nothing.clone()),
            ("local changed", R::Synced, F::Changed, &here[..], cloud("s1"), up(Some("s1"))),
            ("cloud changed", R::Synced, F::Same, &here[..], cloud("s2"), restore.clone()),
            ("both changed", R::Synced, F::Changed, &here[..], cloud("s2"), Before::Ask(Ask::BothChanged)),
            ("cloud changed on another platform", R::Synced, F::Same, &here[..], other_platform("s2"), Before::OtherPlatform),
            ("both changed, other platform", R::Synced, F::Changed, &here[..], other_platform("s2"), Before::Ask(Ask::BothChanged)),
            // Cloud deleted on the web.
            ("cloud deleted, unchanged", R::Synced, F::Same, &here[..], None, nothing.clone()),
            ("cloud deleted, local changed", R::Synced, F::Changed, &here[..], None, up(None)),
            // Local files gone.
            ("saves deleted here", R::Synced, F::None, &here[..], cloud("s1"), Before::Ask(Ask::LocalMissing)),
            ("saves deleted here, cloud newer", R::Synced, F::None, &here[..], cloud("s2"), Before::Ask(Ask::LocalMissing)),
            ("saves deleted here and in the cloud", R::Synced, F::None, &here[..], None, nothing.clone()),
            // Folders moved (other prefix, user, install folder).
            ("moved and empty: restore", R::Synced, F::None, &moved[..], cloud("s1"), restore.clone()),
            ("moved with files: ask, never upload over the cloud", R::Synced, F::Changed, &moved[..], cloud("s1"), Before::Ask(Ask::FirstSync)),
            ("moved with the same files: still ask (content check settles it)", R::Synced, F::Same, &moved[..], cloud("s1"), Before::Ask(Ask::FirstSync)),
            // Records from older clients.
            ("legacy record, only a log changed: unchanged", R::Legacy, F::Same, &here[..], cloud("s1"), nothing.clone()),
            ("legacy record compares the old fingerprint", R::Legacy, F::LogOnly, &here[..], cloud("s1"), up(Some("s1"))),
            ("legacy record, cloud newer", R::Legacy, F::Same, &here[..], cloud("s2"), restore.clone()),
            // Interrupted restore.
            ("interrupted restore is finished first", R::Restoring, F::Changed, &here[..], cloud("s2"), restore.clone()),
            ("interrupted restore, cloud gone", R::Restoring, F::Changed, &here[..], None, nothing.clone()),
        ];
        for (name, rec, files, b, c, want) in table {
            let got = before_launch(&record(rec), &local(files, b), c);
            assert_eq!(kind(&got), want, "{name}");
        }
    }

    #[test]
    fn after_exit_table() {
        let here = bases("/pfx/a");
        let moved = bases("/pfx/b");
        use Files as F;
        use Rec as R;
        let upload = |p: Option<&str>| After::Upload {
            parent: p.map(Into::into),
            why: "",
        };
        let norm = |a: After| match a {
            After::Nothing(_) => After::Nothing(""),
            After::Blocked(_) => After::Blocked(""),
            After::Upload { parent, .. } => After::Upload { parent, why: "" },
            other => other,
        };
        #[rustfmt::skip]
        let table: Vec<AfterRow> = vec![
            ("never synced, no files", R::Never, F::None, &here[..], After::Nothing("")),
            ("never synced: upload without parent so the server refuses over a cloud version", R::Never, F::Changed, &here[..], upload(None)),
            ("unchanged", R::Synced, F::Same, &here[..], After::Nothing("")),
            ("changed", R::Synced, F::Changed, &here[..], upload(Some("s1"))),
            ("all gone", R::Synced, F::None, &here[..], After::SavesGone),
            ("moved: upload without parent", R::Synced, F::Changed, &moved[..], upload(None)),
            ("moved and empty", R::Synced, F::None, &moved[..], After::Nothing("")),
            ("legacy, log only", R::Legacy, F::LogOnly, &here[..], upload(Some("s1"))),
            ("legacy, same", R::Legacy, F::Same, &here[..], After::Nothing("")),
            ("half-restored files are never uploaded", R::Restoring, F::Changed, &here[..], After::Blocked("")),
        ];
        for (name, rec, files, b, want) in table {
            let got = norm(after_exit(&record(rec), &local(files, b)));
            assert_eq!(got, want, "{name}");
        }
    }

    #[test]
    fn folder_case_doesnt_count_as_moved() {
        let s = synced();
        assert_eq!(baseline(&s, &bases("/PFX/A")), Baseline::Known);
        assert_eq!(baseline(&s, &bases("/pfx/a2")), Baseline::Moved);
        assert_eq!(
            baseline(&s, &[]),
            Baseline::Moved,
            "a location that stopped resolving counts as moved"
        );
        assert_eq!(baseline(&GameSync::default(), &[]), Baseline::Never);
    }

    #[test]
    fn suggests_keeping_both_on_a_new_device() {
        assert_eq!(
            suggestion(Ask::FirstSync, false, true),
            Some(Keep::Cloud),
            "the cloud version, with this device's files backed up"
        );
        assert_eq!(
            suggestion(Ask::LocalMissing, false, true),
            Some(Keep::Cloud)
        );
        assert_eq!(suggestion(Ask::BothChanged, false, true), None);
        assert_eq!(suggestion(Ask::BothChanged, true, true), Some(Keep::Local));
        assert_eq!(suggestion(Ask::FirstSync, false, false), None);
    }
}
