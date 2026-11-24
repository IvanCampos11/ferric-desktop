//! `ferric://localhost/assets/<file>` serves cover and banner art to the
//! webview. Rust fetches it with the auth header (so the token never reaches
//! JS) and caches it forever, since asset URLs are immutable.

use std::sync::atomic::{AtomicU64, Ordering};

use tauri::{
    http::{header, Request, Response, StatusCode},
    AppHandle, Manager, Runtime, UriSchemeContext, UriSchemeResponder,
};

use crate::{fsutil, state::AppState};

pub const SCHEME: &str = "ferric";

pub fn protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    let path = request.uri().path().to_string();
    tauri::async_runtime::spawn(async move {
        responder.respond(serve(&app, &path).await);
    });
}

async fn serve<R: Runtime>(app: &AppHandle<R>, path: &str) -> Response<Vec<u8>> {
    let Some(state) = app.try_state::<AppState>() else {
        return status(StatusCode::SERVICE_UNAVAILABLE);
    };
    if !is_valid_asset_path(path) {
        return status(StatusCode::NOT_FOUND);
    }
    let server = state.settings().server_url.unwrap_or_default();
    let file = state
        .paths
        .artwork()
        .join(fsutil::sha256_hex(format!("{server}{path}").as_bytes()));

    if let Ok(bytes) = tokio::fs::read(&file).await {
        return image(path, bytes);
    }
    let Ok(api) = state.api() else {
        return status(StatusCode::NOT_FOUND);
    };
    match api.asset(path).await {
        Ok(bytes) => {
            if let Err(e) = store(&file, &bytes).await {
                log::warn!("could not cache artwork: {e}");
            }
            image(path, bytes)
        }
        Err(e) => {
            log::debug!("artwork {path} unavailable: {e}");
            status(StatusCode::BAD_GATEWAY)
        }
    }
}

async fn store(file: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = file.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = file.with_extension(format!("{}.tmp", COUNTER.fetch_add(1, Ordering::Relaxed)));
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, file).await
}

/// Only `/assets/<safe chars>` — nothing that could reach another endpoint.
fn is_valid_asset_path(path: &str) -> bool {
    path.len() < 512
        && path.starts_with("/assets/")
        && !path.contains("..")
        && !path.contains("//")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

fn image(path: &str, bytes: Vec<u8>) -> Response<Vec<u8>> {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    };
    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "max-age=31536000, immutable")
        .header("X-Content-Type-Options", "nosniff")
        .body(bytes)
        .expect("static headers are valid")
}

fn status(code: StatusCode) -> Response<Vec<u8>> {
    Response::builder()
        .status(code)
        .body(Vec::new())
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_paths() {
        assert!(is_valid_asset_path("/assets/83ab12.jpg"));
        assert!(!is_valid_asset_path("/api/v1/client/me"));
        assert!(!is_valid_asset_path("/assets/../api"));
        assert!(!is_valid_asset_path("/assets/%2e%2e/x"));
        assert!(!is_valid_asset_path("/assets//evil.com/x"));
    }
}
