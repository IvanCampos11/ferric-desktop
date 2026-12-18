//! The sharing side: answers discovery queries and serves blobs over HTTP.
//!
//! - Only addresses on the local network (`proto::is_local`) are answered;
//!   connections from anywhere else are closed unread.
//! - A query or blob request must name the version and carry a proof made
//!   with that version's key (see `proto`). Requests for a blob that isn't in
//!   the named version's manifest get 404.
//! - Read-only: blobs are read from installed, verified versions and hashed
//!   before they're sent.
//! - At most `MAX_UPLOADS` requests at once (others get 503 and go to the
//!   server), with an optional upload speed limit.
//!
//! The HTTP side is deliberately tiny: one `GET` per connection, no
//! keep-alive, fixed headers.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::Semaphore,
};
use tokio_util::sync::CancellationToken;

use super::{
    proto::{self, Key, Message},
    share::{self, BlobIndex},
};

/// Requests served at once.
pub const MAX_UPLOADS: usize = 4;
const MAX_HEAD: usize = 8 << 10;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const PIECE: usize = 64 << 10;

/// One installed version that may be shared.
pub struct Offer {
    pub key: Key,
    pub dir: PathBuf,
    pub index: Arc<BlobIndex>,
}

/// What the server needs from the app. `None` from `group`/`offer` means
/// "don't answer" (signed out, sharing off, not installed).
pub trait Catalog: Send + Sync + 'static {
    fn group(&self) -> Option<String>;
    fn offer(&self, version_id: &str) -> Option<Offer>;
    /// Bytes per second; 0 for no limit.
    fn upload_limit(&self) -> u64;
    /// The app's own id, to ignore its own queries.
    fn instance(&self) -> &str;
}

/// Running server. Dropping it stops it.
pub struct Sharing {
    stop: CancellationToken,
    pub port: u16,
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Starts serving on `port` (0 = any free port) and, with `discovery`,
/// answering queries on that UDP port.
pub async fn start(
    catalog: Arc<dyn Catalog>,
    port: u16,
    discovery: Option<u16>,
) -> std::io::Result<Sharing> {
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
    let port = listener.local_addr()?.port();
    let stop = CancellationToken::new();
    if let Some(d) = discovery {
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, d)).await?;
        tokio::spawn(answer_loop(udp, catalog.clone(), port, stop.clone()));
    }
    tokio::spawn(accept_loop(listener, catalog, stop.clone()));
    Ok(Sharing { stop, port })
}

async fn answer_loop(
    udp: UdpSocket,
    catalog: Arc<dyn Catalog>,
    port: u16,
    stop: CancellationToken,
) {
    let mut buf = [0u8; proto::MAX_MESSAGE + 1];
    loop {
        let (n, from) = tokio::select! {
            r = udp.recv_from(&mut buf) => match r {
                Ok(r) => r,
                Err(e) => {
                    log::debug!("discovery receive failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = stop.cancelled() => return,
        };
        if !proto::is_local(from.ip()) {
            continue;
        }
        let Some(answer) = Message::parse(&buf[..n]).and_then(|q| respond(&*catalog, &q, port))
        else {
            continue;
        };
        let _ = udp.send_to(&answer.encode(), from).await;
    }
}

/// The answer to a discovery query, if this app should give one.
pub fn respond(catalog: &dyn Catalog, query: &Message, port: u16) -> Option<Message> {
    let proto::Body::Query { from, .. } = &query.body else {
        return None;
    };
    if from == catalog.instance() || catalog.group()? != query.group {
        return None;
    }
    let offer = catalog.offer(&query.version)?;
    query
        .query_valid(&offer.key)
        .then(|| Message::answer(query, port, &offer.key))
}

async fn accept_loop(listener: TcpListener, catalog: Arc<dyn Catalog>, stop: CancellationToken) {
    let slots = Arc::new(Semaphore::new(MAX_UPLOADS));
    let limiter = Arc::new(RateLimit::default());
    loop {
        let (stream, from) = tokio::select! {
            r = listener.accept() => match r {
                Ok(r) => r,
                Err(e) => {
                    log::debug!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = stop.cancelled() => return,
        };
        if !proto::is_local(from.ip()) {
            continue; // dropped: closes the connection
        }
        let (catalog, limiter, stop) = (catalog.clone(), limiter.clone(), stop.clone());
        let slot = slots.clone().try_acquire_owned().ok();
        tokio::spawn(async move {
            let result = tokio::select! {
                r = serve(stream, from, &*catalog, &limiter, slot.is_some()) => r,
                _ = stop.cancelled() => Ok(()),
            };
            drop(slot);
            if let Err(e) = result {
                log::debug!("LAN request from {from} failed: {e}");
            }
        });
    }
}

/// A parsed blob request.
#[derive(Debug, PartialEq)]
pub struct BlobRequest {
    pub version: String,
    pub sha256: String,
    pub time: u64,
    pub nonce: String,
    pub proof: String,
}

/// Parses `GET /ferric-lan/v1/{version}/{sha256}` and its proof headers.
/// Errors are the HTTP status to answer with.
pub fn parse_request(head: &str) -> Result<BlobRequest, u16> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (first.next(), first.next());
    if method != Some("GET") {
        return Err(405);
    }
    let rest = target
        .and_then(|t| t.strip_prefix(proto::BLOB_PATH))
        .ok_or(404u16)?;
    let (version, sha256) = rest.split_once('/').ok_or(404u16)?;
    if !proto::valid_version_id(version) || !proto::valid_sha256(sha256) {
        return Err(404);
    }
    let (mut time, mut nonce, mut proof) = (None, None, None);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_string();
        match name.trim().to_ascii_lowercase().as_str() {
            "x-ferric-time" => time = value.parse::<u64>().ok(),
            "x-ferric-nonce" => nonce = Some(value),
            "x-ferric-proof" => proof = Some(value),
            _ => {}
        }
    }
    match (time, nonce, proof) {
        (Some(time), Some(nonce), Some(proof)) => Ok(BlobRequest {
            version: version.into(),
            sha256: sha256.into(),
            time,
            nonce,
            proof,
        }),
        _ => Err(403),
    }
}

async fn serve(
    mut stream: TcpStream,
    from: SocketAddr,
    catalog: &dyn Catalog,
    limiter: &RateLimit,
    have_slot: bool,
) -> std::io::Result<()> {
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream)).await {
        Ok(Ok(Some(h))) => h,
        Ok(Ok(None)) => return status(&mut stream, 400).await,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(()),
    };
    if !have_slot {
        return status(&mut stream, 503).await;
    }
    let req = match parse_request(&head) {
        Ok(r) => r,
        Err(code) => return status(&mut stream, code).await,
    };
    if catalog.group().is_none() {
        return status(&mut stream, 404).await;
    }
    let Some(offer) = catalog.offer(&req.version) else {
        return status(&mut stream, 404).await;
    };
    let ok = proto::blob_proof_valid(
        &offer.key,
        &req.version,
        &req.sha256,
        req.time,
        &req.nonce,
        &req.proof,
        proto::unix_now(),
    );
    if !ok {
        log::info!("refused a LAN request from {from}: bad proof");
        return status(&mut stream, 403).await;
    }
    let Some(blob) = offer.index.get(&req.sha256).cloned() else {
        return status(&mut stream, 404).await;
    };
    let (dir, sha) = (offer.dir.clone(), req.sha256.clone());
    let data = tokio::task::spawn_blocking(move || share::read_blob(&dir, &blob, &sha))
        .await
        .map_err(std::io::Error::other)?;
    let data = match data {
        Ok(Some(d)) => d,
        Ok(None) => {
            log::info!("not sharing a blob of {}: the file changed", req.version);
            return status(&mut stream, 404).await;
        }
        Err(e) => {
            log::warn!("couldn't read a blob of {}: {e}", req.version);
            return status(&mut stream, 404).await;
        }
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        data.len()
    );
    write(&mut stream, head.as_bytes()).await?;
    for piece in data.chunks(PIECE) {
        let wait = limiter.reserve(piece.len() as u64, catalog.upload_limit());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        write(&mut stream, piece).await?;
    }
    stream.shutdown().await
}

async fn write(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(data))
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
}

/// Reads up to the blank line ending the request head. `None` if it's too
/// long or not text.
async fn read_head(stream: &mut TcpStream) -> std::io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(1024);
    let mut piece = [0u8; 1024];
    loop {
        let n = stream.read(&mut piece).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&piece[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.truncate(end);
            return Ok(String::from_utf8(buf).ok());
        }
        if buf.len() > MAX_HEAD {
            return Ok(None);
        }
    }
}

async fn status(stream: &mut TcpStream, code: u16) -> std::io::Result<()> {
    let reason = match code {
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Service Unavailable",
    };
    let msg = format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    write(stream, msg.as_bytes()).await?;
    stream.shutdown().await
}

/// Shared upload budget: each piece reserves its send time.
#[derive(Default)]
pub struct RateLimit {
    next: Mutex<Option<Instant>>,
}

impl RateLimit {
    /// How long to wait before sending `bytes` at `per_sec` (0 = no limit).
    pub fn reserve(&self, bytes: u64, per_sec: u64) -> Duration {
        if per_sec == 0 {
            return Duration::ZERO;
        }
        let now = Instant::now();
        let mut next = self.next.lock();
        let start = next.filter(|t| *t > now).unwrap_or(now);
        *next = Some(start + Duration::from_secs_f64(bytes as f64 / per_sec as f64));
        start - now
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests() {
        let sha = "a".repeat(64);
        let head = format!(
            "GET /ferric-lan/v1/v1/{sha} HTTP/1.1\r\nHost: x\r\nX-Ferric-Time: 12\r\nx-ferric-nonce: n\r\nX-Ferric-Proof: p"
        );
        assert_eq!(
            parse_request(&head),
            Ok(BlobRequest {
                version: "v1".into(),
                sha256: sha.clone(),
                time: 12,
                nonce: "n".into(),
                proof: "p".into()
            })
        );
        assert_eq!(parse_request(&head.replacen("GET", "PUT", 1)), Err(405));
        assert_eq!(
            parse_request(&format!("GET /ferric-lan/v1/{sha} HTTP/1.1")),
            Err(404)
        );
        assert_eq!(
            parse_request(&format!("GET /ferric-lan/v1/../{sha} HTTP/1.1")),
            Err(404)
        );
        assert_eq!(
            parse_request(&format!(
                "GET /ferric-lan/v1/v1/{} HTTP/1.1",
                "A".repeat(64)
            )),
            Err(404),
            "hashes are lowercase"
        );
        assert_eq!(
            parse_request(&format!(
                "GET /ferric-lan/v1/v1/{sha} HTTP/1.1\r\nX-Ferric-Time: 1"
            )),
            Err(403),
            "no proof"
        );
    }

    #[test]
    fn rate_limit_spaces_out_sends() {
        let r = RateLimit::default();
        assert_eq!(r.reserve(1000, 0), Duration::ZERO);
        assert_eq!(r.reserve(1000, 1000), Duration::ZERO);
        let wait = r.reserve(1000, 1000);
        assert!(wait > Duration::from_millis(900), "{wait:?}");
    }
}
