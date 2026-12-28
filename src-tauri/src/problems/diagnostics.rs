//! "Export diagnostics": one zip a player can attach to a bug report. It has
//! the version and system facts, settings, what is installed (no titles),
//! the detected runners, the problem list and the end of the app log. Every
//! file goes through the same redaction as problem reports: home folder, user
//! and host names, tokens and signed URLs are replaced before anything is
//! written.

use std::io::{Cursor, Write};

use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

use super::{app_log_path, redact::Redactor, store_path, system};
use crate::{
    compat,
    error::{Error, Result},
    settings::Settings,
    state::AppState,
};

/// Log lines and bytes kept from the end of the app log.
const LOG_LINES: usize = 4000;
const LOG_BYTES: u64 = 2 << 20;
/// The problem list is small; this only guards against a runaway file.
const PROBLEMS_BYTES: usize = 1 << 20;

type Files = Vec<(&'static str, String)>;

/// Asks where to save, then writes the zip there. `None` when cancelled.
#[tauri::command]
pub async fn diagnostics_export(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<String>> {
    let zip = build_zip(&collect(&app, &state))?;

    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name(format!(
            "ferric-diagnostics-{}.zip",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ))
        .add_filter("Zip archive", &["zip"])
        .save_file(move |p| {
            let _ = tx.send(p);
        });
    let picked = rx.await.map_err(|e| Error::Internal(e.to_string()))?;
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
        return Ok(None);
    };
    tokio::fs::write(&path, zip).await?;
    Ok(Some(path.display().to_string()))
}

/// Every file of the zip, already redacted.
fn collect(app: &AppHandle, state: &AppState) -> Files {
    let settings = state.settings();
    let mut files: Files = vec![
        ("summary.txt", summary(state, &settings)),
        ("settings.json", settings_json(&settings)),
        ("installs.txt", installs_text(state)),
        (
            "compat-tools.json",
            serde_json::to_string_pretty(&compat::detect(&state.paths.compat_tools()))
                .unwrap_or_default(),
        ),
    ];
    if let Some(log) = app_log_path(app).and_then(|p| system::tail(&p, LOG_LINES, LOG_BYTES)) {
        files.push(("ferric.log", log));
    }
    if let Ok(bytes) = std::fs::read(store_path(state)) {
        let end = bytes.len().min(PROBLEMS_BYTES);
        files.push((
            "problems.json",
            String::from_utf8_lossy(&bytes[..end]).into_owned(),
        ));
    }
    redact_all(files, &Redactor::for_this_pc(&settings.device_name))
}

fn redact_all(files: Files, redactor: &Redactor) -> Files {
    files
        .into_iter()
        .map(|(name, text)| (name, redactor.apply(&text)))
        .collect()
}

fn build_zip(files: &Files) -> Result<Vec<u8>> {
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let zip_error = |e: zip::result::ZipError| Error::Internal(e.to_string());
    for (name, text) in files {
        zip.start_file(*name, opts).map_err(zip_error)?;
        zip.write_all(text.as_bytes())?;
    }
    Ok(zip.finish().map_err(zip_error)?.into_inner())
}

fn summary(state: &AppState, settings: &Settings) -> String {
    let tools = compat::detect(&state.paths.compat_tools());
    let runner = match compat::resolve(&tools, settings.compat_tool.as_deref()) {
        Ok(r) => r.describe(),
        Err(e) => format!("none ({e})"),
    };
    let (installed, unfinished) = {
        let db = state.installs.lock();
        let all = db.all().count();
        let unfinished = db
            .all()
            .filter(|r| r.version.is_none() || r.pending.is_some())
            .count();
        (all, unfinished)
    };
    format!(
        "Ferric Desktop diagnostics\n\
         Created: {}\n\
         Version: {}\n\
         Platform: {} {}\n\
         System: {}\n\
         Kernel: {}\n\
         Runner: {}\n\
         Installed games: {} ({} unfinished)\n\
         Signed in: {}\n\
         Cloud saves on the server: {}\n",
        chrono::Utc::now().to_rfc3339(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        system::os_name(),
        system::kernel().unwrap_or_else(|| "unknown".into()),
        runner,
        installed,
        unfinished,
        if settings.server_url.is_some() {
            "yes"
        } else {
            "no"
        },
        if state.cloud.enabled() {
            "on"
        } else {
            "off or unknown"
        },
    )
}

/// The settings file without the server address.
fn settings_json(settings: &Settings) -> String {
    let mut value = serde_json::to_value(settings).unwrap_or_default();
    if let Some(url) = value.get_mut("server_url").filter(|v| !v.is_null()) {
        *url = serde_json::Value::String("<set>".into());
    }
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// One line per install, without titles.
fn installs_text(state: &AppState) -> String {
    let db = state.installs.lock();
    let mut out = String::new();
    for (i, r) in db.all().enumerate() {
        let version = r.version.as_ref().map_or_else(
            || "not installed yet".to_string(),
            |v| format!("{} {}", v.platform, v.channel),
        );
        out.push_str(&format!(
            "game {}: {}, pending={}, pinned={}, tool={}, folder_exists={}\n",
            i + 1,
            version,
            r.pending
                .as_ref()
                .map_or_else(|| "none".to_string(), |p| format!("{:?}", p.kind)),
            r.pinned,
            r.compat_tool.as_deref().unwrap_or("default"),
            r.install_dir.is_dir(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn redacts_every_file_and_zips_them() {
        let redactor = Redactor::new(Some("/home/sam".into()), Some("sam".into()), None);
        let files = vec![
            ("a.txt", "library at /home/sam/Games".to_string()),
            ("b.log", "Authorization: Bearer abc.def".to_string()),
        ];
        let zip = build_zip(&redact_all(files, &redactor)).unwrap();

        let mut archive = zip::ZipArchive::new(Cursor::new(zip)).unwrap();
        assert_eq!(archive.len(), 2);
        let mut read = |name: &str| {
            let mut text = String::new();
            archive
                .by_name(name)
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        assert_eq!(read("a.txt"), "library at ~/Games");
        let log = read("b.log");
        assert!(!log.contains("abc.def"), "{log}");
        assert!(log.contains("<redacted>"), "{log}");
    }

    #[test]
    fn settings_hide_the_server_address() {
        let settings = Settings {
            server_url: Some("https://games.example.org".into()),
            ..Settings::default()
        };
        let text = settings_json(&settings);
        assert!(!text.contains("example.org"), "{text}");
        assert!(text.contains("\"server_url\": \"<set>\""), "{text}");
        assert!(settings_json(&Settings::default()).contains("\"server_url\": null"));
    }
}
