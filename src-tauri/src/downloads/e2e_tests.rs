//! End-to-end tests of the download engine against a mock Ferric server:
//! fresh install, repair of a corrupted install, and a delta update.

use std::{fs, path::Path, sync::Arc};

use globset::GlobSet;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::{
    matchers::{method, path, query_param},
    Mock, MockServer, ResponseTemplate,
};

use super::{engine, Kind, Progress};
use crate::{api::ApiClient, fsutil};

const CHUNK: usize = 10;

struct FakeFile {
    path: &'static str,
    data: Vec<u8>,
    executable: bool,
}

fn file(path: &'static str, data: &[u8], executable: bool) -> FakeFile {
    FakeFile {
        path,
        data: data.to_vec(),
        executable,
    }
}

/// Serves `/versions/{id}/manifest` and every chunk of `files`.
async fn mount_version(server: &MockServer, id: &str, files: &[FakeFile]) {
    let manifest_files: Vec<_> = files
        .iter()
        .map(|f| {
            json!({
                "path": f.path,
                "size": f.data.len(),
                "executable": f.executable,
                "chunks": f.data.chunks(CHUNK).map(fsutil::sha256_hex).collect::<Vec<_>>(),
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/client/versions/{id}/manifest")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": { "id": id, "platform": "linux", "channel": "stable" },
            "manifest": { "format": 1, "chunk_size": CHUNK, "files": manifest_files },
        })))
        .mount(server)
        .await;
    for (fi, f) in files.iter().enumerate() {
        for (ci, chunk) in f.data.chunks(CHUNK).enumerate() {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/api/v1/client/versions/{id}/files/{fi}/chunks/{ci}"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(chunk.to_vec()))
                .mount(server)
                .await;
        }
    }
}

/// Serves a format 2 version: `chunked` files first, then each group in
/// `packs` as one pack. Returns nothing; files keep that order in `files`.
async fn mount_packed_version(
    server: &MockServer,
    id: &str,
    chunked: &[FakeFile],
    packs: &[&[FakeFile]],
) {
    let mut files: Vec<_> = chunked
        .iter()
        .map(|f| {
            json!({
                "path": f.path, "size": f.data.len(), "executable": f.executable,
                "chunks": f.data.chunks(CHUNK).map(fsutil::sha256_hex).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut pack_list = Vec::new();
    for (pi, group) in packs.iter().enumerate() {
        let mut bytes = Vec::new();
        let mut indexes = Vec::new();
        for f in group.iter() {
            indexes.push(files.len());
            files.push(json!({
                "path": f.path, "size": f.data.len(), "executable": f.executable, "chunks": [],
                "pack": { "index": pi, "offset": bytes.len(), "sha256": fsutil::sha256_hex(&f.data) },
            }));
            bytes.extend_from_slice(&f.data);
        }
        pack_list.push(
            json!({ "size": bytes.len(), "sha256": fsutil::sha256_hex(&bytes), "files": indexes }),
        );
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/client/versions/{id}/packs/{pi}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/client/versions/{id}/manifest")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": { "id": id, "platform": "linux", "channel": "stable" },
            "manifest": { "format": 2, "chunk_size": CHUNK, "files": files, "packs": pack_list },
        })))
        .mount(server)
        .await;
    for (fi, f) in chunked.iter().enumerate() {
        for (ci, chunk) in f.data.chunks(CHUNK).enumerate() {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/api/v1/client/versions/{id}/files/{fi}/chunks/{ci}"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(chunk.to_vec()))
                .mount(server)
                .await;
        }
    }
}

async fn run(server: &MockServer, dir: &Path, version: &str, kind: Kind, from: Option<&str>) {
    let url = url::Url::parse(&format!("{}/", server.uri())).unwrap();
    let api = ApiClient::new(&url, Some("test-token".into())).unwrap();
    let journal = dir.parent().unwrap().join("journal");
    engine::run(engine::Job {
        api: &api,
        version_id: version,
        kind,
        from,
        dir,
        journal: &journal,
        reset_journal: kind == Kind::Verify,
        protected: &GlobSet::empty(),
        max_parallel: 4,
        lan: None,
        cancel: &CancellationToken::new(),
        progress: &Arc::new(Progress::new()),
    })
    .await
    .unwrap();
}

fn assert_matches(dir: &Path, files: &[FakeFile]) {
    for f in files {
        assert_eq!(fs::read(dir.join(f.path)).unwrap(), f.data, "{}", f.path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(f.path)).unwrap().permissions().mode();
            assert_eq!(mode & 0o111 != 0, f.executable, "exec bit of {}", f.path);
        }
    }
}

async fn chunk_requests(server: &MockServer, version: &str) -> usize {
    requests(server, &format!("/api/v1/client/versions/{version}/files/")).await
}

async fn pack_requests(server: &MockServer, version: &str) -> usize {
    requests(server, &format!("/api/v1/client/versions/{version}/packs/")).await
}

async fn requests(server: &MockServer, prefix: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with(prefix))
        .count()
}

#[tokio::test]
async fn install_repair_and_update() {
    let server = MockServer::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");

    let v1 = vec![
        file("bin/game", b"0123456789abcdefghijKLMNO", true),
        file("data/a.pak", b"aaaaaaaaaaaa", false),
        file("empty.cfg", b"", false),
    ];
    mount_version(&server, "ver_1", &v1).await;

    // Fresh install.
    run(&server, &dir, "ver_1", Kind::Install, None).await;
    assert_matches(&dir, &v1);
    assert_eq!(chunk_requests(&server, "ver_1").await, 5);

    // Corrupt one byte, add a stray file, then repair.
    let mut pak = fs::read(dir.join("data/a.pak")).unwrap();
    pak[11] = b'X';
    fs::write(dir.join("data/a.pak"), pak).unwrap();
    fs::write(dir.join("stray.txt"), "remove me").unwrap();
    run(&server, &dir, "ver_1", Kind::Verify, None).await;
    assert_matches(&dir, &v1);
    assert!(!dir.join("stray.txt").exists());
    assert_eq!(
        chunk_requests(&server, "ver_1").await,
        6,
        "only the bad chunk is re-fetched"
    );

    // Update: last chunk of bin/game changes, a.pak goes, b.pak arrives.
    let v2 = vec![
        file("bin/game", b"0123456789abcdefghijZZ", true),
        file("data/b.pak", b"bbbbbbbbbbbbbbb", false),
        file("empty.cfg", b"", false),
    ];
    mount_version(&server, "ver_2", &v2).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/client/versions/ver_2/delta"))
        .and(query_param("from", "ver_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "from": "ver_1", "to": "ver_2", "chunk_size": CHUNK, "download_bytes": 17,
            "files": [
                { "index": 0, "path": "bin/game", "chunks": [2] },
                { "index": 1, "path": "data/b.pak", "chunks": [0, 1] },
            ],
            "removed": ["data/a.pak"],
        })))
        .mount(&server)
        .await;
    run(&server, &dir, "ver_2", Kind::Update, Some("ver_1")).await;
    assert_matches(&dir, &v2);
    assert!(!dir.join("data/a.pak").exists());
    assert_eq!(
        chunk_requests(&server, "ver_2").await,
        3,
        "only delta chunks are fetched"
    );
}

#[tokio::test]
async fn update_without_delta_falls_back_to_verify() {
    let server = MockServer::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");

    let v1 = vec![file("a", b"0123456789abcdefghij", false)];
    mount_version(&server, "ver_1", &v1).await;
    run(&server, &dir, "ver_1", Kind::Install, None).await;

    // No delta mock: the server answers 404, so the engine re-hashes instead.
    let v2 = vec![file("a", b"0123456789ABCDEFGHIJ", false)];
    mount_version(&server, "ver_2", &v2).await;
    run(&server, &dir, "ver_2", Kind::Update, Some("ver_1")).await;
    assert_matches(&dir, &v2);
    assert_eq!(
        chunk_requests(&server, "ver_2").await,
        1,
        "unchanged chunk 0 is reused"
    );
}

/// Throughput benchmark on the real disk (not run by default):
/// `cargo test --release bench_install -- --ignored --nocapture`
/// Env: `BENCH_GB` (default 4), `BENCH_DIR` (default `target/bench`),
/// `BENCH_FILE_KB` (split into many files of this size, e.g. 256),
/// `BENCH_PACKED=1` (deliver those files in 16 MiB packs, format 2).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn bench_install() {
    use wiremock::matchers::path_regex;
    const CHUNK_SIZE: usize = 64 << 20;
    let gb: usize = std::env::var("BENCH_GB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    let file_kb: usize = std::env::var("BENCH_FILE_KB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // Incompressible, like real game data (btrfs/zstd would shrink a pattern).
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let data: Vec<u8> = (0..CHUNK_SIZE / 8)
        .flat_map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()
        })
        .collect();
    // Either one big file of 64 MiB chunks, or many single-chunk small files.
    let (files, file_size) = match file_kb {
        0 => (1, CHUNK_SIZE * gb * 16),
        kb => (gb * 1024 * 1024 / kb, kb * 1024),
    };
    let body = data[..file_size.min(CHUNK_SIZE)].to_vec();
    let hash = fsutil::sha256_hex(&body);
    let per_file = file_size.div_ceil(CHUNK_SIZE);
    let packed = std::env::var("BENCH_PACKED").is_ok() && file_kb > 0;
    let per_pack = (16 << 20) / file_size.max(1);
    let manifest_files: Vec<_> = (0..files)
        .map(|i| match packed {
            false => json!({ "path": format!("d{}/f{i}.bin", i % 64), "size": file_size, "chunks": vec![&hash; per_file] }),
            true => json!({
                "path": format!("d{}/f{i}.bin", i % 64), "size": file_size, "chunks": [],
                "pack": { "index": i / per_pack, "offset": (i % per_pack) * file_size, "sha256": &hash },
            }),
        })
        .collect();
    // Every pack holds the same bytes (identical files), so one body serves all.
    let pack_body: Vec<u8> = body.repeat(per_pack);
    let packs: Vec<_> = if packed {
        (0..files.div_ceil(per_pack))
            .map(|p| {
                let members: Vec<usize> = (p * per_pack..((p + 1) * per_pack).min(files)).collect();
                let bytes = &pack_body[..members.len() * file_size];
                json!({ "size": bytes.len(), "sha256": fsutil::sha256_hex(bytes), "files": members })
            })
            .collect()
    } else {
        vec![]
    };
    let server = MockServer::start().await;
    if packed {
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/v1/client/versions/bench/packs/\d+$"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(pack_body.clone()))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/client/versions/bench/manifest"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": { "id": "bench", "platform": "linux", "channel": "stable" },
            "manifest": { "format": 2, "chunk_size": CHUNK_SIZE, "files": manifest_files, "packs": packs },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(
            r"^/api/v1/client/versions/bench/files/\d+/chunks/\d+$",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .mount(&server)
        .await;

    let base = std::env::var("BENCH_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/bench"));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();
    let dir = base.join("game");

    let progress = Arc::new(Progress::new());
    let sampler = {
        let p = progress.clone();
        tokio::spawn(async move {
            let mut last = 0;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let done = p.done.load(std::sync::atomic::Ordering::Relaxed);
                print!("{:>5} ", (done.saturating_sub(last)) >> 20);
                use std::io::Write;
                let _ = std::io::stdout().flush();
                last = done;
            }
        })
    };
    let url = url::Url::parse(&format!("{}/", server.uri())).unwrap();
    let api = ApiClient::new(&url, Some("t".into())).unwrap();
    let start = std::time::Instant::now();
    engine::run(engine::Job {
        api: &api,
        version_id: "bench",
        kind: Kind::Install,
        from: None,
        dir: &dir,
        journal: &base.join("journal"),
        reset_journal: true,
        protected: &GlobSet::empty(),
        max_parallel: 4,
        lan: None,
        cancel: &CancellationToken::new(),
        progress: &progress,
    })
    .await
    .unwrap();
    sampler.abort();
    let secs = start.elapsed().as_secs_f64();
    println!(
        "\n{gb} GB in {secs:.1}s = {:.0} MB/s",
        (gb * 1024) as f64 / secs
    );
    let _ = fs::remove_dir_all(&base);
}

/// A tiny HTTP/1.1 server for one 1 MiB file. The first chunk request is cut
/// off halfway (connection dropped); later ones honor `Range` if `ranges`.
/// Returns the base URL and a counter of chunk body bytes sent.
async fn flaky_server(
    data: Arc<Vec<u8>>,
    ranges: bool,
) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sent = Arc::new(AtomicUsize::new(0));
    let chunk_requests = Arc::new(AtomicUsize::new(0));
    let manifest = json!({
        "version": { "id": "v", "platform": "linux", "channel": "stable" },
        "manifest": { "format": 1, "chunk_size": data.len(), "files": [
            { "path": "f.bin", "size": data.len(), "chunks": [fsutil::sha256_hex(&data)] }
        ]},
    })
    .to_string();
    let counter = sent.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (data, manifest, sent, chunk_requests) = (
                data.clone(),
                manifest.clone(),
                counter.clone(),
                chunk_requests.clone(),
            );
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = sock.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                let req = String::from_utf8_lossy(&req).to_lowercase();
                if req.starts_with("get /api/v1/client/versions/v/manifest") {
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", manifest.len());
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(manifest.as_bytes()).await;
                    return;
                }
                let from = req
                    .lines()
                    .find_map(|l| l.strip_prefix("range: bytes="))
                    .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
                    .filter(|_| ranges);
                let first = chunk_requests.fetch_add(1, Ordering::SeqCst) == 0;
                let body = &data[from.unwrap_or(0)..];
                let head = match from {
                    Some(f) => format!(
                        "HTTP/1.1 206 Partial Content\r\ncontent-length: {}\r\ncontent-range: bytes {f}-{}/{}\r\nconnection: close\r\n\r\n",
                        body.len(), data.len() - 1, data.len()
                    ),
                    None => format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()),
                };
                let _ = sock.write_all(head.as_bytes()).await;
                // First attempt: send half the body, then drop the connection.
                let body = if first { &body[..body.len() / 2] } else { body };
                let _ = sock.write_all(body).await;
                sent.fetch_add(body.len(), Ordering::SeqCst);
            });
        }
    });
    (format!("http://{addr}/"), sent)
}

async fn install_from(url: &str, dir: &Path) {
    let api = ApiClient::new(&url::Url::parse(url).unwrap(), Some("t".into())).unwrap();
    engine::run(engine::Job {
        api: &api,
        version_id: "v",
        kind: Kind::Install,
        from: None,
        dir,
        journal: &dir.parent().unwrap().join("journal"),
        reset_journal: true,
        protected: &GlobSet::empty(),
        max_parallel: 4,
        lan: None,
        cancel: &CancellationToken::new(),
        progress: &Arc::new(Progress::new()),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resumes_dropped_connection_with_range() {
    let data = Arc::new((0..1u32 << 20).map(|i| (i % 251) as u8).collect::<Vec<_>>());
    let (url, sent) = flaky_server(data.clone(), true).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");
    install_from(&url, &dir).await;
    assert_eq!(fs::read(dir.join("f.bin")).unwrap(), *data);
    assert_eq!(
        sent.load(std::sync::atomic::Ordering::SeqCst),
        data.len(),
        "only the missing half is downloaded again"
    );
}

#[tokio::test]
async fn restarts_chunk_when_server_ignores_range() {
    let data = Arc::new((0..1u32 << 20).map(|i| (i % 241) as u8).collect::<Vec<_>>());
    let (url, sent) = flaky_server(data.clone(), false).await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");
    install_from(&url, &dir).await;
    assert_eq!(fs::read(dir.join("f.bin")).unwrap(), *data);
    assert_eq!(
        sent.load(std::sync::atomic::Ordering::SeqCst),
        data.len() * 3 / 2
    );
}

#[tokio::test]
async fn packs_install_repair_and_update() {
    let server = MockServer::start().await;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("game");

    let big = [file("bin/game", b"0123456789abcdefghijKLMNO", true)];
    let pack_a = [
        file("ui/a.png", b"AAAA", false),
        file("ui/b.png", b"BBBBBB", false),
    ];
    let pack_b = [file("cfg/x.ini", b"x=1", false)];
    mount_packed_version(&server, "p1", &big, &[&pack_a, &pack_b]).await;

    run(&server, &dir, "p1", Kind::Install, None).await;
    let all: Vec<&FakeFile> = big.iter().chain(&pack_a).chain(&pack_b).collect();
    for f in &all {
        assert_eq!(fs::read(dir.join(f.path)).unwrap(), f.data, "{}", f.path);
    }
    assert_eq!(
        (
            chunk_requests(&server, "p1").await,
            pack_requests(&server, "p1").await
        ),
        (3, 2)
    );

    // Corrupt a packed file: repair fetches only its pack.
    fs::write(dir.join("ui/b.png"), b"BROKEN").unwrap();
    run(&server, &dir, "p1", Kind::Verify, None).await;
    assert_eq!(fs::read(dir.join("ui/b.png")).unwrap(), b"BBBBBB");
    assert_eq!(
        (
            chunk_requests(&server, "p1").await,
            pack_requests(&server, "p1").await
        ),
        (3, 3)
    );

    // Update: only pack 1 changed (x.ini grew), via the delta's `packs`.
    let pack_b2 = [file("cfg/x.ini", b"x=2\ny=3", false)];
    mount_packed_version(&server, "p2", &big, &[&pack_a, &pack_b2]).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/client/versions/p2/delta"))
        .and(query_param("from", "p1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "from": "p1", "to": "p2", "chunk_size": CHUNK, "download_bytes": 7,
            "files": [], "packs": [1], "removed": [],
        })))
        .mount(&server)
        .await;
    run(&server, &dir, "p2", Kind::Update, Some("p1")).await;
    assert_eq!(fs::read(dir.join("cfg/x.ini")).unwrap(), b"x=2\ny=3");
    assert_eq!(fs::read(dir.join("ui/a.png")).unwrap(), b"AAAA");
    assert_eq!(
        (
            chunk_requests(&server, "p2").await,
            pack_requests(&server, "p2").await
        ),
        (0, 1)
    );
}

#[tokio::test]
async fn refuses_unknown_manifest_format() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/client/versions/v9/manifest"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "manifest": { "format": 9, "chunk_size": CHUNK, "files": [] },
        })))
        .mount(&server)
        .await;
    let tmp = tempfile::tempdir().unwrap();
    let api = ApiClient::new(
        &url::Url::parse(&format!("{}/", server.uri())).unwrap(),
        Some("t".into()),
    )
    .unwrap();
    let dir = tmp.path().join("game");
    let err = engine::run(engine::Job {
        api: &api,
        version_id: "v9",
        kind: Kind::Install,
        from: None,
        dir: &dir,
        journal: &tmp.path().join("journal"),
        reset_journal: true,
        protected: &GlobSet::empty(),
        max_parallel: 4,
        lan: None,
        cancel: &CancellationToken::new(),
        progress: &Arc::new(Progress::new()),
    })
    .await
    .unwrap_err();
    assert!(err.to_string().contains("newer download format"), "{err}");
    assert!(!dir.exists(), "nothing written for an unknown format");
}
