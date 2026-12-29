use serde_json::json;
use wiremock::{
    matchers::{body_json, header, method, path},
    Mock, MockServer, ResponseTemplate,
};

use super::*;
use crate::api::normalize_server_url;

const BASE: &str = "/api/v1/client";

fn client(server: &MockServer) -> ApiClient {
    let url = normalize_server_url(&server.uri()).unwrap();
    ApiClient::new(&url, Some("token".into())).unwrap()
}

async fn answer(server: &MockServer, verb: &str, at: &str, reply: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(format!("{BASE}{at}")))
        .respond_with(reply)
        .mount(server)
        .await;
}

async fn me(server: &MockServer, user: &str, capabilities: &[&str]) {
    let body = json!({
        "user": { "id": user },
        "server": { "api_version": 1, "capabilities": capabilities },
    });
    answer(
        server,
        "GET",
        "/me",
        ResponseTemplate::new(200).set_body_json(body),
    )
    .await;
}

async fn lists(server: &MockServer, collections: serde_json::Value) {
    let body = json!({ "collections": collections });
    answer(
        server,
        "GET",
        "/collections",
        ResponseTemplate::new(200).set_body_json(body),
    )
    .await;
}

fn favourites(games: &[&str]) -> serde_json::Value {
    json!({ "id": "favourites", "name": "Favourites", "game_ids": games })
}

/// A store that has synced once with `server`.
async fn synced(server: &MockServer, dir: &tempfile::TempDir) -> Collections {
    me(server, "usr_1", &["collections"]).await;
    lists(server, json!([favourites(&["game_gone"])])).await;
    let store = Collections::load(dir.path().join("collections.json"));
    store.sync(&client(server), &mut Vec::new()).await.unwrap();
    store
}

fn view(store: &Collections, server: &MockServer) -> CollectionsView {
    store.view(Some(client(server).server().as_str()))
}

fn put(id: &str, name: &str) -> Change {
    Change::Put {
        id: id.into(),
        name: name.into(),
    }
}

fn add(id: &str, game_id: &str) -> Change {
    Change::Add {
        id: id.into(),
        game_id: game_id.into(),
    }
}

/// The write requests the server saw, in order.
async fn writes(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() != "GET")
        .map(|r| format!("{} {}", r.method, r.url.path().trim_start_matches(BASE)))
        .collect()
}

#[tokio::test]
async fn hidden_without_the_capability() {
    let server = MockServer::start().await;
    me(&server, "usr_1", &["library"]).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Collections::load(dir.path().join("collections.json"));
    store.sync(&client(&server), &mut Vec::new()).await.unwrap();
    assert!(!view(&store, &server).supported);
    assert!(store.change(add(FAVOURITES, "game_1")).is_err());
}

#[tokio::test]
async fn offline_changes_show_at_once_and_replay_in_order() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = synced(&server, &dir).await;

    store.change(put("c1", "  Couch co-op ")).unwrap();
    store.change(add("c1", "game_1")).unwrap();
    store.change(add(FAVOURITES, "game_1")).unwrap();
    let seen = view(&store, &server);
    assert_eq!(seen.pending, 3);
    assert_eq!(seen.collections[0].id, FAVOURITES);
    assert_eq!(seen.collections[0].game_ids, ["game_gone", "game_1"]);
    assert_eq!(seen.collections[1].name, "Couch co-op");

    // The queue survives a restart.
    let store = Collections::load(dir.path().join("collections.json"));
    assert_eq!(view(&store, &server).pending, 3);

    server.reset().await;
    me(&server, "usr_1", &["collections"]).await;
    Mock::given(method("PUT"))
        .and(path(format!("{BASE}/collections/c1")))
        .and(header("content-type", "application/json"))
        .and(body_json(json!({ "name": "Couch co-op" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    for at in [
        "/collections/c1/games/game_1",
        "/collections/favourites/games/game_1",
    ] {
        answer(&server, "PUT", at, ResponseTemplate::new(204)).await;
    }
    lists(&server, json!([favourites(&["game_1"])])).await;

    store.sync(&client(&server), &mut Vec::new()).await.unwrap();
    assert_eq!(
        writes(&server).await,
        [
            "PUT /collections/c1",
            "PUT /collections/c1/games/game_1",
            "PUT /collections/favourites/games/game_1",
        ]
    );
    // The answer to the re-read wins.
    let seen = view(&store, &server);
    assert_eq!(seen.pending, 0);
    assert_eq!(seen.collections.len(), 1);
    assert_eq!(seen.collections[0].game_ids, ["game_1"]);
}

#[tokio::test]
async fn refused_changes_are_dropped_and_limits_reported() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = synced(&server, &dir).await;
    for id in ["bad", "gone", "full"] {
        store.change(put(id, id)).unwrap();
    }

    for (id, status) in [("bad", 400u16), ("gone", 404), ("full", 409)] {
        let body = json!({ "error": "x", "message": format!("about {id}") });
        let reply = ResponseTemplate::new(status).set_body_json(body);
        answer(&server, "PUT", &format!("/collections/{id}"), reply).await;
    }
    let mut problems = Vec::new();
    store.sync(&client(&server), &mut problems).await.unwrap();
    assert_eq!(problems, ["about full"]);
    let seen = view(&store, &server);
    assert_eq!(seen.pending, 0);
    assert_eq!(seen.collections.len(), 1);
}

#[tokio::test]
async fn changes_are_kept_while_the_server_cannot_take_them() {
    for status in [401u16, 500, 503] {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let store = synced(&server, &dir).await;
        store.change(add(FAVOURITES, "game_1")).unwrap();
        store.change(add(FAVOURITES, "game_2")).unwrap();

        let reply = ResponseTemplate::new(status);
        answer(
            &server,
            "PUT",
            "/collections/favourites/games/game_1",
            reply,
        )
        .await;
        assert!(store.sync(&client(&server), &mut Vec::new()).await.is_err());
        assert_eq!(view(&store, &server).pending, 2, "{status}");
        // Nothing overtakes the change that's stuck.
        assert_eq!(writes(&server).await.len(), 1, "{status}");

        // No answer at all.
        let unreachable = normalize_server_url("http://127.0.0.1:1").unwrap();
        let api = ApiClient::new(&unreachable, Some("token".into())).unwrap();
        assert!(store.sync(&api, &mut Vec::new()).await.is_err());
        assert_eq!(view(&store, &server).pending, 2, "{status}");
    }
}

#[tokio::test]
async fn another_account_never_gets_the_queue() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = synced(&server, &dir).await;
    store.change(add(FAVOURITES, "game_1")).unwrap();

    server.reset().await;
    me(&server, "usr_2", &["collections"]).await;
    lists(&server, json!([favourites(&[])])).await;
    store.sync(&client(&server), &mut Vec::new()).await.unwrap();
    assert!(writes(&server).await.is_empty());
    let seen = view(&store, &server);
    assert_eq!(seen.pending, 0);
    assert!(seen.collections[0].game_ids.is_empty());
    assert!(!store.view(Some("https://other.example/")).supported);
}

#[test]
fn the_server_rules_are_checked_up_front() {
    let limits = CollectionLimits {
        max_collections: 1,
        max_games_per_collection: 1,
        max_name_length: 4,
    };
    let lists = [
        Collection {
            id: FAVOURITES.into(),
            name: "Favourites".into(),
            game_ids: vec!["game_1".into()],
        },
        Collection {
            id: "c1".into(),
            name: "one".into(),
            game_ids: Vec::new(),
        },
    ];
    let ok = |c: Change| check(c, &lists, &limits).is_ok();
    assert!(!ok(put(FAVOURITES, "new")));
    assert!(!ok(Change::Delete {
        id: FAVOURITES.into()
    }));
    assert!(!ok(put("c1", "  ")));
    assert!(!ok(put("c1", "abcde")));
    assert!(!ok(put("c1", "a\nb")));
    assert!(ok(put("c1", " ünïq ")));
    assert!(!ok(put("c2", "two")));
    assert!(ok(add(FAVOURITES, "game_1")));
    assert!(!ok(add(FAVOURITES, "game_2")));
    assert!(!ok(add("missing", "game_1")));
}
