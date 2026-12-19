use super::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::api::{ApiClient, Manifest, MissingBlob, UploadLayout};

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn layout(chunk_size: u64, pack_threshold: u64, pack_size: u64) -> UploadLayout {
    UploadLayout {
        chunk_size,
        pack_threshold,
        pack_size,
    }
}

fn build(dir: &Path, l: UploadLayout) -> Manifest {
    let files = scan(dir).unwrap();
    generate(
        dir,
        &files,
        l,
        &AtomicU64::new(0),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn f(path: &str, size: u64) -> LocalFile {
    LocalFile {
        path: path.into(),
        size,
        executable: false,
        mtime: 0,
    }
}

#[test]
fn picks_a_game_file_and_its_companions() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    fs::write(
        d.join("Game (Disc 1).cue"),
        "FILE \"Game (Disc 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n",
    )
    .unwrap();
    fs::write(d.join("Game (Disc 1).bin"), b"disc1").unwrap();
    fs::write(
        d.join("Game (Disc 2).cue"),
        "FILE \"Game (Disc 2).bin\" BINARY\n",
    )
    .unwrap();
    fs::write(d.join("Game (Disc 2).bin"), b"disc2").unwrap();
    fs::write(
        d.join("Game.m3u"),
        "# discs\nGame (Disc 1).cue\nGame (Disc 2).cue\n",
    )
    .unwrap();
    fs::write(d.join("Other.iso"), b"other").unwrap();
    assert_eq!(game_files(d, "Other.iso"), vec!["Other.iso"]);
    let m3u = game_files(d, "Game.m3u");
    assert_eq!(m3u.len(), 5);
    assert!(!m3u.contains(&"Other.iso".to_string()));
    // Listed in the same order a folder walk would give.
    let only = scan_only(d, &m3u).unwrap();
    let walked: Vec<String> = scan(d)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .filter(|p| m3u.contains(p))
        .collect();
    assert_eq!(
        only.iter().map(|f| f.path.clone()).collect::<Vec<_>>(),
        walked
    );
    let s = summarize_file(&d.join("Game (Disc 1).cue")).unwrap();
    assert_eq!(s.only.len(), 2);
    assert_eq!(s.title.as_deref(), Some("Game"));
    // .cue could be several systems: the user picks.
    assert_eq!(s.platform_guess, "");
}

#[test]
fn titles_from_file_names() {
    assert_eq!(title_from_file("Some Game (USA) [!].iso"), "Some Game");
    assert_eq!(title_from_file("my_game_v1.nsp"), "my game v1");
    assert_eq!(folder_from_title("A: B?"), "A B");
}

#[test]
fn walks_in_the_servers_order() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    for p in ["a.txt", "a/b/x", "a/z", "B", "sub/ferric.version.toml"] {
        fs::write(dir.path().join(p), p).unwrap();
    }
    fs::write(dir.path().join(VERSION_FILE), b"skip me").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", dir.path().join("link")).unwrap();

    let names: Vec<String> = scan(dir.path())
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    // Depth first with each folder's entries in byte order: "B" < "a" <
    // "a.txt", and folder "a" is walked before the file "a.txt" (a plain
    // sort of full paths would put "a.txt" before "a/b/x").
    assert_eq!(
        names,
        ["B", "a/b/x", "a/z", "a.txt", "sub/ferric.version.toml"],
        "symlinks and the top-level version file are skipped"
    );
}

/// Rebuild every packed file from its pack bytes, checking all hashes
/// (the server's own test).
fn check_packs(dir: &Path, m: &Manifest) {
    for (index, pack) in m.packs.iter().enumerate() {
        let mut bytes = Vec::new();
        for &member in &pack.files {
            let file = &m.files[member];
            let packed = file.pack.as_ref().unwrap();
            assert_eq!(packed.index, index);
            assert_eq!(packed.offset, bytes.len() as u64);
            let content = fs::read(dir.join(&file.path)).unwrap();
            assert_eq!(packed.sha256, sha(&content));
            bytes.extend(content);
        }
        assert_eq!(pack.size, bytes.len() as u64);
        assert_eq!(pack.sha256, sha(&bytes));
    }
}

#[test]
fn builds_manifests_like_the_server() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("data")).unwrap();
    fs::write(dir.path().join("big.bin"), b"0123456789").unwrap();
    fs::write(dir.path().join("data/a.txt"), b"aa").unwrap();
    fs::write(dir.path().join("data/b.txt"), b"bbb").unwrap();
    fs::write(dir.path().join("data/c.txt"), b"cccc").unwrap();
    fs::write(dir.path().join("empty"), b"").unwrap();

    let m = build(dir.path(), layout(4, 5, 5));
    assert_eq!(m.format, 2);
    assert_eq!(m.total_size, 19);
    check_packs(dir.path(), &m);
    let by_path = |p: &str| m.files.iter().find(|f| f.path == p).unwrap();
    assert_eq!(
        by_path("big.bin").chunks,
        [sha(b"0123"), sha(b"4567"), sha(b"89")]
    );
    assert!(by_path("empty").pack.is_none() && by_path("empty").chunks.is_empty());
    for p in ["data/a.txt", "data/b.txt", "data/c.txt"] {
        assert!(
            by_path(p).chunks.is_empty() && by_path(p).pack.is_some(),
            "{p}"
        );
    }
    assert!(m.packs.len() >= 2 && m.packs.iter().all(|p| p.size <= 5));

    // Without packing everything is chunked, like a format 1 manifest.
    let chunked = build(dir.path(), layout(4, 0, 0));
    assert!(chunked.packs.is_empty() && chunked.files.iter().all(|f| f.pack.is_none()));
}

#[test]
fn pack_boundaries_depend_on_paths() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..2000 {
        fs::write(dir.path().join(format!("f{i:04}")), format!("file {i}")).unwrap();
    }
    let m = build(dir.path(), layout(4, 1024, 1 << 20));
    check_packs(dir.path(), &m);
    assert!(m.packs.len() > 2, "boundaries should split 2000 files");
    for pack in &m.packs[..m.packs.len() - 1] {
        let last = &m.files[*pack.files.last().unwrap()].path;
        assert_eq!(Sha256::digest(last.as_bytes())[0], PACK_BOUNDARY_BYTE);
    }
}

#[test]
fn reads_every_blob_back() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("big"), b"abcdefghij").unwrap();
    fs::write(dir.path().join("s1"), b"xy").unwrap();
    fs::write(dir.path().join("s2"), b"z").unwrap();
    let m = build(dir.path(), layout(4, 3, 16));
    let blobs = blob_index(&m);
    assert_eq!(blobs.len(), 3 + m.packs.len());
    for (hash, &blob) in &blobs {
        assert_eq!(
            &sha(&read_blob(dir.path(), &m, blob).unwrap()),
            hash,
            "{blob:?}"
        );
    }
    // Identical chunks are one blob.
    fs::write(dir.path().join("big"), b"abcdabcd").unwrap();
    let m = build(dir.path(), layout(4, 3, 16));
    assert_eq!(blob_index(&m).len(), 1 + m.packs.len());
}

#[test]
fn detects_changed_files() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a"), b"one").unwrap();
    let files = scan(dir.path()).unwrap();
    let sidecar = Sidecar {
        manifest: build(dir.path(), layout(4, 0, 0)),
        mtimes: files.iter().map(|f| f.mtime).collect(),
    };
    assert!(check_unchanged(dir.path(), &sidecar).is_ok());
    fs::write(dir.path().join("a"), b"three").unwrap();
    assert!(check_unchanged(dir.path(), &sidecar).is_err());
}

#[test]
fn validates_names_and_commands() {
    assert!(check_folder_name("x", "1.4.0.0-linux").is_ok());
    for bad in ["", ".hidden", "a/b", "a\\b", " pad"] {
        assert!(check_folder_name("x", bad).is_err(), "{bad:?}");
    }
    let files: HashSet<&str> = ["bin/Game.exe"].into_iter().collect();
    assert!(check_command("launch", "bin\\Game.exe -windowed", &files).is_ok());
    assert!(check_command("launch", "Game.exe", &files).is_err());
    let files: HashSet<&str> = ["My Game/My Game.exe"].into_iter().collect();
    assert!(check_command("launch", "My Game\\My Game.exe -w", &files).is_ok());
    assert!(check_command("launch", "\"My Game/My Game.exe\"", &files).is_ok());
    assert!(check_command("launch", "\"My Game.exe", &files).is_err());
}

#[test]
fn suggests_launch_programs() {
    let files = vec![
        f("Launcher.exe", 50),
        f("bin/Game.exe", 100),
        f("redist/vcredist_x64.exe", 9),
    ];
    let s = summarize(Path::new("/x/Celeste"), &files);
    assert_eq!(s.platform_guess, "windows");
    assert_eq!(s.folder_name, "Celeste");
    assert_eq!(s.launch_candidates, ["Launcher.exe", "bin/Game.exe"]);
}

/// Compares our manifest with the server's for a folder, value for value:
/// `FERRIC_BIN=/path/to/ferric [FERRIC_DIR=folder] cargo test
/// matches_server_manifest -- --ignored --nocapture`. Without
/// `FERRIC_DIR` it builds a tricky folder of its own.
#[test]
#[ignore]
fn matches_server_manifest() {
    let bin = std::env::var("FERRIC_BIN").expect("set FERRIC_BIN to the server binary");
    let tmp = tempfile::tempdir().unwrap();
    let dir = match std::env::var("FERRIC_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => {
            let d = tmp.path();
            for sub in ["a/b", "a b", "A", "z/deep/er", "Ünïcode"] {
                fs::create_dir_all(d.join(sub)).unwrap();
            }
            let mut n = 0u64;
            let mut put = |p: &str, size: usize| {
                n += 1;
                let data: Vec<u8> = (0..size).map(|i| (i as u64 * 31 + n) as u8).collect();
                fs::write(d.join(p), data).unwrap();
            };
            put("a.txt", 10);
            put("a/b/x", 5000);
            put("a b/space.dat", 3);
            put("A/upper", 1);
            put("Ünïcode/ok", 77);
            put("empty", 0);
            put("big.bin", (1 << 20) + 5); // just over the pack threshold
            put("huge.bin", (70 << 20) + 3); // two chunks
            for i in 0..3000 {
                put(&format!("z/deep/er/f{i:05}.json"), 100 + i % 900);
            }
            fs::write(d.join(VERSION_FILE), b"name = 'x'").unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink("a.txt", d.join("link")).unwrap();
            d.to_path_buf()
        }
    };
    let out = std::process::Command::new(&bin)
        .arg("manifest")
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The server may log (e.g. "skipping symlink") before the JSON.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let json = &stdout[stdout.find("\n{").map_or(0, |i| i + 1)..];
    let theirs: serde_json::Value = serde_json::from_str(json).unwrap();
    let ours = build(&dir, layout(64 << 20, 1 << 20, 16 << 20));
    let ours = serde_json::to_value(&ours).unwrap();
    let theirs = theirs.get("manifest").cloned().unwrap_or(theirs);
    if ours != theirs {
        let (o, t) = (&ours["files"], &theirs["files"]);
        for i in 0..o.as_array().unwrap().len().max(t.as_array().unwrap().len()) {
            if o[i] != t[i] {
                panic!(
                    "first difference at file {i}:\nours:   {}\ntheirs: {}",
                    o[i], t[i]
                );
            }
        }
        panic!("files match but packs differ");
    }
    println!(
        "manifests match: {} files, {} packs",
        ours["files"].as_array().unwrap().len(),
        ours["packs"].as_array().unwrap().len()
    );
}

/// Stores every PUT blob and rejects the first attempt at one with 400.
struct BlobServer {
    blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    reject_once: Arc<Mutex<Option<String>>>,
}

impl wiremock::Respond for BlobServer {
    fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
        let hash = req.url.path().rsplit('/').next().unwrap().to_string();
        if sha(&req.body) != hash {
            return wiremock::ResponseTemplate::new(400);
        }
        if self.reject_once.lock().take_if(|h| *h == hash).is_some() {
            return wiremock::ResponseTemplate::new(400).set_body_json(
                serde_json::json!({ "error": "bad_request", "message": "hash mismatch" }),
            );
        }
        self.blobs.lock().insert(hash, req.body.clone());
        wiremock::ResponseTemplate::new(204)
    }
}

#[tokio::test]
async fn sends_only_missing_blobs_and_retries_rejected_ones() {
    use wiremock::{
        matchers::{method, path_regex},
        Mock, MockServer,
    };
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("b")).unwrap();
    fs::write(dir.path().join("a"), b"0123456789").unwrap();
    fs::write(dir.path().join("b/c"), b"").unwrap();
    fs::write(dir.path().join("b/d"), b"small").unwrap();
    fs::write(dir.path().join("e"), b"tiny").unwrap();
    let m = Arc::new(build(dir.path(), layout(4, 8, 64)));
    let blobs = Arc::new(blob_index(&m));

    // The server already has the first chunk of "a".
    let have = m.files[0].chunks[0].clone();
    let missing: Vec<MissingBlob> = blobs
        .keys()
        .filter(|h| **h != have)
        .map(|h| MissingBlob {
            hash: h.clone(),
            size: 0,
        })
        .collect();
    let reject = missing[0].hash.clone();

    let server = MockServer::start().await;
    let stored = Arc::new(Mutex::new(HashMap::new()));
    Mock::given(method("PUT"))
        .and(path_regex(
            r"^/api/v1/client/uploads/upl_1/blobs/[0-9a-f]{64}$",
        ))
        .respond_with(BlobServer {
            blobs: stored.clone(),
            reject_once: Arc::new(Mutex::new(Some(reject))),
        })
        .mount(&server)
        .await;
    let api = ApiClient::new(
        &url::Url::parse(&format!("{}/", server.uri())).unwrap(),
        Some("t".into()),
    )
    .unwrap();
    let active = Arc::new(Active::new(
        "upl_1",
        "t",
        "v",
        dir.path(),
        UploadPhase::Uploading,
    ));

    let wanted: HashSet<String> = missing.iter().map(|b| b.hash.clone()).collect();
    send_blobs(&api, "upl_1", dir.path(), &m, &blobs, missing, &active)
        .await
        .unwrap();
    {
        let stored = stored.lock();
        assert_eq!(stored.keys().cloned().collect::<HashSet<_>>(), wanted);
        assert!(
            !stored.contains_key(&have),
            "blobs the server has aren't sent"
        );
        let sent: u64 = stored.values().map(|b| b.len() as u64).sum();
        assert_eq!(active.done.load(Ordering::Relaxed), sent);
    }

    // An unknown blob stops the upload instead of sending garbage.
    let unknown = vec![MissingBlob {
        hash: "0".repeat(64),
        size: 1,
    }];
    assert!(
        send_blobs(&api, "upl_1", dir.path(), &m, &blobs, unknown, &active)
            .await
            .is_err()
    );
}
