//! The reports kept on this PC (`problems.json`): joining repeats and
//! deciding what may be sent.

use serde::{Deserialize, Serialize};

use super::Report;

/// Reports kept for the Settings list.
pub const MAX_ENTRIES: usize = 50;
/// Unsent reports kept while the server can't be reached.
pub const MAX_QUEUED: usize = 20;
/// The same problem again within this many seconds of sending it is only
/// counted here, not sent again.
pub const REPEAT_WINDOW_SECS: i64 = 24 * 3600;
/// Reports sent per hour at most.
pub const SENDS_PER_HOUR: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Waiting to be sent.
    Queued,
    Sent,
    /// Sending is switched off; the player can still send it by hand.
    Off,
    /// The server refused it (an answer that won't change on retry).
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub report: Report,
    pub signature: String,
    pub status: Status,
    /// Why the server refused it.
    pub error: Option<String>,
    /// Unix seconds.
    pub sent_at: Option<i64>,
    pub last_at: i64,
    /// Seen again after it was sent (not sent again).
    pub repeats: u32,
    /// Shown here only; never sent.
    pub game_title: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    /// Newest first.
    pub entries: Vec<Entry>,
    /// When reports were sent (unix seconds), for the hourly limit.
    pub sent: Vec<i64>,
}

/// Same kind, game and cause: one problem.
pub fn signature(report: &Report) -> String {
    let cause = match (&report.hint, &report.error_line, &report.summary) {
        (Some(hint), _, _) => format!("hint:{hint}"),
        (None, Some(line), _) => format!("line:{}", normalize(line)),
        (None, None, Some(summary)) => format!("summary:{}", normalize(summary)),
        (None, None, None) => String::new(),
    };
    let key = format!(
        "{:?}\n{}\n{cause}",
        report.kind,
        report.game_id.as_deref().unwrap_or("")
    );
    crate::fsutil::sha256_hex(key.as_bytes())[..32].to_string()
}

/// Lowercase, numbers and hex values as `#`: "pid 4123" and "pid 977" match.
pub fn normalize(line: &str) -> String {
    let mut words = Vec::new();
    for word in line.split_whitespace().take(40) {
        let lower = word.to_lowercase();
        let core = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let body = core.strip_prefix("0x").unwrap_or(core);
        let is_hex = !body.is_empty()
            && body.chars().all(|c| c.is_ascii_hexdigit())
            && body.chars().any(|c| c.is_ascii_digit())
            && (core.starts_with("0x") || body.len() >= 8);
        if is_hex {
            words.push(lower.replacen(core, "#", 1));
            continue;
        }
        let mut out = String::new();
        for c in lower.chars() {
            let c = if c.is_ascii_digit() { '#' } else { c };
            if c != '#' || !out.ends_with('#') {
                out.push(c);
            }
        }
        words.push(out);
    }
    words.join(" ")
}

impl Store {
    /// Adds a report, joining it with an unsent one for the same problem or
    /// counting it against one sent recently. Returns the entry as stored.
    pub fn add(
        &mut self,
        report: Report,
        game_title: Option<String>,
        sending: bool,
        now: i64,
    ) -> Entry {
        let signature = signature(&report);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.signature == signature && e.status == Status::Queued)
        {
            // Keep the id, so a send that reached the server is not counted
            // twice; take the newest details.
            let id = std::mem::take(&mut entry.report.id);
            let count = entry.report.count.saturating_add(report.count);
            entry.report = Report {
                id,
                count,
                ..report
            };
            entry.last_at = now;
            return entry.clone();
        }
        if let Some(entry) = self.entries.iter_mut().find(|e| {
            e.signature == signature
                && e.status == Status::Sent
                && e.sent_at.is_some_and(|at| now - at < REPEAT_WINDOW_SECS)
        }) {
            entry.repeats = entry.repeats.saturating_add(1);
            entry.last_at = now;
            return entry.clone();
        }
        let entry = Entry {
            report,
            signature,
            status: if sending { Status::Queued } else { Status::Off },
            error: None,
            sent_at: None,
            last_at: now,
            repeats: 0,
            game_title,
        };
        self.entries.insert(0, entry.clone());
        self.trim();
        entry
    }

    fn trim(&mut self) {
        let mut queued = 0;
        self.entries.retain(|e| {
            if e.status != Status::Queued {
                return true;
            }
            queued += 1;
            queued <= MAX_QUEUED
        });
        self.entries.truncate(MAX_ENTRIES);
    }

    /// Whether another report may go out now.
    pub fn may_send(&mut self, now: i64) -> bool {
        self.sent.retain(|at| now - at < 3600);
        self.sent.len() < SENDS_PER_HOUR
    }

    /// Ids of queued reports, oldest first.
    pub fn queued(&self) -> Vec<String> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.status == Status::Queued)
            .map(|e| e.report.id.clone())
            .collect()
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.report.id == id)
    }

    pub fn mark_sent(&mut self, id: &str, now: i64) {
        if let Some(entry) = self.get_mut(id) {
            entry.status = Status::Sent;
            entry.sent_at = Some(now);
            entry.error = None;
        }
        self.sent.push(now);
    }

    pub fn mark_rejected(&mut self, id: &str, error: String) {
        if let Some(entry) = self.get_mut(id) {
            entry.status = Status::Rejected;
            entry.error = Some(error);
        }
    }
}
