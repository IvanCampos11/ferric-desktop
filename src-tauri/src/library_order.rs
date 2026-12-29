//! The orders the library can be shown in. Every entry gets its place in each
//! one, so the UI only has to pick which to follow.

use std::cmp::Reverse;

use chrono::DateTime;
use serde::Serialize;

use crate::{api::Game, library::GameEntry};

/// An entry's position (from 0) in each order.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct SortRanks {
    /// By title.
    pub name: u32,
    /// Last played first.
    pub recent: u32,
    /// Newest in the library first.
    pub added: u32,
    /// Largest first.
    pub size: u32,
    /// Most played first.
    pub playtime: u32,
}

/// Title order that ignores case and the common accents.
fn name_key(game: &Game) -> (String, &str) {
    let title = game.display_title().to_lowercase();
    let folded = title
        .chars()
        .map(|c| match c {
            'à'..='å' => 'a',
            'ç' => 'c',
            'è'..='ë' => 'e',
            'ì'..='ï' => 'i',
            'ñ' => 'n',
            'ò'..='ö' | 'ø' => 'o',
            'ù'..='ü' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        })
        .collect();
    (folded, &game.id)
}

fn time(iso: Option<&str>) -> Option<i64> {
    DateTime::parse_from_rfc3339(iso?)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// Leaves `entries` in name order and fills in every rank.
pub fn rank(entries: &mut [GameEntry]) {
    entries.sort_by_cached_key(|e| {
        let (name, id) = name_key(&e.game);
        (name, id.to_string())
    });
    for (i, e) in entries.iter_mut().enumerate() {
        e.ranks = SortRanks {
            name: i as u32,
            ..Default::default()
        };
    }
    place(
        entries,
        |e| {
            let played = e.game.playtime.as_ref();
            time(played.and_then(|p| p.last_played_at.as_deref()))
        },
        |r, n| r.recent = n,
    );
    place(entries, |e| time(e.added_at.as_deref()), |r, n| r.added = n);
    place(entries, |e| Some(clamp(e.size)), |r, n| r.size = n);
    place(
        entries,
        |e| {
            let secs = e.game.playtime.as_ref().map(|p| clamp(p.total_seconds));
            secs.filter(|&s| s > 0)
        },
        |r, n| r.playtime = n,
    );
}

fn clamp(n: u64) -> i64 {
    n.min(i64::MAX as u64) as i64
}

/// Ranks name-ordered `entries` by `key`, largest first. Ties, and games
/// without a value, stay in name order.
fn place(
    entries: &mut [GameEntry],
    key: impl Fn(&GameEntry) -> Option<i64>,
    set: impl Fn(&mut SortRanks, u32),
) {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    // A stable sort, and `None` is the smallest value.
    order.sort_by_key(|&i| Reverse(key(&entries[i])));
    for (at, i) in order.into_iter().enumerate() {
        set(&mut entries[i].ranks, at as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::build_entry;

    fn entry(id: &str, title: &str, played: Option<(&str, u64)>, size: u64) -> GameEntry {
        let playtime = played
            .map(|(at, secs)| serde_json::json!({ "last_played_at": at, "total_seconds": secs }));
        let game: Game = serde_json::from_value(
            serde_json::json!({ "id": id, "title": title, "playtime": playtime }),
        )
        .unwrap();
        let mut e = build_entry(game, None, false, None, false);
        e.size = size;
        e
    }

    fn order(entries: &[GameEntry], key: fn(&SortRanks) -> u32) -> Vec<&str> {
        let mut all: Vec<&GameEntry> = entries.iter().collect();
        all.sort_by_key(|e| key(&e.ranks));
        all.iter().map(|e| e.game.id.as_str()).collect()
    }

    #[test]
    fn ranks_every_order_with_ties_by_name() {
        let mut entries = vec![
            entry("z", "zulu", Some(("2026-02-01T00:00:00Z", 50)), 10),
            entry("e", "Écho", None, 30),
            entry("b", "bravo", Some(("2026-01-01T00:00:00Z", 900)), 10),
            entry("f", "Foxtrot", None, 20),
        ];
        rank(&mut entries);
        assert_eq!(order(&entries, |r| r.name), ["b", "e", "f", "z"]);
        assert_eq!(order(&entries, |r| r.recent), ["z", "b", "e", "f"]);
        assert_eq!(order(&entries, |r| r.playtime), ["b", "z", "e", "f"]);
        assert_eq!(order(&entries, |r| r.size), ["e", "f", "b", "z"]);
        assert_eq!(order(&entries, |r| r.added), ["b", "e", "f", "z"]);
    }
}
