//! Can this app and the server work together, and what does the server offer?
//!
//! Ferric servers from 0.2.0 on answer `GET /api/v1/client/info` (no token)
//! with an `api_version`, the oldest client they still support and a list of
//! capabilities; `/me` repeats `api_version` and `capabilities`. Older servers
//! answer `404`: they speak API version 1 and offer everything this app knew
//! about at the time, with cloud saves taken from `/me`.
//!
//! The check only advises. Installed games keep working whatever it says, so
//! a mismatch never locks anyone out of their library.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use super::ServerInfo;

/// Client API versions this app speaks.
pub const SUPPORTED_API_VERSIONS: RangeInclusive<u32> = 1..=1;

/// Capability names from the server. Unknown names are kept but ignored.
pub mod cap {
    pub const LIBRARY: &str = "library";
    pub const DELTA_UPDATES: &str = "delta_updates";
    pub const PACKS: &str = "packs";
    pub const PLAYTIME: &str = "playtime";
    pub const UPLOADS: &str = "uploads";
    pub const CLOUD_SAVES: &str = "cloud_saves";
    /// Cloud save snapshots uploaded in resumable pieces, and `Range` on
    /// snapshot downloads.
    pub const SAVE_CHUNKS: &str = "save_chunks";
    /// `POST /reports`: problem reports (see `crate::problems`).
    pub const PROBLEM_REPORTS: &str = "problem_reports";
    /// `/collections`: favourites and collections (see `crate::collections`).
    pub const COLLECTIONS: &str = "collections";
}

/// What servers without `/info` offer (cloud saves come from `/me`).
const LEGACY_CAPABILITIES: [&str; 5] = [
    cap::LIBRARY,
    cap::DELTA_UPDATES,
    cap::PACKS,
    cap::PLAYTIME,
    cap::UPLOADS,
];

/// `GET /info`. Every field is optional so a half-filled answer still parses.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ServerInfoResponse {
    /// `"ferric"` on a Ferric server.
    pub server: Option<String>,
    pub version: Option<String>,
    pub api_version: Option<u32>,
    pub min_client_version: Option<String>,
    pub capabilities: Option<Vec<String>>,
}

impl ServerInfoResponse {
    /// False only when the server says it is something else.
    pub fn is_ferric(&self) -> bool {
        self.server.as_deref().is_none_or(|s| s == "ferric")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatStatus {
    Ok,
    /// This app is too old for the server: update Ferric Desktop.
    UpdateApp,
    /// The server is too old for this app: the admin should update Ferric.
    UpdateServer,
}

/// Sent to the frontend as `session.compat`.
#[derive(Debug, Clone, Serialize)]
pub struct Compat {
    pub status: CompatStatus,
    /// What to tell the user when `status` isn't `ok`.
    pub message: Option<String>,
    pub api_version: u32,
    pub capabilities: Vec<String>,
    /// The server announced no capabilities; they were assumed.
    pub legacy: bool,
}

impl Compat {
    /// From `/info` (`None` when the server answered `404`) and `/me`'s
    /// `server` object, for a client at `client_version`.
    pub fn evaluate(
        info: Option<&ServerInfoResponse>,
        me: Option<&ServerInfo>,
        client_version: &str,
    ) -> Compat {
        let api_version = info
            .and_then(|i| i.api_version)
            .or_else(|| me.and_then(|m| m.api_version))
            .unwrap_or(1);
        let announced = info
            .and_then(|i| i.capabilities.clone())
            .or_else(|| me.and_then(|m| m.capabilities.clone()));
        let legacy = announced.is_none();
        let capabilities = announced.unwrap_or_else(|| {
            let mut list: Vec<String> = LEGACY_CAPABILITIES.map(String::from).into();
            if me.is_some_and(|m| m.cloud_saves) {
                list.push(cap::CLOUD_SAVES.into());
            }
            list
        });
        let min_client = info.and_then(|i| i.min_client_version.as_deref());

        let (status, message) = if api_version > *SUPPORTED_API_VERSIONS.end() {
            (
                CompatStatus::UpdateApp,
                Some(format!(
                    "This server uses a newer Ferric protocol (version {api_version}) than this \
                     app understands. Update Ferric Desktop to keep downloading games."
                )),
            )
        } else if api_version < *SUPPORTED_API_VERSIONS.start() {
            (
                CompatStatus::UpdateServer,
                Some(
                    "This server runs an old version of Ferric that this app no longer \
                     supports. Ask the server admin to update it."
                        .into(),
                ),
            )
        } else if let Some(min) = min_client.filter(|min| version_lt(client_version, min)) {
            (
                CompatStatus::UpdateApp,
                Some(format!(
                    "This server needs Ferric Desktop {min} or newer (you have \
                     {client_version}). Update the app to keep downloading games."
                )),
            )
        } else {
            (CompatStatus::Ok, None)
        };

        Compat {
            status,
            message,
            api_version,
            capabilities,
            legacy,
        }
    }

    pub fn has(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }
}

/// `a < b` for `major.minor.patch` versions. Pre-release suffixes are ignored
/// (an rc of the required release is good enough) and anything unparseable
/// counts as "not lower", so a malformed answer never blocks the user.
fn version_lt(a: &str, b: &str) -> bool {
    match (parse_core(a), parse_core(b)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

fn parse_core(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(api: u32, min: &str, caps: &[&str]) -> ServerInfoResponse {
        ServerInfoResponse {
            server: Some("ferric".into()),
            version: Some("0.2.0".into()),
            api_version: Some(api),
            min_client_version: Some(min.into()),
            capabilities: Some(caps.iter().map(|c| c.to_string()).collect()),
        }
    }

    #[test]
    fn compatible_server_uses_announced_capabilities() {
        let i = info(1, "0.1.0", &[cap::LIBRARY, "something_new"]);
        let c = Compat::evaluate(Some(&i), None, "0.4.0");
        assert_eq!(c.status, CompatStatus::Ok);
        assert!(c.message.is_none());
        assert!(!c.legacy);
        assert!(c.has(cap::LIBRARY));
        assert!(!c.has(cap::CLOUD_SAVES));
        assert!(c.has("something_new"));
    }

    #[test]
    fn old_server_without_info_gets_legacy_capabilities() {
        let me = ServerInfo {
            cloud_saves: true,
            ..Default::default()
        };
        let c = Compat::evaluate(None, Some(&me), "0.4.0");
        assert_eq!(c.status, CompatStatus::Ok);
        assert!(c.legacy);
        assert_eq!(c.api_version, 1);
        assert!(c.has(cap::DELTA_UPDATES) && c.has(cap::CLOUD_SAVES));

        let c = Compat::evaluate(None, Some(&ServerInfo::default()), "0.4.0");
        assert!(!c.has(cap::CLOUD_SAVES));
        assert!(Compat::evaluate(None, None, "0.4.0").has(cap::LIBRARY));
    }

    #[test]
    fn capabilities_from_me_when_info_is_unavailable() {
        let me = ServerInfo {
            api_version: Some(1),
            capabilities: Some(vec![cap::LIBRARY.into()]),
            cloud_saves: true,
            ..Default::default()
        };
        let c = Compat::evaluate(None, Some(&me), "0.4.0");
        assert!(!c.legacy);
        // The announced list wins over the old `cloud_saves` flag.
        assert!(!c.has(cap::CLOUD_SAVES));
    }

    #[test]
    fn newer_api_asks_to_update_the_app() {
        let c = Compat::evaluate(Some(&info(2, "0.1.0", &[])), None, "0.4.0");
        assert_eq!(c.status, CompatStatus::UpdateApp);
        assert!(c.message.unwrap().contains("version 2"));
    }

    #[test]
    fn older_api_asks_to_update_the_server() {
        let c = Compat::evaluate(Some(&info(0, "0.1.0", &[])), None, "0.4.0");
        assert_eq!(c.status, CompatStatus::UpdateServer);
    }

    #[test]
    fn min_client_version_is_enforced() {
        let i = info(1, "0.5.0", &[]);
        let c = Compat::evaluate(Some(&i), None, "0.4.2");
        assert_eq!(c.status, CompatStatus::UpdateApp);
        assert!(c.message.unwrap().contains("0.5.0"));
        assert_eq!(
            Compat::evaluate(Some(&i), None, "0.5.0").status,
            CompatStatus::Ok
        );
        // A release candidate of the required version is accepted.
        assert_eq!(
            Compat::evaluate(Some(&i), None, "0.5.0-rc.1").status,
            CompatStatus::Ok
        );
    }

    #[test]
    fn version_comparison() {
        assert!(version_lt("0.4.0", "0.10.0"));
        assert!(version_lt("0.9.9", "1.0.0"));
        assert!(!version_lt("1.0.0", "1.0.0"));
        assert!(!version_lt("1.2.0", "1.1.9"));
        assert!(!version_lt("garbage", "1.0.0"));
        assert!(!version_lt("0.1.0", "1.0"));
        assert_eq!(parse_core("v1.2.3+build"), Some((1, 2, 3)));
    }

    #[test]
    fn info_parses_partial_and_foreign_answers() {
        let i: ServerInfoResponse = serde_json::from_str(r#"{"api_version":1}"#).unwrap();
        assert!(i.is_ferric());
        assert!(i.capabilities.is_none());
        let i: ServerInfoResponse = serde_json::from_str(r#"{"server":"other"}"#).unwrap();
        assert!(!i.is_ferric());
    }
}
