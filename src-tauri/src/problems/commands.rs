//! Problem reports for the window: the notice, the Settings list, sending
//! one by hand.

use std::{sync::atomic::Ordering, time::Duration};

use serde::Serialize;
use tauri::{AppHandle, State};

use super::{file_lock, send, store, store_path, Kind, Report};
use crate::{
    error::{Error, Result},
    fsutil,
    state::AppState,
};

/// One report as the window shows it.
#[derive(Debug, Clone, Serialize)]
pub struct EntryView {
    pub id: String,
    pub kind: Kind,
    pub title: &'static str,
    pub game_id: Option<String>,
    pub game_title: Option<String>,
    /// The known cause and its fix, when a rule matched.
    pub cause: Option<String>,
    pub error_line: Option<String>,
    pub status: store::Status,
    pub error: Option<String>,
    pub occurred_at: String,
    /// Times seen (joined repeats included).
    pub count: u32,
    /// The whole report as text, for "Copy details" and the Settings list.
    pub details: String,
}

impl From<&store::Entry> for EntryView {
    fn from(entry: &store::Entry) -> Self {
        let r = &entry.report;
        EntryView {
            id: r.id.clone(),
            kind: r.kind,
            title: r.kind.title(),
            game_id: r.game_id.clone(),
            game_title: entry.game_title.clone(),
            cause: r.hint.as_ref().and(r.summary.clone()),
            error_line: r.error_line.clone(),
            status: entry.status,
            error: entry.error.clone(),
            occurred_at: r.occurred_at.clone(),
            count: r.count.saturating_add(entry.repeats),
            details: details(r, entry.game_title.as_deref()),
        }
    }
}

/// The report as plain text, the way it reads on the server.
pub fn details(r: &Report, game_title: Option<&str>) -> String {
    let mut out = format!("Ferric problem report\n{}\n", r.kind.title());
    let mut line = |label: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            out.push_str(&format!("{label}: {value}\n"));
        }
    };
    line("When", Some(r.occurred_at.clone()));
    line(
        "Game",
        r.game_id.as_ref().map(|id| {
            let ids = match &r.version_id {
                Some(v) => format!("{id}, version {v}"),
                None => id.clone(),
            };
            match game_title {
                Some(title) => format!("{title} ({ids})"),
                None => ids,
            }
        }),
    );
    let exit = match (&r.signal, r.exit_code) {
        (Some(signal), _) => Some(signal.clone()),
        (None, Some(code)) => Some(format!("code {code}")),
        _ => None,
    };
    let ran = r.runtime_seconds.map(|s| format!("after {s:.1} s"));
    line(
        "Exit",
        match (exit, ran) {
            (Some(e), Some(r)) => Some(format!("{e} {r}")),
            (e, r) => e.or(r),
        },
    );
    line(
        "Runner",
        r.runner.as_ref().map(|name| match &r.runner_version {
            Some(v) => format!("{name} ({v})"),
            None => name.clone(),
        }),
    );
    line("System", r.os.clone());
    line("Kernel", r.kernel.clone());
    line("Ferric Desktop", r.app_version.clone());
    line("Likely cause", r.hint.as_ref().and(r.summary.clone()));
    line("Message", r.summary.clone().filter(|_| r.hint.is_none()));
    line("Error", r.error_line.clone());
    if r.count > 1 {
        line("Times", Some(r.count.to_string()));
    }
    if let Some(log) = &r.game_log {
        out.push_str("\n--- Game log (last lines) ---\n");
        out.push_str(log);
    }
    if let Some(log) = &r.app_log {
        out.push_str("\n--- Ferric log ---\n");
        out.push_str(log);
    }
    out
}

#[derive(Serialize)]
pub struct ProblemsView {
    /// Settings → Send problem reports.
    sending: bool,
    /// Whether the server takes reports (`None` until asked).
    server_supports: Option<bool>,
    entries: Vec<EntryView>,
}

#[tauri::command]
pub fn problems_list(state: State<'_, AppState>) -> ProblemsView {
    let db: store::Store = {
        let _guard = file_lock();
        fsutil::read_json_or_default(&store_path(&state))
    };
    ProblemsView {
        sending: state.settings().problem_reports,
        server_supports: send::server_supports(),
        entries: db.entries.iter().map(EntryView::from).collect(),
    }
}

/// Sends one report now, also with sending switched off.
#[tauri::command]
pub async fn problem_send(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<()> {
    // Wait for a send that is already running.
    for _ in 0..50 {
        if !send::FLUSHING.load(Ordering::Acquire) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    send::flush(&app, Some(&id)).await;
    let db: store::Store = {
        let _guard = file_lock();
        fsutil::read_json_or_default(&store_path(&state))
    };
    let entry = db
        .entries
        .iter()
        .find(|e| e.report.id == id)
        .ok_or_else(|| Error::invalid("That report is gone."))?;
    match (entry.status, send::server_supports()) {
        (store::Status::Sent, _) => Ok(()),
        (store::Status::Rejected, _) => Err(Error::invalid(format!(
            "The server refused the report: {}",
            entry.error.as_deref().unwrap_or("no reason given")
        ))),
        (_, Some(false)) => Err(Error::invalid(
            "Your server doesn't take problem reports. Use \"Copy details\" and send them to your server admin.",
        )),
        _ => Err(Error::invalid(
            "Couldn't send the report right now. It's kept and sent once the server can be reached.",
        )),
    }
}
