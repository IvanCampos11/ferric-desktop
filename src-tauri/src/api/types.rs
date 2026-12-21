//! Wire types for the Ferric client API (v1). These are also sent to the
//! frontend and stored on disk, so they derive both `Serialize` and
//! `Deserialize`. Secrets (`PairPoll::Approved::token`) are never serialized.

use serde::{Deserialize, Deserializer, Serialize};

/// Treats an explicit `null` like a missing field.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Game {
    pub id: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub developers: Option<String>,
    #[serde(default)]
    pub publishers: Option<String>,
    #[serde(default)]
    pub genres: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub steam_app_id: Option<u64>,
    /// Console games: the console's title / game / disc ID (finds emulator saves).
    #[serde(default)]
    pub title_id: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub banner_url: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub save_locations: Vec<SaveLocation>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// The signed-in user's playtime (zeros and `null` if never played).
    #[serde(default)]
    pub playtime: Option<Playtime>,
    /// Newest first.
    #[serde(default, deserialize_with = "null_default")]
    pub versions: Vec<Version>,
}

impl Game {
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .or(self.slug.as_deref())
            .unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SaveLocation {
    pub platform: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Version {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub platform: String,
    pub channel: String,
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub launch_command: Option<String>,
    #[serde(default)]
    pub setup_command: Option<String>,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub created_at: Option<String>,
}

impl Version {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// `/library` is documented as a list of games; accept a `{ "games": [...] }`
/// wrapper too so a server-side tweak doesn't break old clients.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum LibraryResponse {
    List(Vec<Game>),
    Wrapped { games: Vec<Game> },
}

impl LibraryResponse {
    pub fn into_games(self) -> Vec<Game> {
        match self {
            Self::List(g) | Self::Wrapped { games: g } => g,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum GameResponse {
    Bare(Game),
    Wrapped { game: Game },
}

impl GameResponse {
    pub fn into_game(self) -> Game {
        match self {
            Self::Bare(g) | Self::Wrapped { game: g } => g,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestResponse {
    pub manifest: Manifest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// 1 (no packs) or 2 (small files in packs).
    pub format: u32,
    pub chunk_size: u64,
    /// Computed by the server; uploads may send any value.
    #[serde(default)]
    pub total_size: u64,
    pub files: Vec<ManifestFile>,
    #[serde(default, deserialize_with = "null_default")]
    pub packs: Vec<Pack>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub executable: bool,
    /// SHA-256 hex of each chunk. Empty for packed and empty files.
    #[serde(default, deserialize_with = "null_default")]
    pub chunks: Vec<String>,
    /// Set for small files delivered inside a pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackRef>,
}

/// Where a packed file sits: which pack, at what offset, and its own hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackRef {
    pub index: usize,
    pub offset: u64,
    pub sha256: String,
}

/// Several small files' contents, concatenated in `files` order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pack {
    pub size: u64,
    pub sha256: String,
    /// Indexes into the manifest's `files`, in byte order.
    pub files: Vec<usize>,
}

impl ManifestFile {
    /// Files are tracked in "pieces": one per chunk, or a single piece covering
    /// a whole packed file. Resume, verify and the journal all work on pieces.
    pub fn piece_count(&self) -> usize {
        if self.pack.is_some() {
            1
        } else {
            self.chunks.len()
        }
    }

    /// The expected SHA-256 of piece `i`.
    pub fn piece_hash(&self, i: usize) -> Option<&str> {
        match &self.pack {
            Some(p) => (i == 0).then_some(p.sha256.as_str()),
            None => self.chunks.get(i).map(String::as_str),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Delta {
    pub chunk_size: u64,
    #[serde(default)]
    pub files: Vec<DeltaFile>,
    /// Packs to download whole (format 2).
    #[serde(default, deserialize_with = "null_default")]
    pub packs: Vec<usize>,
    #[serde(default)]
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeltaFile {
    /// Position in the *new* manifest's `files`.
    pub index: usize,
    pub path: String,
    #[serde(default)]
    pub chunks: Vec<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PairStart {
    pub user_code: String,
    pub poll_token: String,
    pub verification_url: String,
    #[serde(default)]
    pub verification_url_complete: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub poll_interval_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum PairPoll {
    Pending,
    Approved { token: String },
}

/// `/me`. The shape of `client` and `user` isn't pinned down by the docs, so
/// every field is optional and unknown fields are ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Me {
    pub client: Option<ClientInfo>,
    pub user: Option<UserInfo>,
    #[serde(default)]
    pub server: Option<ServerInfo>,
}

/// Server features this client can use.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerInfo {
    pub version: Option<String>,
    /// Sent by servers from 0.2.0 on, like `GET /info`.
    pub api_version: Option<u32>,
    pub capabilities: Option<Vec<String>>,
    pub cloud_saves: bool,
    /// Largest cloud save zip the server accepts (0 = not stated).
    pub max_save_snapshot_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Playtime {
    pub total_seconds: u64,
    pub sessions: u64,
    pub last_played_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientInfo {
    pub id: Option<String>,
    pub name: Option<String>,
    pub platform: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UserInfo {
    pub id: Option<String>,
    pub username: Option<String>,
    pub display_name: Option<String>,
    /// Admins can upload game versions from this computer.
    pub is_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaytimeReport {
    pub game_id: String,
    pub started_at: String,
    pub duration_seconds: u64,
    /// Makes retries safe: the server ignores a session it already has.
    /// Reports queued by older versions get one when loaded.
    #[serde(default = "new_session_id")]
    pub session_id: String,
}

pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---- Cloud saves ----

/// One uploaded zip of a player's saves for a game.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSnapshot {
    pub id: String,
    #[serde(default)]
    pub game_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavesInfo {
    /// The newest snapshot: "the cloud version".
    #[serde(default)]
    pub cloud: Option<SaveSnapshot>,
    #[serde(default, deserialize_with = "null_default")]
    pub snapshots: Vec<SaveSnapshot>,
    #[serde(default)]
    pub max_snapshot_bytes: u64,
    #[serde(default)]
    pub keep: u32,
}

/// A cloud save upload sent in pieces (`save_chunks`): where it stands.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct SaveUpload {
    pub id: String,
    pub size: u64,
    pub sha256: String,
    /// Bytes the server has; the next piece starts here.
    pub received: u64,
    /// Largest piece the server takes (0 = not stated).
    pub chunk_size: u64,
    pub expires_at: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ApiErrorBody {
    pub error: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_tolerates_nulls() {
        let g: Game = serde_json::from_str(
            r#"{"id":"game_1","title":null,"save_locations":null,"versions":null}"#,
        )
        .unwrap();
        assert_eq!(g.display_title(), "game_1");
        assert!(g.save_locations.is_empty() && g.versions.is_empty());
    }

    #[test]
    fn library_accepts_both_shapes() {
        let a: LibraryResponse = serde_json::from_str(r#"[{"id":"a"}]"#).unwrap();
        let b: LibraryResponse = serde_json::from_str(r#"{"games":[{"id":"a"}]}"#).unwrap();
        assert_eq!(a.into_games().len(), 1);
        assert_eq!(b.into_games().len(), 1);
    }

    #[test]
    fn pair_poll_statuses() {
        assert!(matches!(
            serde_json::from_str::<PairPoll>(r#"{"status":"pending"}"#).unwrap(),
            PairPoll::Pending
        ));
        let p: PairPoll =
            serde_json::from_str(r#"{"status":"approved","client_id":"cli_1","token":"t"}"#)
                .unwrap();
        assert!(matches!(p, PairPoll::Approved { token } if token == "t"));
    }
}

// ---- Uploads (admins only) ----

/// `GET /uploads/targets`: where a new version can go.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadTargets {
    /// How the server cuts files into chunks and packs. Uploads must build
    /// their manifest with it so identical files deduplicate.
    pub layout: UploadLayout,
    #[serde(default, deserialize_with = "null_default")]
    pub libraries: Vec<UploadLibrary>,
    #[serde(default, deserialize_with = "null_default")]
    pub games: Vec<UploadTargetGame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadLayout {
    pub chunk_size: u64,
    /// Non-empty files smaller than this are packed (0 disables packing).
    pub pack_threshold: u64,
    pub pack_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadLibrary {
    pub id: String,
    /// Where its files live, e.g. `local` or an S3 bucket's name.
    #[serde(default)]
    pub storage: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadTargetGame {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub library_id: Option<String>,
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub archived: bool,
    /// Existing version (folder) names.
    #[serde(default, deserialize_with = "null_default")]
    pub versions: Vec<String>,
}

/// `POST /uploads` body.
#[derive(Debug, Clone, Serialize)]
pub struct StartUpload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_game: Option<NewGame>,
    pub version: UploadVersion,
    /// Only sent when set: older servers reject unknown fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_id: Option<String>,
    pub manifest: Manifest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewGame {
    pub folder: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadVersion {
    pub name: String,
    pub platform: String,
    pub launch: String,
    pub setup: Option<String>,
    pub channel: String,
    pub make_current: bool,
}

/// An upload as the server sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadInfo {
    pub id: String,
    #[serde(default)]
    pub game_id: Option<String>,
    #[serde(default)]
    pub library_id: Option<String>,
    #[serde(default)]
    pub game_folder: Option<String>,
    #[serde(default)]
    pub version_name: Option<String>,
    #[serde(default)]
    pub storage: Option<String>,
    #[serde(default)]
    pub total_size: u64,
    #[serde(default)]
    pub file_count: u64,
    #[serde(default)]
    pub blob_count: u64,
    /// Chunks and packs the server doesn't have yet, by SHA-256.
    #[serde(default, deserialize_with = "null_default")]
    pub missing: Vec<MissingBlob>,
    #[serde(default)]
    pub missing_bytes: u64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingBlob {
    pub hash: String,
    pub size: u64,
}

/// `GET /uploads` may be a bare list or wrapped.
#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum UploadList {
    List(Vec<UploadInfo>),
    Wrapped { uploads: Vec<UploadInfo> },
}

impl UploadList {
    pub fn into_uploads(self) -> Vec<UploadInfo> {
        match self {
            Self::List(u) | Self::Wrapped { uploads: u } => u,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadFinished {
    pub game_id: String,
    pub version_id: String,
}
