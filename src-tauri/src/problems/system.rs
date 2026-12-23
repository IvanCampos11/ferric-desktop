//! Facts about this PC and the run that are cheap to get: OS, kernel,
//! runner, how the game exited, and the ends of log files.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use super::Kind;
use crate::compat::Runner;

/// A game that ran less than this was closed "right after starting".
pub const QUICK_EXIT_SECS: f64 = 10.0;

/// `PRETTY_NAME` from os-release, or the OS family elsewhere.
pub fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .or_else(|| std::fs::read_to_string("/usr/lib/os-release").ok())
        .and_then(|text| pretty_name(&text))
        .unwrap_or_else(|| std::env::consts::OS.to_string())
}

pub(super) fn pretty_name(os_release: &str) -> Option<String> {
    os_release.lines().find_map(|line| {
        let value = line.strip_prefix("PRETTY_NAME=")?;
        let value = value.trim().trim_matches('"').trim_matches('\'').trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

pub fn kernel() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
}

/// The runner's name and, when a file says so, its version.
pub fn runner_info(runner: &Runner) -> (String, Option<String>) {
    match runner {
        Runner::Umu { proton, .. } => (
            "umu".into(),
            proton
                .as_ref()
                .map(|p| proton_version(&p.path).unwrap_or_else(|| p.name.clone())),
        ),
        Runner::Proton { proton, .. } => (
            "proton".into(),
            Some(proton_version(&proton.path).unwrap_or_else(|| proton.name.clone())),
        ),
        Runner::Wine { .. } => ("wine".into(), None),
    }
}

/// Proton builds have a `version` file: `<timestamp> <name>`.
fn proton_version(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("version")).ok()?;
    let line = text.lines().next()?.trim();
    let name = line.split_once(' ').map_or(line, |(_, name)| name).trim();
    (!name.is_empty()).then(|| name.chars().take(80).collect())
}

/// Whether an exit is worth a report, and as what. `None` when the player
/// stopped the game or it ran normally and ended without a crash.
pub fn classify_exit(
    code: Option<i32>,
    signal: Option<i32>,
    runtime_secs: f64,
    stopped: bool,
) -> Option<Kind> {
    if stopped {
        return None;
    }
    if runtime_secs < QUICK_EXIT_SECS {
        return Some(Kind::GameExit);
    }
    let crashed = signal.is_some_and(is_crash_signal)
        // A shell or launcher passing on a crash: 128 + signal.
        || code.is_some_and(|c| c > 128 && is_crash_signal(c - 128))
        // Windows exceptions (0xC0000005 access violation and friends).
        || code.is_some_and(|c| (c as u32) >= 0xC000_0000);
    crashed.then_some(Kind::GameCrash)
}

fn is_crash_signal(signal: i32) -> bool {
    // SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGSEGV
    matches!(signal, 4 | 5 | 6 | 7 | 8 | 11)
}

pub fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        other => return format!("signal {other}"),
    }
    .to_string()
}

/// The last `max_lines` lines of a file, reading at most `max_bytes` from
/// its end. Invalid UTF-8 is replaced.
pub fn tail(path: &Path, max_lines: usize, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // The first line is probably cut when we didn't start at the beginning.
    let text: &str = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    Some(last_lines(text, max_lines))
}

pub(super) fn last_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(max_lines);
    let mut out = lines[from..].join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Lines of Ferric's own log that matter for a report: warnings, errors and
/// anything naming the game, from the end of the file.
pub fn app_log_lines(log: &str, game_id: Option<&str>, max_lines: usize) -> String {
    let wanted: Vec<&str> = log
        .lines()
        .filter(|line| {
            line.contains("[WARN]")
                || line.contains("[ERROR]")
                || game_id.is_some_and(|id| line.contains(id))
        })
        .collect();
    last_lines(&wanted.join("\n"), max_lines)
}
