//! One error type for the whole app. It serializes to `{ kind, message }` so the
//! frontend can branch on `kind` (e.g. `unauthorized` → show the pairing screen).

use serde::ser::SerializeStruct;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Not signed in")]
    NotSignedIn,

    #[error("This device was signed out by the server. Please pair it again.")]
    Unauthorized,

    /// A structured error response from the server.
    #[error("{message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },

    #[error("Could not reach the server: {0}")]
    Network(#[from] reqwest::Error),

    /// A network hiccup that is worth retrying (e.g. a truncated body).
    #[error("Connection interrupted: {0}")]
    Transient(String),

    /// The files on the server no longer match the manifest (409, or a chunk
    /// hash mismatch that survived a retry).
    #[error("The game files changed on the server. Try again in a few minutes.")]
    ManifestChanged,

    #[error("Cancelled")]
    Cancelled,

    /// Bad input or an operation that isn't allowed right now. The message is
    /// shown to the user as-is.
    #[error("{0}")]
    Invalid(String),

    #[error("Disk error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Keychain error: {0}")]
    Keyring(#[from] keyring::Error),

    #[error("{0}")]
    Internal(String),
}

impl Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    /// True when the server answered with this error code (e.g. `not_found`).
    pub fn is_api(&self, code: &str) -> bool {
        matches!(self, Self::Api { code: c, .. } if c == code)
    }

    /// Errors worth retrying with backoff.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network(_) | Self::Transient(_) => true,
            Self::Api { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    /// True when the server simply couldn't be reached (so we can work offline).
    pub fn is_offline(&self) -> bool {
        match self {
            Self::Network(e) => e.is_connect() || e.is_timeout() || e.is_request(),
            Self::Api { status, .. } => *status >= 500,
            _ => false,
        }
    }

    fn kind(&self) -> &str {
        match self {
            Self::NotSignedIn => "not_signed_in",
            Self::Unauthorized => "unauthorized",
            Self::Api { code, .. } => code,
            Self::Network(_) | Self::Transient(_) => "network",
            Self::ManifestChanged => "manifest_changed",
            Self::Cancelled => "cancelled",
            Self::Invalid(_) => "invalid",
            Self::Io(_) => "io",
            Self::Keyring(_) => "keyring",
            Self::Internal(_) => "internal",
        }
    }
}

impl serde::Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("Error", 2)?;
        st.serialize_field("kind", self.kind())?;
        st.serialize_field("message", &self.to_string())?;
        st.end()
    }
}

impl From<tauri::Error> for Error {
    fn from(e: tauri::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Internal(format!("invalid data: {e}"))
    }
}

impl From<tokio::task::JoinError> for Error {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::Internal(format!("background task failed: {e}"))
    }
}
