//! System tray icon and background mode.
//!
//! The tray menu has: Open Ferric, the last few games played (click to
//! launch), a line with the active download's progress, Pause/Resume all
//! downloads, and Quit. With Settings → "Keep running in the tray when
//! closed" on, closing the window only hides it.
//!
//! On Linux the tray needs libayatana-appindicator (or libappindicator) at
//! runtime. Without it there's no tray and closing the window quits, as
//! before. The library is checked before building the tray, because the
//! tray crate panics when it can't load it.
//!
//! Emits `tray:open-game` (game id) when a game started from the tray needs
//! the player to pick between local and cloud saves.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use tauri::{
    menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};

use crate::{
    downloads::{DownloadsView, Phase},
    installs::InstallRecord,
    state::AppState,
};

/// Passed by the "Start with the system" entry, so the app knows it was
/// started at login.
pub const AUTOSTART_ARG: &str = "--autostart";
/// Recently played games listed in the menu.
const RECENT: usize = 5;
/// How long Quit waits for the active download to save its progress.
const QUIT_GRACE: Duration = Duration::from_secs(15);

const OPEN: &str = "open";
const QUIT: &str = "quit";
const PAUSE: &str = "pause";
const RESUME: &str = "resume";
const PLAY: &str = "play:";

#[derive(Default)]
pub struct Tray {
    available: AtomicBool,
    menu: Mutex<Option<Built>>,
}

/// The current menu, and what it was built from.
struct Built {
    icon: TrayIcon,
    progress: MenuItem<Wry>,
    shape: Shape,
    progress_text: String,
}

/// Everything that changes the menu's items (progress text changes in place).
#[derive(Debug, Clone, PartialEq)]
struct Shape {
    recent: Vec<Recent>,
    button: DownloadButton,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Recent {
    pub game_id: String,
    pub title: String,
    pub running: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DownloadButton {
    None,
    Pause,
    Resume,
}

/// Whether the tray icon is up.
pub fn available(app: &AppHandle) -> bool {
    app.state::<Tray>().available.load(Ordering::Relaxed)
}

/// Whether closing the window should hide it instead of quitting.
pub fn hides_on_close(app: &AppHandle) -> bool {
    available(app) && app.state::<AppState>().settings().close_to_tray
}

/// Whether to stay in the tray on this start ("Start minimized" on and a
/// tray to come back from).
pub fn start_hidden(app: &AppHandle) -> bool {
    app.state::<AppState>().settings().start_minimized && available(app)
}

pub fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Builds the tray icon. Leaves `available` false if there's no tray.
pub fn setup(app: &AppHandle) {
    if !runtime_available() {
        log::warn!(
            "no tray: libayatana-appindicator3 isn't installed; closing the window will quit"
        );
        return;
    }
    let shape = current_shape(app);
    let view = app.state::<AppState>().downloads.snapshot();
    let text = progress_text(&view);
    let built = build_menu(app, &shape, &text).and_then(|(menu, progress)| {
        let mut b = TrayIconBuilder::with_id("main")
            .tooltip("Ferric")
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(on_menu)
            .on_tray_icon_event(|tray, e| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = e
                {
                    show_window(tray.app_handle());
                }
            });
        if let Some(icon) = app.default_window_icon() {
            b = b.icon(icon.clone());
        }
        Ok((b.build(app)?, progress))
    });
    match built {
        Ok((icon, progress)) => {
            let tray = app.state::<Tray>();
            *tray.menu.lock() = Some(Built {
                icon,
                progress,
                shape,
                progress_text: text,
            });
            tray.available.store(true, Ordering::Relaxed);
            tauri::async_runtime::spawn(refresh_loop(app.clone()));
        }
        Err(e) => log::warn!("no tray: {e}"),
    }
}

/// The tray crate loads the indicator library itself and panics if it can't
/// (and panics abort in release builds), so look for it first.
#[cfg(target_os = "linux")]
fn runtime_available() -> bool {
    const LIBS: [&str; 4] = [
        "libayatana-appindicator3.so.1\0",
        "libappindicator3.so.1\0",
        "libayatana-appindicator3.so\0",
        "libappindicator3.so\0",
    ];
    LIBS.iter().any(|name| {
        // SAFETY: a NUL-terminated name; the handle is closed right away.
        unsafe {
            let h = libc::dlopen(name.as_ptr().cast(), libc::RTLD_LAZY);
            if !h.is_null() {
                libc::dlclose(h);
            }
            !h.is_null()
        }
    })
}

#[cfg(not(target_os = "linux"))]
fn runtime_available() -> bool {
    true
}

fn build_menu(
    app: &AppHandle,
    shape: &Shape,
    progress_text: &str,
) -> tauri::Result<(Menu<Wry>, MenuItem<Wry>)> {
    let open = MenuItem::with_id(app, OPEN, "Open Ferric", true, None::<&str>)?;
    let mut games = Vec::new();
    if !shape.recent.is_empty() {
        games.push(MenuItem::with_id(
            app,
            "recent",
            "Recently played",
            false,
            None::<&str>,
        )?);
    }
    for g in &shape.recent {
        let label = if g.running {
            format!("{} (running)", g.title)
        } else {
            g.title.clone()
        };
        games.push(MenuItem::with_id(
            app,
            format!("{PLAY}{}", g.game_id),
            menu_label(&label),
            !g.running,
            None::<&str>,
        )?);
    }
    let progress = MenuItem::with_id(app, "progress", progress_text, false, None::<&str>)?;
    let toggle = match shape.button {
        DownloadButton::Resume => Some((RESUME, "Resume downloads")),
        DownloadButton::Pause => Some((PAUSE, "Pause downloads")),
        DownloadButton::None => None,
    }
    .map(|(id, text)| MenuItem::with_id(app, id, text, true, None::<&str>))
    .transpose()?;
    let quit = MenuItem::with_id(app, QUIT, "Quit Ferric", true, None::<&str>)?;
    let (sep1, sep2, sep3) = (
        PredefinedMenuItem::separator(app)?,
        PredefinedMenuItem::separator(app)?,
        PredefinedMenuItem::separator(app)?,
    );

    let mut items: Vec<&dyn IsMenuItem<Wry>> = vec![&open, &sep1];
    for g in &games {
        items.push(g);
    }
    if !games.is_empty() {
        items.push(&sep2);
    }
    items.push(&progress);
    if let Some(t) = &toggle {
        items.push(t);
    }
    items.push(&sep3);
    items.push(&quit);
    Ok((Menu::with_items(app, &items)?, progress))
}

/// `&` marks a keyboard shortcut in Windows menus; show it as written.
fn menu_label(s: &str) -> String {
    if cfg!(windows) {
        s.replace('&', "&&")
    } else {
        s.to_string()
    }
}

fn on_menu(app: &AppHandle, e: MenuEvent) {
    let id = e.id().as_ref();
    let state = app.state::<AppState>();
    match id {
        OPEN => show_window(app),
        PAUSE | RESUME => {
            if id == PAUSE {
                crate::auto_update::user_stopped(&state, None);
                state.downloads.pause_all();
            } else {
                state.downloads.resume_all();
            }
            // Not here: this runs on the main thread, which menu updates
            // need free.
            let _ = app.emit("library:changed", ());
            let app = app.clone();
            tauri::async_runtime::spawn(async move { refresh(&app) });
        }
        QUIT => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move { quit(&app).await });
        }
        _ => {
            if let Some(game_id) = id.strip_prefix(PLAY) {
                let (app, game_id) = (app.clone(), game_id.to_string());
                tauri::async_runtime::spawn(async move { play(&app, &game_id).await });
            }
        }
    }
}

/// Quits for real: stops downloads so their progress is saved, then exits.
/// Running games keep going and are picked up again on the next start, as
/// when the window is closed without a tray.
pub async fn quit(app: &AppHandle) {
    app.state::<AppState>()
        .downloads
        .stop_and_wait(QUIT_GRACE)
        .await;
    crate::updates::install_on_quit(app).await;
    app.exit(0);
}

async fn play(app: &AppHandle, game_id: &str) {
    let title = app
        .state::<AppState>()
        .installs
        .lock()
        .get(game_id)
        .map(|r| r.game.display_title().to_string())
        .unwrap_or_else(|| game_id.to_string());
    match crate::launcher::launch(app, game_id, true).await {
        Ok(l) if l.conflict.is_some() || l.sync_failed.is_some() => {
            // The game page asks which saves to keep (or whether to play
            // without syncing), then starts it.
            show_window(app);
            let _ = app.emit("tray:open-game", game_id);
        }
        Ok(l) => {
            if let Some(notice) = l.notice {
                crate::notify::send(app, &title, &notice);
            }
            let _ = app.emit("library:changed", ());
        }
        Err(e) => {
            log::warn!("couldn't start {game_id} from the tray: {e}");
            crate::notify::send(app, &format!("Couldn't start {title}"), &e.to_string());
            let _ = app.emit(
                "game:error",
                serde_json::json!({ "game_id": game_id, "message": e.to_string() }),
            );
        }
    }
    refresh(app);
}

async fn refresh_loop(app: AppHandle) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        refresh(&app);
    }
}

/// Updates the progress line, and rebuilds the menu if its items changed.
fn refresh(app: &AppHandle) {
    let tray = app.state::<Tray>();
    let shape = current_shape(app);
    let text = progress_text(&app.state::<AppState>().downloads.snapshot());
    let mut guard = tray.menu.lock();
    let Some(built) = guard.as_mut() else { return };
    if built.shape != shape {
        match build_menu(app, &shape, &text) {
            Ok((menu, progress)) => {
                if let Err(e) = built.icon.set_menu(Some(menu)) {
                    log::warn!("couldn't update the tray menu: {e}");
                    return;
                }
                built.progress = progress;
                built.shape = shape;
                built.progress_text = text;
            }
            Err(e) => log::warn!("couldn't build the tray menu: {e}"),
        }
    } else if built.progress_text != text {
        let _ = built.progress.set_text(&text);
        let _ = built.icon.set_tooltip(Some(if text == NO_DOWNLOADS {
            "Ferric"
        } else {
            &text
        }));
        built.progress_text = text;
    }
}

fn current_shape(app: &AppHandle) -> Shape {
    let state = app.state::<AppState>();
    let view = state.downloads.snapshot();
    let mut recent = recent_games(state.installs.lock().all(), RECENT);
    for g in &mut recent {
        g.running = state.running.is_running(&g.game_id);
    }
    let button = if view.paused {
        DownloadButton::Resume
    } else if view.active.is_some() || !view.queued.is_empty() {
        DownloadButton::Pause
    } else {
        DownloadButton::None
    };
    Shape { recent, button }
}

/// Installed games, most recently played first. Never-played games aren't
/// listed.
pub fn recent_games<'a>(records: impl Iterator<Item = &'a InstallRecord>, n: usize) -> Vec<Recent> {
    let mut played: Vec<(DateTime<Utc>, &InstallRecord)> = records
        .filter(|r| r.version.is_some() && r.pending.is_none())
        .filter_map(|r| {
            let at = r.game.playtime.as_ref()?.last_played_at.as_deref()?;
            let at = DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc);
            Some((at, r))
        })
        .collect();
    played.sort_by_key(|p| std::cmp::Reverse(p.0));
    played
        .into_iter()
        .take(n)
        .map(|(_, r)| Recent {
            game_id: r.game.id.clone(),
            title: r.game.display_title().to_string(),
            running: false,
        })
        .collect()
}

const NO_DOWNLOADS: &str = "No downloads";

fn progress_text(view: &DownloadsView) -> String {
    let waiting = view.queued.len();
    if view.paused {
        let n = waiting + usize::from(view.active.is_some());
        return match n {
            0 => "Downloads paused".into(),
            1 => "Downloads paused (1 waiting)".into(),
            n => format!("Downloads paused ({n} waiting)"),
        };
    }
    let Some(a) = &view.active else {
        return match waiting {
            0 => NO_DOWNLOADS.into(),
            1 => "1 download waiting".into(),
            n => format!("{n} downloads waiting"),
        };
    };
    let pct = (a.done_bytes * 100)
        .checked_div(a.total_bytes)
        .unwrap_or(0)
        .min(100);
    let detail = match a.phase {
        Phase::Preparing => "preparing".to_string(),
        Phase::Verifying => format!("checking files {pct}%"),
        Phase::Downloading if a.bytes_per_sec > 0 => {
            format!("{pct}% · {}/s", short_bytes(a.bytes_per_sec))
        }
        Phase::Downloading => format!("{pct}%"),
        Phase::Finalizing => "finishing".to_string(),
    };
    let more = if waiting > 0 {
        format!(" (+{waiting})")
    } else {
        String::new()
    };
    format!("{}: {detail}{more}", a.title)
}

fn short_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    let mut v = n as f64 / 1000.0;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if v < 10.0 {
        format!("{v:.1} {}", UNITS[unit])
    } else {
        format!("{v:.0} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::{ActiveView, Kind, QueuedView};

    fn record(id: &str, last: Option<&str>, installed: bool) -> InstallRecord {
        let playtime = last.map(|t| serde_json::json!({ "last_played_at": t }));
        InstallRecord {
            game: serde_json::from_value(
                serde_json::json!({ "id": id, "title": format!("Game {id}"), "playtime": playtime }),
            )
            .unwrap(),
            install_dir: "/x".into(),
            version: installed.then(|| {
                serde_json::from_value(
                    serde_json::json!({ "id": "v1", "platform": "linux", "channel": "stable" }),
                )
                .unwrap()
            }),
            pending: None,
            pinned: false,
            needs_setup: false,
            compat_tool: None,
            prefix_dir: None,
        }
    }

    #[test]
    fn recent_games_newest_first() {
        let records = [
            record("a", Some("2026-12-01T10:00:00Z"), true),
            record("b", Some("2026-12-03T10:00:00+02:00"), true),
            record("c", None, true),
            record("d", Some("2026-12-05T10:00:00Z"), false),
            record("e", Some("garbage"), true),
            record("f", Some("2026-12-02T10:00:00Z"), true),
        ];
        let ids: Vec<_> = recent_games(records.iter(), 5)
            .into_iter()
            .map(|r| r.game_id)
            .collect();
        assert_eq!(ids, ["b", "f", "a"]);
        assert_eq!(recent_games(records.iter(), 1)[0].title, "Game b");
    }

    fn view(active: Option<(Phase, u64, u64, u64)>, queued: usize, paused: bool) -> DownloadsView {
        DownloadsView {
            active: active.map(|(phase, done, total, speed)| ActiveView {
                game_id: "a".into(),
                title: "Game a".into(),
                version_name: "1.0".into(),
                version_id: "v1".into(),
                kind: Kind::Install,
                phase,
                done_bytes: done,
                total_bytes: total,
                bytes_per_sec: speed,
                lan_bytes: 0,
                server_bytes: done,
            }),
            queued: (0..queued)
                .map(|i| QueuedView {
                    game_id: i.to_string(),
                    version_id: "v1".into(),
                    title: String::new(),
                    version_name: String::new(),
                })
                .collect(),
            paused,
        }
    }

    #[test]
    fn progress_line() {
        assert_eq!(progress_text(&view(None, 0, false)), NO_DOWNLOADS);
        assert_eq!(progress_text(&view(None, 2, false)), "2 downloads waiting");
        assert_eq!(
            progress_text(&view(None, 2, true)),
            "Downloads paused (2 waiting)"
        );
        assert_eq!(
            progress_text(&view(
                Some((Phase::Downloading, 250, 1000, 12_300_000)),
                1,
                false
            )),
            "Game a: 25% · 12 MB/s (+1)"
        );
        assert_eq!(
            progress_text(&view(Some((Phase::Verifying, 5, 10, 0)), 0, false)),
            "Game a: checking files 50%"
        );
        assert_eq!(
            progress_text(&view(Some((Phase::Downloading, 0, 0, 0)), 0, false)),
            "Game a: 0%"
        );
    }

    #[test]
    fn short_sizes() {
        assert_eq!(short_bytes(900), "0.9 KB");
        assert_eq!(short_bytes(4_500_000), "4.5 MB");
        assert_eq!(short_bytes(1_200_000_000), "1.2 GB");
    }
}
