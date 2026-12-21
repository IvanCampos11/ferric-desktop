//! Uploading large snapshots in pieces (server capability `save_chunks`).
//!
//! A reverse proxy or tunnel in front of the server often refuses request
//! bodies over ~100 MB, or gives up on requests after ~100 s, so a big save
//! zip sent in one request may never arrive. Servers with `save_chunks` take
//! it in pieces instead: start an upload (size and SHA-256), send each piece
//! at the offset the server has reached, then finish it, which the server
//! checks exactly like a single upload.
//!
//! The upload is kept in the game's sync record (`GameSync::pieces`) and the
//! zip next to it, so after a dropped connection, or a restart, it carries on
//! from what the server has instead of starting over, as long as the save
//! files haven't changed since. A conflict when finishing leaves it on the
//! server: if the player keeps this device's saves, it's finished with
//! `force` without sending it again.

use std::{ops::Range, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    api::{ApiClient, SaveSnapshot},
    error::{Error, Result},
};

/// Zips larger than this go in pieces when the server supports it.
pub const PIECES_ABOVE: u64 = 8 << 20;
/// Largest piece sent; the server may ask for smaller ones. Leaves room
/// for slow uplinks within a proxy's request timeout.
pub const PIECE: u64 = 8 << 20;
/// Smallest piece when a proxy refuses pieces as too large.
const MIN_PIECE: u64 = 1 << 20;
/// Failures in a row (without progress) before giving up for now.
const MAX_FAILURES: u32 = 5;
#[cfg(not(test))]
const PAUSE: Duration = Duration::from_secs(2);
#[cfg(test)]
const PAUSE: Duration = Duration::from_millis(1);

/// How to send a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Pieces,
    /// One `POST`, as servers without `save_chunks` need.
    Single,
}

pub fn mode(server_has_pieces: bool, size: u64) -> Mode {
    if server_has_pieces && size > PIECES_ABOVE {
        Mode::Pieces
    } else {
        Mode::Single
    }
}

/// Bytes per piece: at most [`PIECE`], and no more than the server takes.
pub fn piece_size(server_chunk_size: u64) -> u64 {
    match server_chunk_size {
        0 => PIECE,
        n => n.min(PIECE),
    }
}

/// The bytes of the next piece, if any are left.
pub fn next_piece(size: u64, received: u64, piece: u64) -> Option<Range<u64>> {
    (received < size).then(|| received..received.saturating_add(piece.max(1)).min(size))
}

/// A smaller piece after a proxy refused one as too large (`None`: already
/// as small as it gets).
pub fn shrink(piece: u64) -> Option<u64> {
    (piece > MIN_PIECE).then(|| (piece / 2).max(MIN_PIECE))
}

/// What to do with an upload the server holds `received` bytes of.
#[derive(Debug, PartialEq, Eq)]
pub enum Resume {
    /// Send from this offset.
    From(u64),
    /// Everything is there.
    Finish,
    /// The server has more than the zip: something's off, start over.
    Restart,
}

pub fn resume(size: u64, received: u64) -> Resume {
    match received.cmp(&size) {
        std::cmp::Ordering::Less => Resume::From(received),
        std::cmp::Ordering::Equal => Resume::Finish,
        std::cmp::Ordering::Greater => Resume::Restart,
    }
}

/// An upload in pieces that isn't finished, kept in the sync record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingPieces {
    /// The server's upload id.
    pub id: String,
    pub sha256: String,
    pub size: u64,
    /// Bytes the server had confirmed when last heard from.
    pub received: u64,
    pub parent: Option<String>,
    pub force: bool,
    /// Fingerprint of the save files in the zip.
    pub fingerprint: String,
    pub started_at: String,
}

impl PendingPieces {
    /// Whether this is still the upload to make: the same save files on top
    /// of the same cloud version. An upload started without `force` can be
    /// finished with it, not the other way round.
    pub fn matches(&self, fingerprint: &str, parent: Option<&str>, force: bool) -> bool {
        self.fingerprint == fingerprint
            && self.parent.as_deref() == parent
            && (force || !self.force)
    }
}

/// Message for a `413` from a single upload.
pub fn too_large(size: u64, server_has_pieces: bool) -> String {
    let mb = (size >> 20).max(1);
    if server_has_pieces {
        format!("The server, or a proxy in front of it, refused the {mb} MB upload as too large. Ask the server admin to raise the upload size limit.")
    } else {
        format!("The server, or a proxy in front of it, refused the {mb} MB upload as too large. Ask the server admin to update Ferric, which can take large saves in pieces, or to raise the proxy's upload size limit.")
    }
}

/// One snapshot to send.
pub struct Job<'a> {
    pub game_id: &'a str,
    pub platform: &'a str,
    pub parent: Option<&'a str>,
    pub force: bool,
    pub zip: &'a [u8],
    pub sha256: &'a str,
    pub fingerprint: &'a str,
    pub started_at: &'a str,
}

#[derive(Debug)]
pub enum Sent {
    Done(SaveSnapshot),
    /// The cloud moved on from `parent`.
    Conflict,
    /// The server can't take pieces after all: send it in one request.
    Unsupported,
}

/// Sends `job.zip` in pieces, carrying on with `pending` if it's an upload
/// of exactly these bytes (any other is cancelled). `save` is told whenever
/// the upload to remember changes (`None`: nothing left to resume).
pub async fn send(
    api: &ApiClient,
    job: &Job<'_>,
    pending: Option<PendingPieces>,
    mut save: impl FnMut(Option<&PendingPieces>),
) -> Result<Sent> {
    let size = job.zip.len() as u64;
    let mut current = match pending {
        Some(p) if p.sha256 == job.sha256 && p.size == size => {
            log::info!(
                "cloud saves for {}: resuming upload {} ({} of {size} bytes sent before)",
                job.game_id,
                p.id,
                p.received
            );
            Some(p)
        }
        Some(p) => {
            log::info!(
                "cloud saves for {}: dropping unfinished upload {} of older saves",
                job.game_id,
                p.id
            );
            if let Err(e) = api.save_upload_cancel(&p.id).await {
                log::info!(
                    "cloud saves for {}: couldn't cancel {}: {e}",
                    job.game_id,
                    p.id
                );
            }
            save(None);
            None
        }
        None => None,
    };
    let mut status = None;
    let mut piece = PIECE;
    let mut failures = 0u32;
    let mut restarts = 0u32;

    // Counts a failure and waits, or gives up with `e`.
    macro_rules! retry_or_fail {
        ($e:expr) => {{
            let e = $e;
            if failures >= MAX_FAILURES {
                return Err(e);
            }
            failures += 1;
            log::warn!(
                "cloud saves for {}: upload attempt failed ({e}); retrying",
                job.game_id
            );
            tokio::time::sleep(PAUSE * failures).await;
            continue;
        }};
    }
    // The server lost the upload (expired, replaced): start a new one, once.
    macro_rules! start_over {
        ($e:expr) => {{
            let e = $e;
            current = None;
            status = None;
            save(None);
            if restarts >= 1 {
                return Err(e);
            }
            restarts += 1;
            log::info!(
                "cloud saves for {}: the server lost the upload ({e}); starting over",
                job.game_id
            );
            continue;
        }};
    }

    loop {
        let Some(p) = current.as_mut() else {
            match api
                .save_upload_start(
                    job.game_id,
                    job.platform,
                    job.parent,
                    job.force,
                    size,
                    job.sha256,
                )
                .await
            {
                Ok(s) => {
                    let p = PendingPieces {
                        id: s.id.clone(),
                        sha256: job.sha256.to_string(),
                        size,
                        received: s.received,
                        parent: job.parent.map(str::to_string),
                        force: job.force,
                        fingerprint: job.fingerprint.to_string(),
                        started_at: job.started_at.to_string(),
                    };
                    log::info!(
                        "cloud saves for {}: sending {size} bytes in pieces as upload {} (kept until {})",
                        job.game_id,
                        p.id,
                        s.expires_at.as_deref().unwrap_or("unknown")
                    );
                    save(Some(&p));
                    current = Some(p);
                    status = Some(s);
                    continue;
                }
                Err(e) if e.is_api("conflict") => return Ok(Sent::Conflict),
                // Older server (no such route), or the route is refused.
                Err(Error::Api {
                    status: 404 | 405, ..
                }) => return Ok(Sent::Unsupported),
                Err(e) if e.is_retryable() => retry_or_fail!(e),
                Err(e) => return Err(e),
            }
        };
        let s = match status.take() {
            Some(s) => s,
            None => match api.save_upload_status(&p.id).await {
                Ok(s) => s,
                Err(e) if e.is_api("not_found") => start_over!(e),
                Err(e) if e.is_retryable() => retry_or_fail!(e),
                Err(e) => return Err(e),
            },
        };
        let other_zip = (s.size != 0 && s.size != size)
            || (!s.sha256.is_empty() && !s.sha256.eq_ignore_ascii_case(job.sha256));
        if other_zip {
            let _ = api.save_upload_cancel(&p.id).await;
            start_over!(Error::Internal(format!(
                "upload {} on the server is for another zip",
                p.id
            )));
        }
        piece = piece.min(piece_size(s.chunk_size));
        if p.received != s.received {
            p.received = s.received;
            save(Some(p));
        }
        match resume(size, s.received) {
            Resume::Restart => {
                let _ = api.save_upload_cancel(&p.id).await;
                start_over!(Error::Internal(format!(
                    "the server holds {} bytes of a {size}-byte upload",
                    s.received
                )));
            }
            Resume::From(offset) => {
                let Some(range) = next_piece(size, offset, piece) else {
                    continue;
                };
                let bytes = job.zip[range.start as usize..range.end as usize].to_vec();
                match api.save_upload_put(&p.id, offset, bytes).await {
                    Ok(s) => {
                        failures = 0;
                        log::info!(
                            "cloud saves for {}: sent {} of {size} bytes",
                            job.game_id,
                            s.received
                        );
                        status = Some(s);
                    }
                    Err(Error::Api { status: 413, .. }) => match shrink(piece) {
                        Some(smaller) => {
                            log::info!(
                                "cloud saves for {}: a {piece}-byte piece was refused as too large; trying {smaller}",
                                job.game_id
                            );
                            piece = smaller;
                            status = Some(s);
                        }
                        None => {
                            return Err(Error::invalid(format!(
                                "A proxy in front of the server refuses even {} MB pieces of the save upload. Ask the server admin to raise its upload size limit.",
                                (piece >> 20).max(1)
                            )))
                        }
                    },
                    Err(e) if e.is_api("not_found") => start_over!(e),
                    // The wrong offset (an earlier answer got lost), a piece
                    // that arrived incomplete, or another request still
                    // running: ask where it stands and go on from there.
                    Err(e @ Error::Api { status: 400 | 409, .. }) => retry_or_fail!(e),
                    Err(e) if e.is_retryable() => retry_or_fail!(e),
                    Err(e) => return Err(e),
                }
            }
            Resume::Finish => match api.save_upload_finish(&p.id, job.force).await {
                Ok(snapshot) => {
                    save(None);
                    return Ok(Sent::Done(snapshot));
                }
                // The upload stays on the server, and in the record.
                Err(e) if e.is_api("conflict") => return Ok(Sent::Conflict),
                // The answer to an earlier finish may have been lost after
                // the server stored it.
                Err(e) if e.is_api("not_found") || e.is_retryable() => {
                    if let Some(done) = finished_anyway(api, job).await {
                        save(None);
                        return Ok(Sent::Done(done));
                    }
                    if e.is_api("not_found") {
                        start_over!(e);
                    }
                    retry_or_fail!(e);
                }
                // The data was wrong; the server dropped the upload.
                Err(e @ Error::Api { status: 400, .. }) => start_over!(e),
                Err(e) => return Err(e),
            },
        }
    }
}

/// The cloud version, if it is exactly this zip.
async fn finished_anyway(api: &ApiClient, job: &Job<'_>) -> Option<SaveSnapshot> {
    let info = api.saves(job.game_id).await.ok()?;
    info.cloud
        .filter(|c| c.sha256.eq_ignore_ascii_case(job.sha256))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use wiremock::{matchers::any, Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::*;
    use crate::{api::normalize_server_url, fsutil};

    #[test]
    fn plans_pieces() {
        assert_eq!(mode(true, PIECES_ABOVE + 1), Mode::Pieces);
        assert_eq!(mode(true, PIECES_ABOVE), Mode::Single);
        assert_eq!(mode(false, 100 << 20), Mode::Single);

        assert_eq!(piece_size(0), PIECE);
        assert_eq!(piece_size(16 << 20), PIECE);
        assert_eq!(piece_size(1 << 20), 1 << 20);

        assert_eq!(next_piece(25, 0, 10), Some(0..10));
        assert_eq!(next_piece(25, 20, 10), Some(20..25));
        assert_eq!(next_piece(25, 25, 10), None);
        assert_eq!(next_piece(5, 0, 0), Some(0..1));

        assert_eq!(shrink(8 << 20), Some(4 << 20));
        assert_eq!(shrink(3 << 19), Some(1 << 20));
        assert_eq!(shrink(1 << 20), None);
    }

    #[test]
    fn resumes_from_what_the_server_has() {
        assert_eq!(resume(100, 0), Resume::From(0));
        assert_eq!(resume(100, 40), Resume::From(40));
        assert_eq!(resume(100, 100), Resume::Finish);
        assert_eq!(resume(100, 140), Resume::Restart);

        let p = PendingPieces {
            fingerprint: "f1".into(),
            parent: Some("s1".into()),
            ..Default::default()
        };
        assert!(p.matches("f1", Some("s1"), false));
        assert!(p.matches("f1", Some("s1"), true), "may finish with force");
        assert!(!p.matches("f2", Some("s1"), false), "the saves changed");
        assert!(!p.matches("f1", Some("s2"), false), "another base");
        assert!(!p.matches("f1", None, false));
        let forced = PendingPieces {
            force: true,
            ..p.clone()
        };
        assert!(!forced.matches("f1", Some("s1"), false));
    }

    #[test]
    fn explains_refused_uploads() {
        assert!(too_large(100 << 20, false).contains("update Ferric"));
        assert!(too_large(100 << 20, false).contains("100 MB"));
        assert!(!too_large(100 << 20, true).contains("update Ferric"));
    }

    /// Just enough of a server for uploads in pieces.
    #[derive(Default)]
    struct Fake {
        /// Upload id → (declared size, sha256, bytes so far).
        uploads: std::collections::HashMap<String, (u64, String, Vec<u8>)>,
        chunk_size: u64,
        /// Store the next N pieces but answer 502 (a proxy timing out).
        lose_answers: u32,
        /// Refuse finishing as a conflict.
        conflict: bool,
        /// No piece uploads (an older server).
        old: bool,
        created: u32,
        offsets: Vec<u64>,
        finished: Option<Vec<u8>>,
    }

    #[derive(Clone, Default)]
    struct FakeServer(Arc<Mutex<Fake>>);

    impl FakeServer {
        fn status(
            code: u16,
            id: &str,
            upload: &(u64, String, Vec<u8>),
            chunk_size: u64,
        ) -> ResponseTemplate {
            ResponseTemplate::new(code).set_body_json(serde_json::json!({
                "id": id, "size": upload.0, "sha256": upload.1,
                "received": upload.2.len(), "chunk_size": chunk_size,
            }))
        }
    }

    impl Respond for FakeServer {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let mut fake = self.0.lock().unwrap();
            let path = request.url.path().trim_start_matches("/api/v1/client/");
            let parts: Vec<&str> = path.split('/').collect();
            let error = |status: u16, code: &str| {
                ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({ "error": code, "message": code }))
            };
            match (request.method.as_str(), parts.as_slice()) {
                ("POST", ["games", _, "save-uploads"]) => {
                    if fake.old {
                        return ResponseTemplate::new(404);
                    }
                    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                    fake.created += 1;
                    let id = format!("up{}", fake.created);
                    let upload = (
                        body["size"].as_u64().unwrap(),
                        body["sha256"].as_str().unwrap().to_string(),
                        Vec::new(),
                    );
                    let chunk = fake.chunk_size;
                    let response = Self::status(201, &id, &upload, chunk);
                    fake.uploads.insert(id, upload);
                    response
                }
                ("GET", ["save-uploads", id]) => match fake.uploads.get(*id) {
                    Some(upload) => Self::status(200, id, upload, fake.chunk_size),
                    None => error(404, "not_found"),
                },
                ("PUT", ["save-uploads", id]) => {
                    let offset: u64 = request
                        .url
                        .query_pairs()
                        .find(|(k, _)| k == "offset")
                        .unwrap()
                        .1
                        .parse()
                        .unwrap();
                    fake.offsets.push(offset);
                    let chunk = fake.chunk_size;
                    let lose = fake.lose_answers > 0;
                    let Some(upload) = fake.uploads.get_mut(*id) else {
                        return error(404, "not_found");
                    };
                    if offset != upload.2.len() as u64 {
                        return error(409, "conflict");
                    }
                    assert!(request.body.len() as u64 <= chunk);
                    upload.2.extend_from_slice(&request.body);
                    let response = Self::status(200, id, upload, chunk);
                    if lose {
                        fake.lose_answers -= 1;
                        return ResponseTemplate::new(502);
                    }
                    response
                }
                ("POST", ["save-uploads", id, "finish"]) => {
                    if fake.conflict {
                        return error(409, "conflict");
                    }
                    let Some(upload) = fake.uploads.remove(*id) else {
                        return error(404, "not_found");
                    };
                    assert_eq!(fsutil::sha256_hex(&upload.2), upload.1);
                    let sha = upload.1.clone();
                    fake.finished = Some(upload.2);
                    ResponseTemplate::new(201)
                        .set_body_json(serde_json::json!({ "id": "save_new", "sha256": sha }))
                }
                ("GET", ["games", _, "saves"]) => {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({ "cloud": null }))
                }
                ("DELETE", ["save-uploads", id]) => {
                    fake.uploads.remove(*id);
                    ResponseTemplate::new(204)
                }
                other => panic!("unexpected request {other:?}"),
            }
        }
    }

    async fn fake(setup: impl FnOnce(&mut Fake)) -> (MockServer, FakeServer, ApiClient) {
        let server = MockServer::start().await;
        let fake = FakeServer::default();
        {
            let mut state = fake.0.lock().unwrap();
            state.chunk_size = 1000;
            setup(&mut state);
        }
        Mock::given(any())
            .respond_with(fake.clone())
            .mount(&server)
            .await;
        let api = ApiClient::new(
            &normalize_server_url(&server.uri()).unwrap(),
            Some("token".into()),
        )
        .unwrap();
        (server, fake, api)
    }

    fn zip(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i % 253) as u8).collect()
    }

    fn job<'a>(zip: &'a [u8], sha: &'a str) -> Job<'a> {
        Job {
            game_id: "game_1",
            platform: "windows",
            parent: Some("s1"),
            force: false,
            zip,
            sha256: sha,
            fingerprint: "f1",
            started_at: "2026-01-01T00:00:00Z",
        }
    }

    #[tokio::test]
    async fn sends_in_pieces_through_lost_answers() {
        let (_server, fake, api) = fake(|f| f.lose_answers = 1).await;
        let bytes = zip(3500);
        let sha = fsutil::sha256_hex(&bytes);
        let mut saved = Vec::new();
        let sent = send(&api, &job(&bytes, &sha), None, |p| saved.push(p.cloned()))
            .await
            .unwrap();
        assert!(matches!(sent, Sent::Done(s) if s.id == "save_new"));
        let fake = fake.0.lock().unwrap();
        assert_eq!(fake.finished.as_deref(), Some(bytes.as_slice()));
        // The first piece's answer was lost; the client asked and went on
        // from 1000 instead of sending it again.
        assert_eq!(fake.offsets, vec![0, 1000, 2000, 3000]);
        assert_eq!(saved.first().unwrap().as_ref().unwrap().id, "up1");
        assert_eq!(saved.last().unwrap(), &None, "nothing left to resume");
    }

    #[tokio::test]
    async fn resumes_an_upload_after_a_restart() {
        let bytes = zip(3500);
        let sha = fsutil::sha256_hex(&bytes);
        let (_server, fake, api) = fake(|f| {
            f.uploads
                .insert("up7".into(), (3500, sha.clone(), bytes[..2000].to_vec()));
        })
        .await;
        let pending = PendingPieces {
            id: "up7".into(),
            sha256: sha.clone(),
            size: 3500,
            received: 1000,
            parent: Some("s1".into()),
            fingerprint: "f1".into(),
            ..Default::default()
        };
        let mut saved = Vec::new();
        let sent = send(&api, &job(&bytes, &sha), Some(pending), |p| {
            saved.push(p.cloned())
        })
        .await
        .unwrap();
        assert!(matches!(sent, Sent::Done(_)));
        let fake = fake.0.lock().unwrap();
        assert_eq!(fake.created, 0, "no new upload");
        assert_eq!(fake.offsets, vec![2000, 3000]);
        assert_eq!(fake.finished.as_deref(), Some(bytes.as_slice()));
        // The record learned the server's offset first.
        assert_eq!(saved[0].as_ref().unwrap().received, 2000);
    }

    #[tokio::test]
    async fn replaces_an_upload_of_other_saves() {
        let bytes = zip(1500);
        let sha = fsutil::sha256_hex(&bytes);
        let (_server, fake, api) = fake(|f| {
            f.uploads
                .insert("up9".into(), (999, "old".into(), vec![1; 10]));
        })
        .await;
        let stale = PendingPieces {
            id: "up9".into(),
            sha256: "old".into(),
            size: 999,
            ..Default::default()
        };
        let sent = send(&api, &job(&bytes, &sha), Some(stale), |_| {})
            .await
            .unwrap();
        assert!(matches!(sent, Sent::Done(_)));
        let fake = fake.0.lock().unwrap();
        assert!(!fake.uploads.contains_key("up9"), "cancelled");
        assert_eq!(fake.created, 1);
    }

    #[tokio::test]
    async fn a_conflict_keeps_the_upload_to_finish_later() {
        let (_server, fake, api) = fake(|f| f.conflict = true).await;
        let bytes = zip(1200);
        let sha = fsutil::sha256_hex(&bytes);
        let mut saved = Vec::new();
        let sent = send(&api, &job(&bytes, &sha), None, |p| saved.push(p.cloned()))
            .await
            .unwrap();
        assert!(matches!(sent, Sent::Conflict));
        let kept = saved.last().unwrap().clone().unwrap();
        assert_eq!(kept.received, 1200);

        // The player keeps this device's saves: finished with force, nothing
        // sent again.
        fake.0.lock().unwrap().conflict = false;
        let before = fake.0.lock().unwrap().offsets.len();
        let forced = Job {
            force: true,
            ..job(&bytes, &sha)
        };
        assert!(kept.matches("f1", Some("s1"), true));
        let sent = send(&api, &forced, Some(kept), |_| {}).await.unwrap();
        assert!(matches!(sent, Sent::Done(_)));
        assert_eq!(fake.0.lock().unwrap().offsets.len(), before);
    }

    #[tokio::test]
    async fn older_servers_get_a_single_upload() {
        let (_server, _fake, api) = fake(|f| f.old = true).await;
        let bytes = zip(100);
        let sha = fsutil::sha256_hex(&bytes);
        let sent = send(&api, &job(&bytes, &sha), None, |_| {}).await.unwrap();
        assert!(matches!(sent, Sent::Unsupported));
    }
}
