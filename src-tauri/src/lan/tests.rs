//! Sharing and fetching between two "PCs" on loopback: discovery, proofs,
//! verification of peer data, and falling back to the server.

use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, UdpSocket as StdUdp},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use globset::GlobSet;
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
};
use tokio_util::sync::CancellationToken;
use wiremock::{
    matchers::{method, path_regex},
    Mock, MockServer, ResponseTemplate,
};

use super::{
    proto::{self, Key, Message},
    server::{self, Catalog, Offer},
    share::BlobIndex,
    Finder, Miss, Peers,
};
use crate::{
    api::{ApiClient, Manifest},
    downloads::{engine, Kind, Progress},
    fsutil::sha256_hex,
};

const SERVER: &str = "https://games.example/";
const VERSION: &str = "v1";
/// `big` (8 bytes, 2 chunks of 4) and `s/a`, `s/b` in one pack.
const BIG: &[u8] = b"01234567";

fn manifest() -> Manifest {
    serde_json::from_value(json!({
        "format": 2, "chunk_size": 4,
        "files": [
            { "path": "big", "size": 8, "chunks": BIG.chunks(4).map(sha256_hex).collect::<Vec<_>>() },
            { "path": "s/a", "size": 3, "pack": { "index": 0, "offset": 0, "sha256": sha256_hex(b"aaa") } },
            { "path": "s/b", "size": 2, "pack": { "index": 0, "offset": 3, "sha256": sha256_hex(b"bb") } },
        ],
        "packs": [{ "size": 5, "sha256": sha256_hex(b"aaabb"), "files": [1, 2] }],
    }))
    .unwrap()
}

fn key() -> Key {
    Key::derive(SERVER, VERSION, &manifest())
}

fn write_install(dir: &Path) {
    fs::create_dir_all(dir.join("s")).unwrap();
    fs::write(dir.join("big"), BIG).unwrap();
    fs::write(dir.join("s/a"), b"aaa").unwrap();
    fs::write(dir.join("s/b"), b"bb").unwrap();
}

struct TestCatalog {
    dir: PathBuf,
    manifest: Manifest,
}

impl Catalog for TestCatalog {
    fn group(&self) -> Option<String> {
        Some(proto::group(SERVER))
    }
    fn offer(&self, version_id: &str) -> Option<Offer> {
        (version_id == VERSION).then(|| Offer {
            key: Key::derive(SERVER, VERSION, &self.manifest),
            dir: self.dir.clone(),
            index: Arc::new(BlobIndex::new(&self.manifest)),
        })
    }
    fn upload_limit(&self) -> u64 {
        0
    }
    fn instance(&self) -> &str {
        "00000000000000000000000000000000"
    }
}

fn free_udp_port() -> u16 {
    StdUdp::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn finder(udp_port: u16) -> Finder {
    Finder {
        server_url: SERVER.into(),
        instance: proto::random_hex16(),
        targets: vec![SocketAddr::from((Ipv4Addr::LOCALHOST, udp_port))],
        wait: Duration::from_millis(400),
    }
}

/// A sharing PC with the whole version installed.
async fn sharing_pc(dir: &Path, m: Manifest) -> (server::Sharing, u16) {
    write_install(dir);
    let udp = free_udp_port();
    let catalog = Arc::new(TestCatalog {
        dir: dir.to_path_buf(),
        manifest: m,
    });
    (server::start(catalog, 0, Some(udp)).await.unwrap(), udp)
}

#[tokio::test]
async fn finds_a_peer_and_fetches_verified_blobs() {
    let tmp = tempfile::tempdir().unwrap();
    let (sharing, udp) = sharing_pc(tmp.path(), manifest()).await;

    let peers = finder(udp)
        .find(VERSION, &manifest())
        .await
        .expect("peer found");
    let progress = Progress::new();
    let cancel = CancellationToken::new();
    let chunk = sha256_hex(b"4567");
    assert_eq!(
        peers.fetch(&chunk, 4, &progress, &cancel).await.unwrap(),
        b"4567"
    );
    let pack = sha256_hex(b"aaabb");
    assert_eq!(
        peers.fetch(&pack, 5, &progress, &cancel).await.unwrap(),
        b"aaabb",
        "packs are rebuilt from the installed files"
    );
    // Not part of this version: refused, and the peer stays usable.
    let other = sha256_hex(b"nope");
    assert_eq!(
        peers.fetch(&other, 4, &progress, &cancel).await,
        Err(Miss::Unavailable)
    );
    assert!(peers.fetch(&chunk, 4, &progress, &cancel).await.is_ok());
    drop(sharing);
}

#[tokio::test]
async fn peers_without_the_exact_version_stay_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let (_sharing, udp) = sharing_pc(tmp.path(), manifest()).await;

    // Same version id, different manifest: different key, no answer.
    let mut other = manifest();
    other.files[0].executable = true;
    assert!(finder(udp).find(VERSION, &other).await.is_none());
    // Other server.
    let mut f = finder(udp);
    f.server_url = "https://elsewhere.example/".into();
    assert!(f.find(VERSION, &manifest()).await.is_none());
    // Its own query (same instance id) is ignored.
    let catalog = TestCatalog {
        dir: tmp.path().into(),
        manifest: manifest(),
    };
    let own = Message::query(
        &proto::group(SERVER),
        VERSION,
        &proto::random_hex16(),
        catalog.instance(),
        &key(),
    );
    assert!(server::respond(&catalog, &own, 1).is_none());
}

#[tokio::test]
async fn refuses_requests_without_a_valid_proof() {
    let tmp = tempfile::tempdir().unwrap();
    let (sharing, _) = sharing_pc(tmp.path(), manifest()).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let chunk = sha256_hex(b"0123");
    let url = format!(
        "http://127.0.0.1:{}/ferric-lan/v1/{VERSION}/{chunk}",
        sharing.port
    );

    let status = |r: reqwest::Response| r.status().as_u16();
    assert_eq!(
        status(http.get(&url).send().await.unwrap()),
        403,
        "no proof"
    );

    let (time, nonce) = (proto::unix_now(), proto::random_hex16());
    let wrong = Key::derive(SERVER, "v2", &manifest());
    let send = |k: &Key, t: u64| {
        http.get(&url)
            .header("X-Ferric-Time", t.to_string())
            .header("X-Ferric-Nonce", &nonce)
            .header(
                "X-Ferric-Proof",
                proto::blob_proof(k, VERSION, &chunk, t, &nonce),
            )
            .send()
    };
    assert_eq!(status(send(&wrong, time).await.unwrap()), 403, "wrong key");
    assert_eq!(
        status(send(&key(), time - 3600).await.unwrap()),
        403,
        "stale"
    );
    let ok = send(&key(), time).await.unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(ok.bytes().await.unwrap().as_ref(), b"0123");
}

/// A peer that answers discovery correctly but serves `body` for every blob.
async fn lying_peer(body: &'static [u8]) -> u16 {
    let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let http_port = http.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = http.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body).await;
            });
        }
    });
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = udp.recv_from(&mut buf).await {
            if let Some(q) = Message::parse(&buf[..n]) {
                let a = Message::answer(&q, http_port, &key());
                let _ = udp.send_to(&a.encode(), from).await;
            }
        }
    });
    udp_port
}

#[tokio::test]
async fn tampered_data_is_rejected_and_the_peer_dropped() {
    let udp = lying_peer(b"evil").await;
    let peers = finder(udp)
        .find(VERSION, &manifest())
        .await
        .expect("peer found");
    let progress = Arc::new(Progress::new());
    let cancel = CancellationToken::new();
    let chunk = sha256_hex(b"0123");
    assert_eq!(
        peers.fetch(&chunk, 4, &progress, &cancel).await,
        Err(Miss::Banned)
    );
    assert_eq!(
        peers.fetch(&chunk, 4, &progress, &cancel).await,
        Err(Miss::Unavailable),
        "not asked again"
    );
    assert_eq!(
        progress.view_done(),
        0,
        "rejected bytes don't count as progress"
    );
}

#[tokio::test]
async fn wrong_length_and_dead_peers_are_dropped() {
    let udp = lying_peer(b"too long!").await;
    let peers = finder(udp).find(VERSION, &manifest()).await.unwrap();
    let p = Progress::new();
    let c = CancellationToken::new();
    assert_eq!(
        peers.fetch(&sha256_hex(b"0123"), 4, &p, &c).await,
        Err(Miss::Banned)
    );

    // Nobody listening on that port.
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let peers = Peers::new(VERSION, key(), vec![addr]).unwrap();
    assert_eq!(
        peers.fetch(&sha256_hex(b"0123"), 4, &p, &c).await,
        Err(Miss::Banned)
    );
}

/// Mock Ferric server for `manifest()`.
async fn mock_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex("/versions/v1/manifest$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": { "id": VERSION, "platform": "linux", "channel": "stable" },
            "manifest": manifest(),
        })))
        .mount(&server)
        .await;
    for (i, c) in BIG.chunks(4).enumerate() {
        Mock::given(method("GET"))
            .and(path_regex(format!("/versions/v1/files/0/chunks/{i}$")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(c.to_vec()))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex("/versions/v1/packs/0$"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"aaabb".to_vec()))
        .mount(&server)
        .await;
    server
}

async fn install_with(server: &MockServer, finder: &Finder, dir: &Path) -> Arc<Progress> {
    let url = url::Url::parse(&format!("{}/", server.uri())).unwrap();
    let api = ApiClient::new(&url, Some("t".into())).unwrap();
    let progress = Arc::new(Progress::new());
    engine::run(engine::Job {
        api: &api,
        version_id: VERSION,
        kind: Kind::Install,
        from: None,
        dir,
        journal: &dir.parent().unwrap().join("journal"),
        reset_journal: false,
        protected: &GlobSet::empty(),
        max_parallel: 4,
        lan: Some(finder),
        cancel: &CancellationToken::new(),
        progress: &progress,
    })
    .await
    .unwrap();
    progress
}

fn assert_installed(dir: &Path) {
    assert_eq!(fs::read(dir.join("big")).unwrap(), BIG);
    assert_eq!(fs::read(dir.join("s/a")).unwrap(), b"aaa");
    assert_eq!(fs::read(dir.join("s/b")).unwrap(), b"bb");
}

async fn blob_requests(server: &MockServer) -> usize {
    let reqs = server.received_requests().await.unwrap_or_default();
    reqs.iter()
        .filter(|r| !r.url.path().ends_with("/manifest"))
        .count()
}

#[tokio::test]
async fn installs_from_a_peer() {
    let server = mock_server().await;
    let shared = tempfile::tempdir().unwrap();
    let (_sharing, udp) = sharing_pc(shared.path(), manifest()).await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");
    let p = install_with(&server, &finder(udp), &dir).await;
    assert_installed(&dir);
    assert_eq!(p.view_sources(), (13, 0), "everything from the network");
    assert_eq!(blob_requests(&server).await, 0);
}

#[tokio::test]
async fn falls_back_to_the_server_when_a_peer_lies() {
    let server = mock_server().await;
    let udp = lying_peer(b"evil").await;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");
    let p = install_with(&server, &finder(udp), &dir).await;
    assert_installed(&dir);
    assert_eq!(p.view_sources(), (0, 13), "everything from the server");
    assert_eq!(blob_requests(&server).await, 3);
}

#[tokio::test]
async fn falls_back_for_blobs_a_peer_no_longer_has() {
    let server = mock_server().await;
    let shared = tempfile::tempdir().unwrap();
    let (_sharing, udp) = sharing_pc(shared.path(), manifest()).await;
    // Changed since install: the peer won't share it.
    fs::write(shared.path().join("s/b"), b"BB").unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");
    let p = install_with(&server, &finder(udp), &dir).await;
    assert_installed(&dir);
    assert_eq!(
        p.view_sources(),
        (8, 5),
        "chunks from the peer, the pack from the server"
    );
}
