//! What Ferric clients on one network say to each other, and how they prove
//! they're allowed to.
//!
//! There's no shared account secret between two clients, so each version
//! gets its own key, derived from things a client only has after signing in
//! to the server and fetching that version's manifest:
//!
//! ```text
//! key = SHA-256("ferric-lan-v1" | server URL | version id | manifest digest)
//! ```
//!
//! The key is never sent. Queries, answers and blob requests carry an
//! HMAC-SHA256 made with it, so a peer only answers (and only serves) clients
//! that know the exact version, and a client only trusts answers from peers
//! that have it. Every blob is still checked against the manifest hash.

use std::net::IpAddr;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::api::Manifest;

/// UDP port for discovery broadcasts. Fixed so peers can find each other.
pub const DISCOVERY_PORT: u16 = 47652;
const MAGIC: &str = "ferric-lan";
const PROTOCOL: u32 = 1;
/// Bigger datagrams aren't ours.
pub const MAX_MESSAGE: usize = 1024;
/// Allowed clock difference between two PCs for blob requests.
pub const MAX_CLOCK_SKEW_SECS: u64 = 300;
/// Path prefix of blob requests: `/ferric-lan/v1/{version id}/{sha256}`.
pub const BLOB_PATH: &str = "/ferric-lan/v1/";

#[derive(Clone, PartialEq, Eq)]
pub struct Key([u8; 32]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    pub fn derive(server_url: &str, version_id: &str, manifest: &Manifest) -> Self {
        let mut h = Sha256::new();
        for part in [
            "ferric-lan-v1",
            server_url,
            version_id,
            &manifest_digest(manifest),
        ] {
            h.update((part.len() as u64).to_le_bytes());
            h.update(part.as_bytes());
        }
        Self(h.finalize().into())
    }

    fn mac(&self, parts: &[&str]) -> Hmac<Sha256> {
        let mut m = Hmac::<Sha256>::new_from_slice(&self.0).expect("any key length works");
        for p in parts {
            m.update(&(p.len() as u64).to_le_bytes());
            m.update(p.as_bytes());
        }
        m
    }

    pub fn sign(&self, parts: &[&str]) -> String {
        hex::encode(self.mac(parts).finalize().into_bytes())
    }

    /// Constant-time check of a hex proof.
    pub fn verify(&self, parts: &[&str], proof: &str) -> bool {
        let Ok(bytes) = hex::decode(proof) else {
            return false;
        };
        self.mac(parts).verify_slice(&bytes).is_ok()
    }
}

/// A digest of everything in the manifest that decides the files' bytes.
/// Computed field by field so it doesn't depend on JSON formatting.
pub fn manifest_digest(m: &Manifest) -> String {
    let mut h = Sha256::new();
    let mut put = |s: &str| {
        h.update((s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    };
    put(&m.format.to_string());
    put(&m.chunk_size.to_string());
    for f in &m.files {
        put(&f.path);
        put(&f.size.to_string());
        put(if f.executable { "x" } else { "-" });
        for c in &f.chunks {
            put(c);
        }
        if let Some(p) = &f.pack {
            put(&format!("{}@{}:{}", p.index, p.offset, p.sha256));
        }
    }
    for p in &m.packs {
        put(&format!("pack {} {}", p.size, p.sha256));
        for i in &p.files {
            put(&i.to_string());
        }
    }
    hex::encode(h.finalize())
}

/// Server URLs are hashed into a group id so a query only reaches clients of
/// the same server (and doesn't print the URL on the network).
pub fn group(server_url: &str) -> String {
    hex::encode(&Sha256::digest(format!("ferric-lan-group\n{server_url}"))[..16])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Body {
    /// "Who has this version?" Broadcast by a client about to download.
    Query {
        /// Random id of the asking app, so it ignores its own query.
        from: String,
        /// HMAC of `query | from | nonce`.
        proof: String,
    },
    /// "I do; fetch from this port." Sent back to the asker only.
    Answer {
        port: u16,
        /// HMAC of `answer | nonce | port`.
        proof: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub m: String,
    pub p: u32,
    pub group: String,
    pub version: String,
    pub nonce: String,
    #[serde(flatten)]
    pub body: Body,
}

impl Message {
    pub fn query(group: &str, version: &str, nonce: &str, from: &str, key: &Key) -> Self {
        Self::new(
            group,
            version,
            nonce,
            Body::Query {
                from: from.into(),
                proof: key.sign(&["query", from, nonce]),
            },
        )
    }

    pub fn answer(query: &Message, port: u16, key: &Key) -> Self {
        Self::new(
            &query.group,
            &query.version,
            &query.nonce,
            Body::Answer {
                port,
                proof: key.sign(&["answer", &query.nonce, &port.to_string()]),
            },
        )
    }

    fn new(group: &str, version: &str, nonce: &str, body: Body) -> Self {
        Self {
            m: MAGIC.into(),
            p: PROTOCOL,
            group: group.into(),
            version: version.into(),
            nonce: nonce.into(),
            body,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("plain data")
    }

    /// Parses a datagram. Anything malformed, foreign or oversized is `None`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() > MAX_MESSAGE {
            return None;
        }
        let msg: Self = serde_json::from_slice(data).ok()?;
        let hex_ok =
            |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
        let body_ok = match &msg.body {
            Body::Query { from, proof } => hex_ok(from, 32) && hex_ok(proof, 64),
            Body::Answer { port, proof } => *port != 0 && hex_ok(proof, 64),
        };
        (msg.m == MAGIC
            && msg.p == PROTOCOL
            && hex_ok(&msg.group, 32)
            && hex_ok(&msg.nonce, 32)
            && valid_version_id(&msg.version)
            && body_ok)
            .then_some(msg)
    }

    /// Whether a query was made with `key`.
    pub fn query_valid(&self, key: &Key) -> bool {
        match &self.body {
            Body::Query { from, proof } => key.verify(&["query", from, &self.nonce], proof),
            Body::Answer { .. } => false,
        }
    }

    /// Whether this answers `nonce` and was made with `key`. Returns the port.
    pub fn answer_port(&self, nonce: &str, key: &Key) -> Option<u16> {
        match &self.body {
            Body::Answer { port, proof }
                if self.nonce == nonce
                    && key.verify(&["answer", nonce, &port.to_string()], proof) =>
            {
                Some(*port)
            }
            _ => None,
        }
    }
}

/// Version ids go into URLs and messages as they are, so only plain ones
/// take part. Others still download from the server.
pub fn valid_version_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && id != "."
        && id != ".."
}

pub fn valid_sha256(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Proof for `GET {BLOB_PATH}{version}/{sha256}`.
pub fn blob_proof(key: &Key, version: &str, sha256: &str, time: u64, nonce: &str) -> String {
    key.sign(&["get", version, sha256, &time.to_string(), nonce])
}

pub fn blob_proof_valid(
    key: &Key,
    version: &str,
    sha256: &str,
    time: u64,
    nonce: &str,
    proof: &str,
    now: u64,
) -> bool {
    now.abs_diff(time) <= MAX_CLOCK_SKEW_SECS
        && key.verify(&["get", version, sha256, &time.to_string(), nonce], proof)
}

pub fn random_hex16() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Addresses that count as "this network": private, link-local and loopback.
/// Everything else is ignored, so a PC with a public address doesn't share
/// with the internet.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_local(IpAddr::V4(v4)),
            None => {
                let seg = v6.segments()[0];
                v6.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(hash: &str) -> Manifest {
        serde_json::from_value(serde_json::json!({
            "format": 1, "chunk_size": 4,
            "files": [{ "path": "a", "size": 3, "chunks": [hash] }],
        }))
        .unwrap()
    }

    fn key() -> Key {
        Key::derive("https://games.example/", "v1", &manifest(&"a".repeat(64)))
    }

    #[test]
    fn key_depends_on_server_version_and_manifest() {
        let m = manifest(&"a".repeat(64));
        assert_eq!(key(), Key::derive("https://games.example/", "v1", &m));
        assert_ne!(key(), Key::derive("https://other.example/", "v1", &m));
        assert_ne!(key(), Key::derive("https://games.example/", "v2", &m));
        assert_ne!(
            key(),
            Key::derive("https://games.example/", "v1", &manifest(&"b".repeat(64)))
        );
    }

    #[test]
    fn query_round_trip() {
        let (g, nonce, from) = (
            group("https://games.example/"),
            random_hex16(),
            random_hex16(),
        );
        let q = Message::query(&g, "v1", &nonce, &from, &key());
        let parsed = Message::parse(&q.encode()).unwrap();
        assert_eq!(parsed, q);
        assert!(parsed.query_valid(&key()));
        let other = Key::derive("https://games.example/", "v2", &manifest(&"a".repeat(64)));
        assert!(!parsed.query_valid(&other), "wrong version key");

        let a = Message::answer(&parsed, 40000, &key());
        let a = Message::parse(&a.encode()).unwrap();
        assert_eq!(a.answer_port(&nonce, &key()), Some(40000));
        assert_eq!(a.answer_port(&random_hex16(), &key()), None, "other nonce");
        assert_eq!(a.answer_port(&nonce, &other), None, "wrong key");
        assert!(!a.query_valid(&key()), "an answer isn't a query");
    }

    #[test]
    fn tampered_messages_fail() {
        let nonce = random_hex16();
        let q = Message::query(&group("s"), "v1", &nonce, &random_hex16(), &key());
        let mut moved = q.clone();
        moved.nonce = random_hex16();
        assert!(!moved.query_valid(&key()));

        let mut a = Message::answer(&q, 40000, &key());
        if let Body::Answer { port, .. } = &mut a.body {
            *port = 40001;
        }
        assert_eq!(a.answer_port(&nonce, &key()), None, "port changed");
    }

    #[test]
    fn rejects_malformed_messages() {
        let good = Message::query(&group("s"), "v1", &random_hex16(), &random_hex16(), &key());
        let mutate = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut v = serde_json::to_value(&good).unwrap();
            f(&mut v);
            Message::parse(&serde_json::to_vec(&v).unwrap())
        };
        assert!(mutate(&|_| {}).is_some());
        assert!(mutate(&|v| v["m"] = "other".into()).is_none(), "magic");
        assert!(mutate(&|v| v["p"] = 2.into()).is_none(), "protocol");
        assert!(
            mutate(&|v| v["version"] = "../x".into()).is_none(),
            "version id"
        );
        assert!(
            mutate(&|v| v["version"] = "".into()).is_none(),
            "empty version"
        );
        assert!(mutate(&|v| v["nonce"] = "zz".into()).is_none(), "nonce");
        assert!(
            mutate(&|v| v["group"] = "x".repeat(32).into()).is_none(),
            "group"
        );
        assert!(mutate(&|v| v["t"] = "ping".into()).is_none(), "type");
        assert!(mutate(&|v| v["proof"] = "a".into()).is_none(), "proof");
        assert!(Message::parse(b"not json").is_none());
        assert!(
            Message::parse(&[b' '; MAX_MESSAGE + 1]).is_none(),
            "too big"
        );
        let mut answer = Message::answer(&good, 1, &key());
        if let Body::Answer { port, .. } = &mut answer.body {
            *port = 0;
        }
        assert!(Message::parse(&answer.encode()).is_none(), "port 0");
    }

    #[test]
    fn blob_proofs() {
        let (k, sha, nonce) = (key(), "c".repeat(64), random_hex16());
        let p = blob_proof(&k, "v1", &sha, 1000, &nonce);
        assert!(blob_proof_valid(&k, "v1", &sha, 1000, &nonce, &p, 1100));
        assert!(
            !blob_proof_valid(&k, "v1", &sha, 1000, &nonce, &p, 2000),
            "too old"
        );
        assert!(
            !blob_proof_valid(&k, "v2", &sha, 1000, &nonce, &p, 1000),
            "other version"
        );
        assert!(
            !blob_proof_valid(&k, "v1", &"d".repeat(64), 1000, &nonce, &p, 1000),
            "other blob"
        );
        assert!(
            !blob_proof_valid(&k, "v1", &sha, 1000, &nonce, "zz", 1000),
            "garbage"
        );
    }

    #[test]
    fn local_addresses() {
        for ip in [
            "192.168.1.4",
            "10.0.0.2",
            "172.20.0.1",
            "169.254.3.3",
            "127.0.0.1",
            "fe80::1",
            "fd00::5",
            "::ffff:192.168.0.2",
        ] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "100.64.0.1", "2001:db8::1", "::ffff:1.1.1.1"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn version_ids() {
        assert!(valid_version_id("01HF-abc_1.2"));
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a b",
            "a%2f",
            "x".repeat(129).as_str(),
        ] {
            assert!(!valid_version_id(bad), "{bad:?}");
        }
    }
}
