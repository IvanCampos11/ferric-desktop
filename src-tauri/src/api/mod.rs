//! HTTP client for the Ferric client API. The bearer token lives only here and
//! in the OS keychain; it is never handed to the webview.

mod collections;
mod reports;
mod serverinfo;
mod types;

use std::{sync::Arc, time::Duration};

use reqwest::{RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{
    error::{Error, Result},
    fsutil,
};
pub use collections::{Collection, CollectionLimits};
pub use serverinfo::{cap, Compat, CompatStatus, ServerInfoResponse};
pub use types::*;

const USER_AGENT: &str = concat!("ferric-desktop/", env!("CARGO_PKG_VERSION"));
const JSON_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_ASSET_BYTES: u64 = 32 << 20;

#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::Client,
    /// For upload parts: no per-read timeout, because a slow uplink can take
    /// longer than that to send a 16 MiB part before the server answers.
    upload_http: reqwest::Client,
    server: Url,
    token: Option<Arc<str>>,
}

/// Turns whatever the user typed ("games.example.com", "http://nas:8080/ferric")
/// into a canonical base URL with a trailing slash.
pub fn normalize_server_url(input: &str) -> Result<Url> {
    let input = input.trim();
    let with_scheme = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let bad = || Error::invalid("That doesn't look like a valid server address.");
    let mut url = Url::parse(&with_scheme).map_err(|_| bad())?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(bad());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Error::invalid(
            "Don't put a username or password in the server address.",
        ));
    }
    url.set_query(None);
    url.set_fragment(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

impl ApiClient {
    pub fn new(server: &Url, token: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            // Applies per read, so large chunk downloads only fail when stalled.
            .read_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(30))
            // HTTP/1.1 on purpose: each parallel chunk download gets its own TCP
            // connection. Over HTTP/2 they'd share one connection and one
            // flow-control window, and a single lost packet slows them all.
            .http1_only()
            .build()?;
        let upload_http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .build()?;
        Ok(Self {
            http,
            upload_http,
            server: server.clone(),
            token: token.map(Into::into),
        })
    }

    pub fn server(&self) -> &Url {
        &self.server
    }

    /// `{server}/api/v1/client/{segments...}`, with each segment escaped.
    fn endpoint(&self, segments: &[&str]) -> Url {
        let mut url = self.server.clone();
        url.path_segments_mut()
            .expect("server URL is http(s)")
            .pop_if_empty()
            .extend(["api", "v1", "client"])
            .extend(segments);
        url
    }

    fn authed(&self, rb: RequestBuilder) -> Result<RequestBuilder> {
        let token = self.token.as_deref().ok_or(Error::NotSignedIn)?;
        Ok(rb.bearer_auth(token))
    }

    async fn json<T: DeserializeOwned>(rb: RequestBuilder) -> Result<T> {
        let resp = check(rb.timeout(JSON_TIMEOUT).send().await?).await?;
        Ok(resp.json().await?)
    }

    async fn no_content(rb: RequestBuilder) -> Result<()> {
        check(rb.timeout(JSON_TIMEOUT).send().await?).await?;
        Ok(())
    }

    // ---- Unauthenticated ----

    /// `GET /info`. `None` when the server predates it (`404`).
    pub async fn info(&self) -> Result<Option<ServerInfoResponse>> {
        match Self::json(self.http.get(self.endpoint(&["info"]))).await {
            Ok(info) => Ok(Some(info)),
            Err(Error::Api { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Compatibility from `/info` plus `/me`'s `server` object. Any failure
    /// other than the `404` of an older server falls back to `/me` alone.
    pub async fn compat(&self, me: Option<&ServerInfo>) -> Compat {
        let info = self.info().await.unwrap_or_else(|e| {
            log::warn!("could not read server info: {e}");
            None
        });
        Compat::evaluate(info.as_ref(), me, env!("CARGO_PKG_VERSION"))
    }

    // ---- Pairing ----

    pub async fn pair_start(&self, name: &str, platform: &str) -> Result<PairStart> {
        let body = serde_json::json!({ "name": name, "platform": platform });
        Self::json(
            self.http
                .post(self.endpoint(&["pair", "start"]))
                .json(&body),
        )
        .await
    }

    pub async fn pair_poll(&self, poll_token: &str) -> Result<PairPoll> {
        let body = serde_json::json!({ "poll_token": poll_token });
        Self::json(self.http.post(self.endpoint(&["pair", "poll"])).json(&body)).await
    }

    // ---- Authenticated ----

    pub async fn me(&self) -> Result<Me> {
        Self::json(self.authed(self.http.get(self.endpoint(&["me"])))?).await
    }

    pub async fn sign_out(&self) -> Result<()> {
        Self::no_content(self.authed(self.http.post(self.endpoint(&["sign-out"])))?).await
    }

    pub async fn library(&self) -> Result<Vec<Game>> {
        let r: LibraryResponse =
            Self::json(self.authed(self.http.get(self.endpoint(&["library"])))?).await?;
        Ok(r.into_games())
    }

    pub async fn game(&self, game_id: &str) -> Result<Game> {
        let r: GameResponse =
            Self::json(self.authed(self.http.get(self.endpoint(&["games", game_id])))?).await?;
        Ok(r.into_game())
    }

    pub async fn manifest(&self, version_id: &str) -> Result<ManifestResponse> {
        let url = self.endpoint(&["versions", version_id, "manifest"]);
        Self::json(self.authed(self.http.get(url))?).await
    }

    pub async fn delta(&self, version_id: &str, from: &str) -> Result<Delta> {
        let mut url = self.endpoint(&["versions", version_id, "delta"]);
        url.query_pairs_mut().append_pair("from", from);
        Self::json(self.authed(self.http.get(url))?).await
    }

    /// Starts a chunk download; the caller streams the body. With `from`, asks
    /// for the rest of the chunk only (`206`); servers may ignore that (`200`).
    pub async fn chunk(
        &self,
        version_id: &str,
        file: usize,
        chunk: usize,
        from: Option<u64>,
    ) -> Result<Response> {
        let (file, chunk) = (file.to_string(), chunk.to_string());
        let url = self.endpoint(&["versions", version_id, "files", &file, "chunks", &chunk]);
        self.download(url, from).await
    }

    /// Starts a pack download (format 2: several small files concatenated).
    pub async fn pack(&self, version_id: &str, pack: usize, from: Option<u64>) -> Result<Response> {
        let pack = pack.to_string();
        let url = self.endpoint(&["versions", version_id, "packs", &pack]);
        self.download(url, from).await
    }

    /// Chunk and pack downloads. The server may redirect (`302`) to its
    /// storage, e.g. a pre-signed S3 URL. reqwest follows it and drops the
    /// `Authorization` header for the other host, as the API requires; the
    /// `Range` header is kept, and S3 honours it.
    async fn download(&self, url: Url, from: Option<u64>) -> Result<Response> {
        let mut req = self.authed(self.http.get(url))?;
        if let Some(from) = from {
            req = req.header(reqwest::header::RANGE, format!("bytes={from}-"));
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() && !self.same_origin(resp.url()) {
            // The storage refused (an expired signature is a 403) or failed.
            // Asking the server again gets a freshly signed link.
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                return check(resp).await;
            }
            return Err(Error::Transient(format!(
                "storage answered {}",
                status.as_u16()
            )));
        }
        check(resp).await
    }

    fn same_origin(&self, url: &Url) -> bool {
        url.scheme() == self.server.scheme()
            && url.host_str() == self.server.host_str()
            && url.port_or_known_default() == self.server.port_or_known_default()
    }

    /// Fetches server-relative artwork (`/assets/...`). Callers validate `path`.
    pub async fn asset(&self, path: &str) -> Result<Vec<u8>> {
        let url = self
            .server
            .join(path)
            .map_err(|_| Error::invalid("bad asset path"))?;
        let resp = check(
            self.authed(self.http.get(url))?
                .timeout(JSON_TIMEOUT)
                .send()
                .await?,
        )
        .await?;
        if resp.content_length().is_some_and(|n| n > MAX_ASSET_BYTES) {
            return Err(Error::invalid("asset too large"));
        }
        Ok(resp.bytes().await?.to_vec())
    }

    // ---- Uploads (admins only) ----

    pub async fn upload_targets(&self) -> Result<UploadTargets> {
        Self::json(self.authed(self.http.get(self.endpoint(&["uploads", "targets"])))?).await
    }

    pub async fn upload_start(&self, body: &StartUpload) -> Result<UploadInfo> {
        // The manifest can be large (up to 256 MiB for a million files), and
        // the server compares every blob against its storage before answering.
        let rb = self.authed(self.upload_http.post(self.endpoint(&["uploads"])))?;
        let resp = check(
            rb.json(body)
                .timeout(Duration::from_secs(600))
                .send()
                .await?,
        )
        .await?;
        Ok(resp.json().await?)
    }

    pub async fn uploads(&self) -> Result<Vec<UploadInfo>> {
        let r: UploadList =
            Self::json(self.authed(self.http.get(self.endpoint(&["uploads"])))?).await?;
        Ok(r.into_uploads())
    }

    pub async fn upload(&self, id: &str) -> Result<UploadInfo> {
        Self::json(self.authed(self.http.get(self.endpoint(&["uploads", id])))?).await
    }

    /// Sends one chunk or pack. The server checks it against its hash (and
    /// each packed file against its own) before storing it.
    pub async fn upload_blob(&self, id: &str, sha256: &str, data: Vec<u8>) -> Result<()> {
        // Generous: at least 2 minutes, or 32 KiB/s for the whole blob.
        let timeout = Duration::from_secs(120.max(data.len() as u64 / (32 << 10)));
        let rb = self
            .authed(
                self.upload_http
                    .put(self.endpoint(&["uploads", id, "blobs", sha256])),
            )?
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(data)
            .timeout(timeout);
        check(rb.send().await?).await?;
        Ok(())
    }

    pub async fn upload_finish(&self, id: &str) -> Result<UploadFinished> {
        // Moving files into the library can take a while for big versions.
        let rb = self.authed(
            self.upload_http
                .post(self.endpoint(&["uploads", id, "finish"])),
        )?;
        let resp = check(rb.timeout(Duration::from_secs(600)).send().await?).await?;
        Ok(resp.json().await?)
    }

    pub async fn upload_cancel(&self, id: &str) -> Result<()> {
        Self::no_content(self.authed(self.http.delete(self.endpoint(&["uploads", id])))?).await
    }

    // ---- Cloud saves ----

    pub async fn saves(&self, game_id: &str) -> Result<SavesInfo> {
        Self::json(self.authed(self.http.get(self.endpoint(&["games", game_id, "saves"])))?).await
    }

    /// Uploads a save zip. `201` (new) and `200` (identical to the cloud
    /// version) both return the snapshot that is now the cloud version.
    pub async fn upload_save(
        &self,
        game_id: &str,
        platform: &str,
        parent: Option<&str>,
        force: bool,
        zip: Vec<u8>,
    ) -> Result<SaveSnapshot> {
        let mut url = self.endpoint(&["games", game_id, "saves"]);
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("platform", platform);
            if let Some(parent) = parent {
                q.append_pair("parent", parent);
            }
            if force {
                q.append_pair("force", "true");
            }
        }
        let timeout = Duration::from_secs(120.max(zip.len() as u64 / (32 << 10)));
        let rb = self
            .authed(self.upload_http.post(url))?
            .header("X-Ferric-Save-Sha256", fsutil::sha256_hex(&zip))
            .header(reqwest::header::CONTENT_TYPE, "application/zip")
            .body(zip)
            .timeout(timeout);
        Ok(check(rb.send().await?).await?.json().await?)
    }

    // ---- Cloud saves in pieces (`save_chunks`) ----

    /// Starts an upload of a `size`-byte zip that is then sent in pieces.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_upload_start(
        &self,
        game_id: &str,
        platform: &str,
        parent: Option<&str>,
        force: bool,
        size: u64,
        sha256: &str,
    ) -> Result<SaveUpload> {
        let body = serde_json::json!({
            "platform": platform,
            "parent": parent,
            "force": force,
            "size": size,
            "sha256": sha256,
        });
        let url = self.endpoint(&["games", game_id, "save-uploads"]);
        Self::json(self.authed(self.http.post(url))?.json(&body)).await
    }

    pub async fn save_upload_status(&self, id: &str) -> Result<SaveUpload> {
        Self::json(self.authed(self.http.get(self.endpoint(&["save-uploads", id])))?).await
    }

    /// Sends the piece of the zip that starts at `offset`.
    pub async fn save_upload_put(
        &self,
        id: &str,
        offset: u64,
        piece: Vec<u8>,
    ) -> Result<SaveUpload> {
        let mut url = self.endpoint(&["save-uploads", id]);
        url.query_pairs_mut()
            .append_pair("offset", &offset.to_string());
        let timeout = Duration::from_secs(120.max(piece.len() as u64 / (32 << 10)));
        let rb = self
            .authed(self.upload_http.put(url))?
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(piece)
            .timeout(timeout);
        Ok(check(rb.send().await?).await?.json().await?)
    }

    /// Turns a complete upload into a snapshot; answers like `upload_save`.
    pub async fn save_upload_finish(&self, id: &str, force: bool) -> Result<SaveSnapshot> {
        // The server hashes the zip and moves it to its storage, maybe a bucket.
        let rb = self
            .authed(
                self.upload_http
                    .post(self.endpoint(&["save-uploads", id, "finish"])),
            )?
            .json(&serde_json::json!({ "force": force }))
            .timeout(Duration::from_secs(600));
        Ok(check(rb.send().await?).await?.json().await?)
    }

    pub async fn save_upload_cancel(&self, id: &str) -> Result<()> {
        Self::no_content(self.authed(self.http.delete(self.endpoint(&["save-uploads", id])))?).await
    }

    /// Downloads a snapshot's zip and checks it against `X-Ferric-Save-Sha256`.
    /// A download that breaks off resumes where it stopped (`Range`) on
    /// servers that support it; others send the whole zip again.
    pub async fn download_save(&self, snapshot_id: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let url = self.endpoint(&["saves", snapshot_id]);
        let mut got = Vec::new();
        let mut expected = None;
        let mut failures = 0u32;
        loop {
            match self
                .download_save_into(url.clone(), max_bytes, &mut got, &mut expected)
                .await
            {
                Ok(()) => break,
                Err(e) if e.is_retryable() && failures < SAVE_DOWNLOAD_RETRIES => {
                    failures += 1;
                    log::warn!(
                        "cloud save {snapshot_id}: download stopped after {} bytes ({e}); resuming",
                        got.len()
                    );
                    tokio::time::sleep(SAVE_RETRY_PAUSE * failures).await;
                }
                Err(e) => return Err(e),
            }
        }
        if expected.is_some_and(|h| h != fsutil::sha256_hex(&got)) {
            return Err(Error::Transient(
                "the cloud save didn't match its hash".into(),
            ));
        }
        Ok(got)
    }

    /// One attempt: appends to `got` (asking for the rest when it already
    /// holds the start) until the zip is complete or the connection fails.
    async fn download_save_into(
        &self,
        url: Url,
        max_bytes: u64,
        got: &mut Vec<u8>,
        expected: &mut Option<String>,
    ) -> Result<()> {
        let from = (!got.is_empty()).then_some(got.len() as u64);
        let mut resp = match self.download(url, from).await {
            Err(Error::Api { status: 416, .. }) => {
                got.clear();
                return Err(Error::Transient(
                    "the cloud save changed while downloading".into(),
                ));
            }
            other => other?,
        };
        let hash = resp
            .headers()
            .get("X-Ferric-Save-Sha256")
            .and_then(|v| v.to_str().ok())
            .map(str::to_ascii_lowercase);
        if expected.is_some() && hash.is_some() && *expected != hash {
            got.clear();
        }
        if hash.is_some() {
            *expected = hash;
        }
        let content_range = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok());
        match range_reply(resp.status().as_u16(), content_range, got.len() as u64) {
            RangeReply::Append => {}
            RangeReply::Restart => got.clear(),
            RangeReply::Mismatch => {
                got.clear();
                return Err(Error::Transient(
                    "the server sent the wrong part of the cloud save".into(),
                ));
            }
        }
        let too_large = || Error::invalid("The cloud save is larger than the server allows.");
        if resp
            .content_length()
            .is_some_and(|n| n.saturating_add(got.len() as u64) > max_bytes)
        {
            return Err(too_large());
        }
        while let Some(chunk) = resp.chunk().await? {
            if (got.len() + chunk.len()) as u64 > max_bytes {
                return Err(too_large());
            }
            got.extend_from_slice(&chunk);
        }
        Ok(())
    }

    pub async fn report_playtime(&self, report: &PlaytimeReport) -> Result<()> {
        Self::no_content(
            self.authed(self.http.post(self.endpoint(&["playtime"])))?
                .json(report),
        )
        .await
    }
}

/// Attempts at a cloud save download that keep failing before giving up.
const SAVE_DOWNLOAD_RETRIES: u32 = 4;
#[cfg(not(test))]
const SAVE_RETRY_PAUSE: Duration = Duration::from_secs(2);
#[cfg(test)]
const SAVE_RETRY_PAUSE: Duration = Duration::from_millis(1);

/// What a download answer means for the bytes already received.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RangeReply {
    /// The rest, as asked: append it.
    Append,
    /// Everything from the start (the server ignored `Range`).
    Restart,
    /// A part that doesn't start where we are.
    Mismatch,
}

pub(crate) fn range_reply(status: u16, content_range: Option<&str>, have: u64) -> RangeReply {
    if status != 206 {
        return RangeReply::Restart;
    }
    // `bytes <start>-<end>/<total>`
    let start = content_range
        .and_then(|v| v.trim().strip_prefix("bytes "))
        .and_then(|v| v.split_once('-'))
        .and_then(|(start, _)| start.trim().parse::<u64>().ok());
    match start {
        Some(start) if start == have => RangeReply::Append,
        _ => RangeReply::Mismatch,
    }
}

/// Maps non-2xx responses to `Error`.
async fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    if status == StatusCode::UNAUTHORIZED {
        return Err(Error::Unauthorized);
    }
    let body: Option<ApiErrorBody> = resp.json().await.ok();
    let (code, message) = match body {
        Some(b) => {
            let msg = b.message.unwrap_or_else(|| b.error.replace('_', " "));
            (b.error, msg)
        }
        // No JSON body (e.g. a reverse proxy answered): derive the code from
        // the status so callers can still match on `not_found`, `conflict`...
        None => (
            code_for_status(status).to_string(),
            format!("Server error ({})", status.as_u16()),
        ),
    };
    Err(Error::Api {
        status: status.as_u16(),
        code,
        message,
    })
}

fn code_for_status(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 => "bad_request",
        403 => "forbidden",
        404 => "not_found",
        409 => "conflict",
        429 => "too_many_requests",
        _ => "internal_error",
    }
}

#[cfg(test)]
mod contract_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_server_urls() {
        let u = normalize_server_url(" games.example.com ").unwrap();
        assert_eq!(u.as_str(), "https://games.example.com/");
        let u = normalize_server_url("http://nas:8080/ferric?x=1").unwrap();
        assert_eq!(u.as_str(), "http://nas:8080/ferric/");
        assert!(normalize_server_url("ftp://x").is_err());
        assert!(normalize_server_url("https://user:pw@x").is_err());
    }

    #[tokio::test]
    async fn info_endpoint_and_old_servers() {
        use wiremock::{
            matchers::{method, path},
            Mock, MockServer, ResponseTemplate,
        };
        let server = MockServer::start().await;
        let api = ApiClient::new(&normalize_server_url(&server.uri()).unwrap(), None).unwrap();

        // Older servers: 404, so capabilities are assumed.
        assert!(api.info().await.unwrap().is_none());
        assert!(api.compat(None).await.legacy);

        Mock::given(method("GET"))
            .and(path("/api/v1/client/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "server": "ferric",
                "version": "0.2.0",
                "api_version": 1,
                "min_client_version": "0.1.0",
                "capabilities": ["library", "cloud_saves"]
            })))
            .mount(&server)
            .await;
        let info = api.info().await.unwrap().unwrap();
        assert_eq!(info.api_version, Some(1));
        let compat = api.compat(None).await;
        assert_eq!(compat.status, CompatStatus::Ok);
        assert!(!compat.legacy);
        assert!(compat.has(cap::CLOUD_SAVES));
    }

    #[test]
    fn ranged_answers_append_or_restart() {
        assert_eq!(range_reply(200, None, 0), RangeReply::Restart);
        // The server ignored the range: start again from scratch.
        assert_eq!(range_reply(200, None, 500), RangeReply::Restart);
        assert_eq!(
            range_reply(206, Some("bytes 500-999/1000"), 500),
            RangeReply::Append
        );
        assert_eq!(
            range_reply(206, Some("bytes 400-999/1000"), 500),
            RangeReply::Mismatch
        );
        assert_eq!(range_reply(206, None, 500), RangeReply::Mismatch);
    }

    #[tokio::test]
    async fn save_downloads_resume_where_they_stopped() {
        use wiremock::{
            matchers::{header, method, path},
            Mock, MockServer, ResponseTemplate,
        };
        let zip: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let sha = fsutil::sha256_hex(&zip);
        let client = |server: &MockServer| {
            ApiClient::new(
                &normalize_server_url(&server.uri()).unwrap(),
                Some("token".into()),
            )
            .unwrap()
        };

        // A server with Range: only the rest is fetched.
        let ranged = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/client/saves/save_1"))
            .and(header("range", "bytes=600-"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("X-Ferric-Save-Sha256", sha.as_str())
                    .insert_header("Content-Range", "bytes 600-999/1000")
                    .set_body_bytes(zip[600..].to_vec()),
            )
            .expect(1)
            .mount(&ranged)
            .await;
        let api = client(&ranged);
        let mut got = zip[..600].to_vec();
        let mut expected = Some(sha.clone());
        api.download_save_into(
            api.endpoint(&["saves", "save_1"]),
            1 << 20,
            &mut got,
            &mut expected,
        )
        .await
        .unwrap();
        assert_eq!(got, zip);

        // An older server ignores Range and sends everything again.
        let plain = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/client/saves/save_1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("X-Ferric-Save-Sha256", sha.as_str())
                    .set_body_bytes(zip.clone()),
            )
            .mount(&plain)
            .await;
        let api = client(&plain);
        let mut got = zip[..600].to_vec();
        let mut expected = Some(sha.clone());
        api.download_save_into(
            api.endpoint(&["saves", "save_1"]),
            1 << 20,
            &mut got,
            &mut expected,
        )
        .await
        .unwrap();
        assert_eq!(got, zip);
        assert_eq!(api.download_save("save_1", 1 << 20).await.unwrap(), zip);
        assert!(api.download_save("save_1", 100).await.is_err());
    }

    #[test]
    fn endpoints_escape_ids_and_respect_subpaths() {
        let server = normalize_server_url("http://nas/ferric").unwrap();
        let api = ApiClient::new(&server, None).unwrap();
        assert_eq!(
            api.endpoint(&["games", "a/../b"]).as_str(),
            "http://nas/ferric/api/v1/client/games/a%2F..%2Fb"
        );
    }
}
