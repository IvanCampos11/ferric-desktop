//! Device pairing: show a code, the user approves it in their browser, we poll
//! until the server hands over a token. The poll token and the final token
//! never leave Rust.
//!
//! Emits `pair:finished` with `{ ok, message }`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    api::{normalize_server_url, ApiClient, Compat, CompatStatus, PairPoll},
    auth,
    error::{Error, Result},
    library::{host_platform, LibraryCache},
    state::AppState,
};

pub struct Pairing {
    cancel: CancellationToken,
    pub open_url: String,
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Serialize)]
pub struct PairInfo {
    pub server_url: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_at: String,
}

#[derive(Clone, Serialize)]
struct PairFinished {
    ok: bool,
    message: Option<String>,
}

/// Stops pairing early when `/info` says this app and the server can't work
/// together. Anything else (an older server's `404`, a network hiccup) is left
/// for `pair/start` to report.
async fn refuse_incompatible(api: &ApiClient) -> Result<()> {
    let Ok(Some(info)) = api.info().await else {
        return Ok(());
    };
    if !info.is_ferric() {
        return Err(Error::invalid(
            "That server doesn't look like a Ferric server.",
        ));
    }
    let compat = Compat::evaluate(Some(&info), None, env!("CARGO_PKG_VERSION"));
    match compat.message {
        Some(message) if compat.status != CompatStatus::Ok => Err(Error::invalid(message)),
        _ => Ok(()),
    }
}

pub async fn start(app: AppHandle, server_input: &str, device_name: &str) -> Result<PairInfo> {
    let server = normalize_server_url(server_input)?;
    let api = ApiClient::new(&server, None)?;
    refuse_incompatible(&api).await?;
    let resp = api
        .pair_start(device_name, host_platform())
        .await
        .map_err(|e| match e {
            Error::Api { status: 404, .. } => {
                Error::invalid("That server doesn't look like a Ferric server.")
            }
            e => e,
        })?;

    // Only ever open http(s) links in the browser.
    let open_url = resp
        .verification_url_complete
        .clone()
        .unwrap_or_else(|| resp.verification_url.clone());
    if !Url::parse(&open_url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
        return Err(Error::invalid(
            "The server sent an invalid verification link.",
        ));
    }

    let expires = resp
        .expires_at
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|| Utc::now() + chrono::Duration::minutes(10));
    let interval = Duration::from_secs(resp.poll_interval_seconds.unwrap_or(5).clamp(1, 60));

    let cancel = CancellationToken::new();
    *app.state::<AppState>().pairing.lock() = Some(Pairing {
        cancel: cancel.clone(),
        open_url,
    });
    tauri::async_runtime::spawn(poll(app, api, resp.poll_token, interval, expires, cancel));

    Ok(PairInfo {
        server_url: server.to_string(),
        user_code: resp.user_code,
        verification_url: resp.verification_url,
        expires_at: expires.to_rfc3339(),
    })
}

pub fn cancel(state: &AppState) {
    state.pairing.lock().take();
}

async fn poll(
    app: AppHandle,
    api: ApiClient,
    poll_token: String,
    mut interval: Duration,
    expires: DateTime<Utc>,
    cancel: CancellationToken,
) {
    let result = loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(interval) => {}
        }
        if Utc::now() > expires {
            break Err(Error::invalid(
                "The code expired. Start again to get a new one.",
            ));
        }
        match api.pair_poll(&poll_token).await {
            Ok(PairPoll::Pending) => {}
            Ok(PairPoll::Approved { token }) => break Ok(token),
            Err(e) if e.is_api("not_found") => {
                break Err(Error::invalid(
                    "The code expired or was denied. Start again to get a new one.",
                ))
            }
            Err(e) if e.is_api("too_many_requests") => {
                interval = (interval * 2).min(Duration::from_secs(60))
            }
            Err(e) if e.is_retryable() => log::warn!("pairing poll failed: {e}"),
            Err(e) => break Err(e),
        }
    };
    if cancel.is_cancelled() {
        return;
    }

    let state = app.state::<AppState>();
    let outcome = match result {
        Ok(token) => finish(&state, &api, token),
        Err(e) => Err(e),
    };
    state.pairing.lock().take();
    let _ = app.emit(
        "pair:finished",
        PairFinished {
            ok: outcome.is_ok(),
            message: outcome.err().map(|e| e.to_string()),
        },
    );
}

fn finish(state: &AppState, api: &ApiClient, token: String) -> Result<()> {
    let server = api.server().to_string();
    auth::save(&server, &token)?;
    let previous = state.settings().server_url;
    state.update_settings(|s| {
        s.server_url = Some(server.clone());
        Ok(())
    })?;
    if previous.as_deref() != Some(server.as_str()) {
        *state.library.lock() = LibraryCache::default();
        state.save_library()?;
    }
    state.set_session(ApiClient::new(api.server(), Some(token))?);
    Ok(())
}
