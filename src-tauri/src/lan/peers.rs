//! The downloading side: finds PCs on the network that have the version, and
//! fetches blobs from them.
//!
//! Nothing from a peer is trusted: each blob is hashed while it arrives and
//! must match the manifest hash from the server, or it's thrown away. A peer
//! that sends a wrong blob, stalls, or drops the connection isn't asked again
//! for the rest of the download; that blob (and everything after) comes from
//! the server instead. A peer that's busy (503) or no longer has the blob
//! (404) just sends that one request to the server.
//!
//! With peers around, blobs wait for a free peer slot instead of going to the
//! server, so the download stays on the local network.

use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::{
    net::UdpSocket,
    sync::{OwnedSemaphorePermit, Semaphore},
};
use tokio_util::sync::CancellationToken;

use super::proto::{self, Key, Message};
use crate::downloads::Progress;

/// How long to wait for answers to a discovery query.
pub const DISCOVERY_WAIT: Duration = Duration::from_millis(1200);
/// Requests to one peer at once (what it serves at a time). Downloads wait
/// for a free slot rather than going to the server, to keep traffic local.
const PER_PEER: usize = super::server::MAX_UPLOADS;
/// No bytes from a peer for this long: give up on it.
const STALL: Duration = Duration::from_secs(10);

pub struct Peers {
    version_id: String,
    key: Key,
    peers: Vec<Peer>,
    next: AtomicUsize,
    http: reqwest::Client,
}

struct Peer {
    addr: SocketAddr,
    slots: Arc<Semaphore>,
    banned: AtomicBool,
}

/// Why a peer fetch didn't produce the blob.
#[derive(Debug, PartialEq)]
pub enum Miss {
    /// No peer free right now, or the peer doesn't have it: ask the server.
    Unavailable,
    /// The peer misbehaved and won't be used again.
    Banned,
    Cancelled,
}

impl Peers {
    pub fn new(version_id: &str, key: Key, addrs: Vec<SocketAddr>) -> Option<Arc<Self>> {
        if addrs.is_empty() {
            return None;
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .read_timeout(STALL)
            .http1_only()
            .build()
            .ok()?;
        Some(Arc::new(Self {
            version_id: version_id.into(),
            key,
            peers: addrs
                .into_iter()
                .map(|addr| Peer {
                    addr,
                    slots: Arc::new(Semaphore::new(PER_PEER)),
                    banned: AtomicBool::new(false),
                })
                .collect(),
            next: AtomicUsize::new(0),
            http,
        }))
    }

    /// Fetches the blob with this hash and length from a peer. Returns it
    /// only when the hash matches.
    pub async fn fetch(
        &self,
        sha256: &str,
        len: u64,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, Miss> {
        let Some((peer, _slot)) = self.pick(cancel).await? else {
            return Err(Miss::Unavailable);
        };
        let mut received = 0u64;
        let result = tokio::select! {
            r = self.get(peer.addr, sha256, len, progress, &mut received) => r,
            _ = cancel.cancelled() => Err(Miss::Cancelled),
        };
        if result.is_err() {
            progress.sub(received);
        }
        if result == Err(Miss::Banned) && !peer.banned.swap(true, Ordering::Relaxed) {
            log::warn!(
                "not using {} for {} again in this download",
                peer.addr,
                self.version_id
            );
        }
        result
    }

    /// Waits for a free slot on the next usable peer (round robin). `None`
    /// when every peer has been dropped.
    async fn pick(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<(&Peer, OwnedSemaphorePermit)>, Miss> {
        loop {
            let start = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(peer) = (0..self.peers.len())
                .map(|i| &self.peers[(start + i) % self.peers.len()])
                .find(|p| !p.banned.load(Ordering::Relaxed))
            else {
                return Ok(None);
            };
            let slot = tokio::select! {
                s = peer.slots.clone().acquire_owned() => s.expect("never closed"),
                _ = cancel.cancelled() => return Err(Miss::Cancelled),
            };
            // It may have been dropped while we waited.
            if !peer.banned.load(Ordering::Relaxed) {
                return Ok(Some((peer, slot)));
            }
        }
    }

    async fn get(
        &self,
        addr: SocketAddr,
        sha256: &str,
        len: u64,
        progress: &Progress,
        received: &mut u64,
    ) -> Result<Vec<u8>, Miss> {
        let sha256 = sha256.to_ascii_lowercase();
        let (time, nonce) = (proto::unix_now(), proto::random_hex16());
        let url = format!(
            "http://{addr}{}{}/{sha256}",
            proto::BLOB_PATH,
            self.version_id
        );
        let proof = proto::blob_proof(&self.key, &self.version_id, &sha256, time, &nonce);
        let bad = |why: String| {
            log::info!("LAN peer {addr}: {why}");
            Miss::Banned
        };
        let mut resp = self
            .http
            .get(&url)
            .header("X-Ferric-Time", time.to_string())
            .header("X-Ferric-Nonce", &nonce)
            .header("X-Ferric-Proof", proof)
            .send()
            .await
            .map_err(|e| bad(format!("request failed: {e}")))?;
        match resp.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND | StatusCode::SERVICE_UNAVAILABLE => {
                return Err(Miss::Unavailable)
            }
            s => return Err(bad(format!("answered {s}"))),
        }
        if resp.content_length().is_some_and(|n| n != len) {
            return Err(bad("wrong length".into()));
        }
        let mut buf = Vec::with_capacity(len as usize);
        let mut hasher = Sha256::new();
        loop {
            let piece = tokio::time::timeout(STALL, resp.chunk())
                .await
                .map_err(|_| bad("stalled".into()))?
                .map_err(|e| bad(format!("connection dropped: {e}")))?;
            let Some(piece) = piece else { break };
            if (buf.len() + piece.len()) as u64 > len {
                return Err(bad("sent too much".into()));
            }
            hasher.update(&piece);
            buf.extend_from_slice(&piece);
            progress.add(piece.len() as u64);
            *received += piece.len() as u64;
            // `fetch` drops this future on cancel, so the wait ends too.
            progress.limit().take(piece.len() as u64).await;
        }
        if buf.len() as u64 != len {
            return Err(bad("closed early".into()));
        }
        if hex::encode(hasher.finalize()) != sha256 {
            return Err(bad("sent data that doesn't match the manifest".into()));
        }
        Ok(buf)
    }
}

/// Asks the network who has `version_id`. Returns the peers whose answers
/// prove they have it (same server, same manifest).
pub async fn discover(
    group: &str,
    version_id: &str,
    key: &Key,
    instance: &str,
    targets: &[SocketAddr],
    wait: Duration,
) -> Vec<SocketAddr> {
    let nonce = proto::random_hex16();
    let query = Message::query(group, version_id, &nonce, instance, key).encode();
    let sock = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await {
        Ok(s) => s,
        Err(e) => {
            log::info!("LAN discovery unavailable: {e}");
            return Vec::new();
        }
    };
    let _ = sock.set_broadcast(true);
    let mut found = HashSet::new();
    let deadline = tokio::time::Instant::now() + wait;
    // Twice, in case a datagram gets lost.
    let mut resend = Some(tokio::time::Instant::now() + wait / 4);
    for t in targets {
        let _ = sock.send_to(&query, t).await;
    }
    let mut buf = [0u8; proto::MAX_MESSAGE + 1];
    loop {
        let until = resend.map_or(deadline, |r| r.min(deadline));
        match tokio::time::timeout_at(until, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                if !proto::is_local(from.ip()) {
                    continue;
                }
                let port = Message::parse(&buf[..n])
                    .filter(|m| m.group == group && m.version == version_id)
                    .and_then(|m| m.answer_port(&nonce, key));
                if let Some(port) = port {
                    found.insert(SocketAddr::new(from.ip(), port));
                }
            }
            Ok(Err(_)) => {}
            Err(_) if until < deadline => {
                resend = None;
                for t in targets {
                    let _ = sock.send_to(&query, t).await;
                }
            }
            Err(_) => break,
        }
    }
    found.into_iter().collect()
}

/// The global broadcast address, plus each local interface's own broadcast
/// address (a PC with several networks only sends the global one on one).
pub fn broadcast_targets(port: u16) -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port))];
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = iface.addr {
            if let Some(b) = v4.broadcast.filter(|_| !v4.ip.is_loopback()) {
                if proto::is_local(v4.ip.into()) {
                    let addr = SocketAddr::V4(SocketAddrV4::new(b, port));
                    if !out.contains(&addr) {
                        out.push(addr);
                    }
                }
            }
        }
    }
    out
}
