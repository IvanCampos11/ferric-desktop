//! Which version a game may be updated to on its own, as pure functions.

use chrono::DateTime;

use super::store::GameState;
use crate::{
    api::{Game, Version},
    downloads::Kind,
    installs::InstallRecord,
    library,
};

/// Whether `now` (minutes after midnight) is inside `start..end`. A window
/// may cross midnight; equal ends mean the whole day.
pub fn in_window(now: u16, start: u16, end: u16) -> bool {
    match start.cmp(&end) {
        std::cmp::Ordering::Less => (start..end).contains(&now),
        std::cmp::Ordering::Greater => now >= start || now < end,
        std::cmp::Ordering::Equal => true,
    }
}

/// Newer by upload date, else by the server's newest-first order. When
/// neither can tell, it isn't: never downgrade a game unasked.
fn newer(versions: &[Version], installed: &Version, target: &Version) -> bool {
    let date = |v: &Version| {
        let listed = versions.iter().find(|x| x.id == v.id).unwrap_or(v);
        DateTime::parse_from_rfc3339(listed.created_at.as_deref()?).ok()
    };
    if let (Some(t), Some(i)) = (date(target), date(installed)) {
        return t > i;
    }
    let at = |v: &Version| versions.iter().position(|x| x.id == v.id);
    matches!((at(target), at(installed)), (Some(t), Some(i)) if t < i)
}

/// The version to bring this install to on its own, if any. `game` is the
/// server's current record; `default_on` the choice in Settings.
pub fn target(
    record: &InstallRecord,
    game: &Game,
    beta: bool,
    default_on: bool,
    own: &GameState,
) -> Option<Version> {
    if !own.enabled.unwrap_or(default_on) || record.pinned {
        return None;
    }
    let installed = record.version.as_ref()?;
    let target = match &record.pending {
        // Only an automatic update that was cut short, to the version it was
        // bringing the game to: anything else would turn into a repair.
        Some(p) => {
            let ours = own.started.as_deref() == Some(p.target.id.as_str());
            if !ours || p.kind != Kind::Update {
                return None;
            }
            game.versions.iter().find(|v| v.id == p.target.id)?
        }
        None => {
            let t = library::current_version(&game.versions, &installed.platform, beta)?;
            if t.id == installed.id || !newer(&game.versions, installed, t) {
                return None;
            }
            t
        }
    };
    (own.skipped.as_deref() != Some(target.id.as_str())).then(|| target.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installs::Pending;

    fn v(id: &str, platform: &str, current: bool, day: u8) -> Version {
        serde_json::from_value(serde_json::json!({
            "id": id, "platform": platform, "channel": "stable", "is_current": current,
            "created_at": format!("2026-01-{day:02}T00:00:00Z"),
        }))
        .unwrap()
    }

    fn game(versions: Vec<Version>) -> Game {
        let mut g: Game = serde_json::from_value(serde_json::json!({ "id": "g" })).unwrap();
        g.versions = versions;
        g
    }

    fn installed(version: Version) -> InstallRecord {
        InstallRecord {
            game: game(Vec::new()),
            install_dir: "/x".into(),
            version: Some(version),
            pending: None,
            pinned: false,
            needs_setup: false,
            compat_tool: None,
            prefix_dir: None,
        }
    }

    fn pick(record: &InstallRecord, game: &Game, own: &GameState) -> Option<String> {
        target(record, game, false, true, own).map(|v| v.id)
    }

    #[test]
    fn off_unless_turned_on() {
        let (old, new) = (v("1", "linux", false, 1), v("2", "linux", true, 2));
        let g = game(vec![new, old.clone()]);
        let r = installed(old);
        let off = GameState::default();
        assert!(target(&r, &g, false, false, &off).is_none());
        assert_eq!(pick(&r, &g, &off).as_deref(), Some("2"));
        let own = |enabled| GameState {
            enabled: Some(enabled),
            ..Default::default()
        };
        assert!(target(&r, &g, false, false, &own(true)).is_some());
        assert!(target(&r, &g, false, true, &own(false)).is_none());
    }

    #[test]
    fn leaves_pinned_skipped_and_unfinished_installs_alone() {
        let (old, new) = (v("1", "linux", false, 1), v("2", "linux", true, 2));
        let g = game(vec![new.clone(), old.clone()]);
        let own = GameState::default();
        let mut r = installed(old.clone());
        r.pinned = true;
        assert_eq!(pick(&r, &g, &own), None);
        r.pinned = false;
        let skipped = GameState {
            skipped: Some("2".into()),
            ..Default::default()
        };
        assert_eq!(pick(&r, &g, &skipped), None);
        r.pending = Some(Pending {
            target: new,
            kind: Kind::Update,
            from: Some("1".into()),
        });
        assert_eq!(pick(&r, &g, &own), None, "the player's to resume");
        let ours = GameState {
            started: Some("2".into()),
            ..Default::default()
        };
        assert_eq!(pick(&r, &g, &ours).as_deref(), Some("2"));
        r.version = None;
        assert_eq!(pick(&r, &g, &ours), None, "never finishes an install");
    }

    #[test]
    fn never_downgrades_or_switches_platform() {
        let own = GameState::default();
        // The server made an older version current again.
        let (old, new) = (v("1", "linux", true, 1), v("2", "linux", false, 2));
        let g = game(vec![new.clone(), old]);
        assert_eq!(pick(&installed(new), &g, &own), None);
        // Only another platform has a current build.
        let (a, b) = (v("1", "linux", false, 1), v("2", "windows", true, 2));
        assert_eq!(pick(&installed(a.clone()), &game(vec![b, a]), &own), None);
        // Without dates, the server's order decides.
        let mut a = v("1", "linux", false, 1);
        let mut b = v("2", "linux", true, 2);
        a.created_at = None;
        b.created_at = None;
        let g = game(vec![b, a.clone()]);
        assert_eq!(pick(&installed(a), &g, &own).as_deref(), Some("2"));
    }

    #[test]
    fn windows_crossing_midnight() {
        let at = |h: u16, m: u16| h * 60 + m;
        let (start, end) = (at(23, 0), at(7, 0));
        for (now, inside) in [
            (at(22, 59), false),
            (at(23, 0), true),
            (at(23, 59), true),
            (0, true),
            (at(6, 59), true),
            (at(7, 0), false),
            (at(12, 0), false),
        ] {
            assert_eq!(in_window(now, start, end), inside, "{now}");
        }
        assert!(in_window(at(3, 0), at(2, 0), at(4, 0)));
        assert!(!in_window(at(4, 0), at(2, 0), at(4, 0)));
        assert!(!in_window(at(1, 59), at(2, 0), at(4, 0)));
        assert!(in_window(at(15, 0), at(9, 0), at(9, 0)));
    }
}
