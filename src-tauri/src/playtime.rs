//! Keeps the playtime shown in the library current right after a session.
//!
//! The server is the source of truth (`playtime` on every game), but a fresh
//! session only shows up there after the report is sent and the library is
//! fetched again, and not at all while offline. So when a session ends, the
//! cached copies of the game (library cache and install record) get the
//! session added locally. The next library refresh replaces them with the
//! server's numbers.

use chrono::{DateTime, SecondsFormat, Utc};

use crate::{api::Playtime, state::AppState};

/// Adds one finished session to a game's playtime.
pub fn add_session(playtime: &mut Option<Playtime>, secs: u64, ended: DateTime<Utc>) {
    let p = playtime.get_or_insert_with(Playtime::default);
    p.total_seconds = p.total_seconds.saturating_add(secs);
    p.sessions = p.sessions.saturating_add(1);
    let newer = p
        .last_played_at
        .as_deref()
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        .is_none_or(|last| ended > last);
    if newer {
        p.last_played_at = Some(ended.to_rfc3339_opts(SecondsFormat::Secs, true));
    }
}

/// Records a finished session in the cached library and install record.
pub fn record_local(state: &AppState, game_id: &str, secs: u64, ended: DateTime<Utc>) {
    let in_library = {
        let mut lib = state.library.lock();
        match lib.games.iter_mut().find(|g| g.id == game_id) {
            Some(g) => {
                add_session(&mut g.playtime, secs, ended);
                true
            }
            None => false,
        }
    };
    if in_library {
        if let Err(e) = state.save_library() {
            log::warn!("couldn't save the library cache: {e}");
        }
    }
    if let Err(e) = state
        .installs
        .lock()
        .update(game_id, |r| add_session(&mut r.game.playtime, secs, ended))
    {
        log::warn!("couldn't save playtime for {game_id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn first_session_creates_playtime() {
        let mut p = None;
        add_session(&mut p, 90, at("2026-12-01T20:00:00Z"));
        let p = p.unwrap();
        assert_eq!(p.total_seconds, 90);
        assert_eq!(p.sessions, 1);
        assert_eq!(p.last_played_at.as_deref(), Some("2026-12-01T20:00:00Z"));
    }

    #[test]
    fn later_sessions_add_up() {
        let mut p = Some(Playtime {
            total_seconds: 3600,
            sessions: 4,
            last_played_at: Some("2026-11-30T18:00:00Z".into()),
        });
        add_session(&mut p, 600, at("2026-12-01T20:00:00Z"));
        let p = p.unwrap();
        assert_eq!(p.total_seconds, 4200);
        assert_eq!(p.sessions, 5);
        assert_eq!(p.last_played_at.as_deref(), Some("2026-12-01T20:00:00Z"));
    }

    #[test]
    fn keeps_a_newer_last_played() {
        // Played on another device after this session ended.
        let mut p = Some(Playtime {
            total_seconds: 10,
            sessions: 1,
            last_played_at: Some("2026-12-02T09:00:00+01:00".into()),
        });
        add_session(&mut p, 5, at("2026-12-01T20:00:00Z"));
        let p = p.unwrap();
        assert_eq!(p.total_seconds, 15);
        assert_eq!(
            p.last_played_at.as_deref(),
            Some("2026-12-02T09:00:00+01:00")
        );
    }

    #[test]
    fn replaces_an_unreadable_last_played() {
        let mut p = Some(Playtime {
            last_played_at: Some("yesterday".into()),
            ..Default::default()
        });
        add_session(&mut p, 5, at("2026-12-01T20:00:00Z"));
        assert_eq!(
            p.unwrap().last_played_at.as_deref(),
            Some("2026-12-01T20:00:00Z")
        );
    }
}
