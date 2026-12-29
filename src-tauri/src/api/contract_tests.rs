//! The server's published API fixtures (see `fixtures/api/README.md`) must
//! still fit the types the client uses. Most of those types fall back to
//! defaults for missing fields, so each test also checks the fields the
//! client actually reads.

use std::{collections::BTreeSet, path::PathBuf};

use serde::de::DeserializeOwned;

use super::{collections::CollectionList, *};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/api")
}

fn text(name: &str) -> String {
    std::fs::read_to_string(dir().join(format!("{name}.json")))
        .unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

fn load<T: DeserializeOwned>(name: &str) -> T {
    serde_json::from_str(&text(name))
        .unwrap_or_else(|e| panic!("{name}.json no longer fits the client types: {e}"))
}

/// Every fixture the tests below look at.
const COVERED: [&str; 27] = [
    "collection",
    "collections",
    "delta",
    "error_not_found",
    "error_unauthorized",
    "game",
    "library",
    "manifest",
    "me",
    "pair_poll_approved",
    "pair_poll_pending",
    "pair_start",
    "playtime",
    "problem",
    "problems",
    "save_conflict",
    "save_upload",
    "save_upload_progress",
    "save_upload_started",
    "saves",
    "saves_empty",
    "upload_created",
    "upload_finished",
    "upload_status",
    "upload_targets",
    "uploads",
    "README",
];

#[test]
fn every_fixture_is_covered() {
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            found.insert(stem.to_string());
        }
    }
    let covered: BTreeSet<String> = COVERED.iter().map(|s| s.to_string()).collect();
    assert_eq!(found, covered, "add a check for each new fixture");
}

#[test]
fn collections() {
    let list: CollectionList = load("collections");
    assert_eq!(list.collections[0].id, crate::collections::FAVOURITES);
    assert!(list.collections.iter().all(|c| !c.name.is_empty()));
    assert!(!list.collections[0].game_ids.is_empty());
    assert!(list.limits.max_name_length > 0);

    let one: Collection = load("collection");
    assert!(!one.id.is_empty() && !one.name.is_empty());
    assert!(!one.game_ids.is_empty());
}

#[test]
fn me() {
    let me: Me = load("me");
    let server = me.server.expect("server block");
    assert!(server.api_version.is_some());
    let caps = server.capabilities.expect("capabilities");
    assert!(caps.iter().any(|c| c == "library"), "{caps:?}");
    assert!(caps.iter().any(|c| c == cap::COLLECTIONS), "{caps:?}");
    assert!(server.max_save_snapshot_bytes > 0);
    assert!(me.client.expect("client block").id.is_some());
}

#[test]
fn library_and_game() {
    let games: Vec<Game> = load("library");
    assert!(!games.is_empty());
    for g in &games {
        assert!(!g.id.is_empty());
        assert!(g.title.is_some());
    }
    assert!(games[0].playtime.as_ref().unwrap().total_seconds > 0);

    let game = load::<GameResponse>("game").into_game();
    assert!(!game.id.is_empty());
    assert!(!game.versions.is_empty());
    let v = &game.versions[0];
    assert!(!v.id.is_empty() && !v.platform.is_empty() && !v.channel.is_empty());
    assert!(v.total_size > 0);
}

#[test]
fn manifest_and_delta() {
    let m = load::<ManifestResponse>("manifest").manifest;
    assert!(m.chunk_size > 0);
    assert!(!m.files.is_empty());
    let f = &m.files[0];
    assert!(!f.path.is_empty() && f.size > 0);
    assert_eq!(f.chunks.len() as u64, f.size.div_ceil(m.chunk_size));

    let d: Delta = load("delta");
    assert!(d.chunk_size > 0);
    assert!(!d.files.is_empty());
    assert!(!d.files[0].path.is_empty());
    assert!(!d.files[0].chunks.is_empty());
}

#[test]
fn pairing() {
    let start: PairStart = load("pair_start");
    assert!(!start.user_code.is_empty());
    assert!(!start.poll_token.is_empty());
    assert!(!start.verification_url.is_empty());
    assert!(start.poll_interval_seconds.is_some());

    assert!(matches!(
        load::<PairPoll>("pair_poll_pending"),
        PairPoll::Pending
    ));
    match load::<PairPoll>("pair_poll_approved") {
        PairPoll::Approved { token } => assert!(!token.is_empty()),
        PairPoll::Pending => panic!("approved fixture parsed as pending"),
    }
}

#[test]
fn errors() {
    let e: ApiErrorBody = load("error_not_found");
    assert_eq!(e.error, "not_found");
    assert!(e.message.is_some());
    let e: ApiErrorBody = load("error_unauthorized");
    assert_eq!(e.error, "unauthorized");
    let e: ApiErrorBody = load("save_conflict");
    assert_eq!(e.error, "conflict");
}

#[test]
fn cloud_saves() {
    let saves: SavesInfo = load("saves");
    assert!(saves.keep > 0 && saves.max_snapshot_bytes > 0);
    let cloud = saves.cloud.expect("a cloud snapshot");
    assert!(!cloud.id.is_empty() && !cloud.platform.is_empty());
    assert_eq!(cloud.sha256.len(), 64);
    assert!(!saves.snapshots.is_empty());

    let empty: SavesInfo = load("saves_empty");
    assert!(empty.cloud.is_none() && empty.snapshots.is_empty());
    assert!(empty.keep > 0);

    let snap: SaveSnapshot = load("save_upload");
    assert!(!snap.id.is_empty() && snap.size > 0);

    let started: SaveUpload = load("save_upload_started");
    assert!(!started.id.is_empty() && started.chunk_size > 0 && started.size > 0);
    assert_eq!(started.received, 0);
    let progress: SaveUpload = load("save_upload_progress");
    assert!(progress.received > 0 && progress.received <= progress.size);
}

#[test]
fn uploads() {
    let targets: UploadTargets = load("upload_targets");
    assert!(targets.layout.chunk_size > 0);
    assert!(!targets.libraries.is_empty());
    assert!(!targets.libraries[0].id.is_empty());

    for name in ["upload_created", "upload_status"] {
        let u: UploadInfo = load(name);
        assert!(!u.id.is_empty(), "{name}");
        assert!(u.file_count > 0, "{name}");
        assert!(!u.missing.is_empty(), "{name}");
    }
    let all: Vec<UploadInfo> = load("uploads");
    assert!(!all.is_empty());

    let done: UploadFinished = load("upload_finished");
    assert!(!done.game_id.is_empty() && !done.version_id.is_empty());
}

#[test]
fn responses_the_client_does_not_read_are_still_json() {
    let playtime: serde_json::Value = load("playtime");
    assert!(playtime[0]["game_id"].is_string());
    assert!(playtime[0]["total_seconds"].is_u64());
    let problem: serde_json::Value = load("problem");
    assert!(problem["problem"]["id"].is_string());
    let problems: serde_json::Value = load("problems");
    assert!(problems["problems"].is_array());
}
