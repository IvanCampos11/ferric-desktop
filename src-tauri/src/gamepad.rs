//! Reads controllers for TV mode natively, so they work when the webview
//! doesn't see them.
//!
//! The webview's Gamepad API only reports input while its window is the
//! active one, and on Linux a game that just exited often leaves Ferric's
//! window without focus (compositors won't let an app take it back). Some
//! WebKitGTK builds have no gamepad support at all. So while TV mode is on, a
//! background thread reads the pads with `gilrs` and emits `tv:pads`, a
//! snapshot of every connected pad in the W3C "standard" layout the frontend
//! already understands (`src/tv/input.ts`).
//!
//! The frontend runs entirely off these events, since the webview may not be
//! drawing frames (WebKitGTK stops `requestAnimationFrame` for a window that
//! isn't active). Every snapshot is the full current state, so nothing is lost
//! if one is missed. Snapshots are sent when something changes, and every
//! [`HELD_TICK`] while a direction is held, so the frontend's key repeat has a
//! clock that doesn't depend on the webview. A fresh one goes out when the
//! reader starts and when a pad connects or disconnects.

use std::{
    collections::HashMap,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use gilrs::{Axis, Button, Event, EventType, Gamepad, GamepadId, Gilrs, MappingSource};
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

/// How long to wait for input before checking whether TV mode is still on.
const IDLE_WAIT: Duration = Duration::from_millis(250);
/// Pause after each snapshot, which caps the event rate (~120 Hz) when a stick
/// is being moved.
const MIN_GAP: Duration = Duration::from_millis(8);
/// How often an unchanged snapshot is sent again while a direction is held.
/// With `MIN_GAP` that's a delivery about every 40 ms, fine enough for the
/// frontend's 110 ms repeat interval.
const HELD_TICK: Duration = Duration::from_millis(30);
/// How far a stick must be pushed to count as a direction (`STICK_THRESHOLD`
/// in `input.ts`).
const STICK_HELD: f32 = 0.5;

/// What the native reader knows, as sent in `tv:pads`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    /// The reader is running. When it isn't (TV mode is off, or the platform
    /// has no controller support) the frontend falls back to the webview's
    /// Gamepad API.
    pub ok: bool,
    /// Every connected pad; empty when none is.
    pub pads: Vec<Pad>,
}

impl Snapshot {
    const OFF: Self = Self {
        ok: false,
        pads: Vec::new(),
    };
}

/// The latest snapshot, for `tv_pads`: the frontend may start listening after
/// the reader has already sent its first one.
static LATEST: Mutex<Snapshot> = Mutex::new(Snapshot::OFF);

pub fn latest() -> Snapshot {
    LATEST.lock().clone()
}

fn publish(app: &AppHandle, snapshot: Snapshot) {
    *LATEST.lock() = snapshot.clone();
    let _ = app.emit("tv:pads", &snapshot);
}

/// One pad as the frontend sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pad {
    /// Pressed state per button, in W3C standard order.
    pub buttons: Vec<bool>,
    /// Left stick x, y, right stick x, y; down and right are positive.
    pub axes: Vec<f32>,
}

/// Standard mapping button order: index `i` is the W3C standard button `i`.
const BUTTON_ORDER: [Button; 17] = [
    Button::South,
    Button::East,
    Button::West,
    Button::North,
    Button::LeftTrigger,
    Button::RightTrigger,
    Button::LeftTrigger2,
    Button::RightTrigger2,
    Button::Select,
    Button::Start,
    Button::LeftThumb,
    Button::RightThumb,
    Button::DPadUp,
    Button::DPadDown,
    Button::DPadLeft,
    Button::DPadRight,
    Button::Mode,
];

/// Pressed buttons in W3C standard order.
fn standard_buttons(is_pressed: impl Fn(Button) -> bool) -> Vec<bool> {
    BUTTON_ORDER.iter().map(|b| is_pressed(*b)).collect()
}

/// Stick axes in W3C standard order. gilrs reports up as positive, the web
/// reports it as negative, so the Y axes are flipped. Values are rounded to
/// two decimals so a jittery stick doesn't flood the frontend with changes.
fn standard_axes(lx: f32, ly: f32, rx: f32, ry: f32) -> Vec<f32> {
    let clean = |v: f32| {
        let r = (v * 100.0).round() / 100.0;
        // Avoids -0.0 after the flip.
        if r == 0.0 {
            0.0
        } else {
            r
        }
    };
    vec![clean(lx), clean(-ly), clean(rx), clean(-ry)]
}

/// Whether a d-pad direction or the left stick is held on any pad, which is
/// when the frontend needs a steady stream to repeat the move.
fn direction_held(pads: &[Pad]) -> bool {
    pads.iter().any(|p| {
        let dpad = (12..=15).any(|i| p.buttons.get(i).copied().unwrap_or(false));
        let stick = p.axes.iter().take(2).any(|v| v.abs() >= STICK_HELD);
        dpad || stick
    })
}

fn pads(gilrs: &Gilrs) -> Vec<Pad> {
    let mut pads: Vec<_> = gilrs.gamepads().collect();
    pads.sort_by_key(|(id, _)| usize::from(*id));
    pads.into_iter()
        .map(|(_, g)| Pad {
            buttons: standard_buttons(|b| g.is_pressed(b)),
            axes: standard_axes(
                g.value(Axis::LeftStickX),
                g.value(Axis::LeftStickY),
                g.value(Axis::RightStickX),
                g.value(Axis::RightStickY),
            ),
        })
        .collect()
}

/// Whether the reader should be running, and the thread that waits on it.
struct Reader {
    on: Mutex<bool>,
    changed: Condvar,
}

static READER: OnceLock<Reader> = OnceLock::new();

/// Turns native controller reading on or off. The thread starts the first
/// time it's needed and sleeps while TV mode is off.
pub fn set_enabled(app: &AppHandle, on: bool) {
    let mut first = false;
    let reader = READER.get_or_init(|| {
        first = true;
        Reader {
            on: Mutex::new(false),
            changed: Condvar::new(),
        }
    });
    *reader.on.lock() = on;
    reader.changed.notify_all();
    if first {
        let app = app.clone();
        let spawned = thread::Builder::new()
            .name("tv-gamepads".into())
            .spawn(move || run(&app, reader));
        if let Err(e) = spawned {
            log::warn!("Can't start the controller thread: {e}");
        }
    }
}

fn run(app: &AppHandle, reader: &Reader) {
    loop {
        {
            let mut on = reader.on.lock();
            while !*on {
                reader.changed.wait(&mut on);
            }
        }
        // Created here and dropped when TV mode ends, so the pads aren't held
        // open while nobody needs them.
        match Gilrs::new() {
            Ok(gilrs) => {
                log::info!("Native controller reader started");
                read(app, reader, gilrs);
                *LATEST.lock() = Snapshot::OFF;
                log::info!("Native controller reader stopped");
            }
            Err(e) => {
                log::warn!("Controllers unavailable natively: {e}");
                // The webview's Gamepad API may still work.
                publish(app, Snapshot::OFF);
                // Wait for the next time TV mode is turned on.
                let mut on = reader.on.lock();
                while *on {
                    reader.changed.wait(&mut on);
                }
            }
        }
    }
}

fn describe(id: GamepadId, pad: &Gamepad<'_>) -> String {
    let mapped = match pad.mapping_source() {
        MappingSource::SdlMappings => "mapped",
        MappingSource::Driver => "driver layout, no SDL mapping",
        MappingSource::None => "unmapped",
    };
    format!("{} (id {}, {mapped})", pad.name(), usize::from(id))
}

/// Logs pads coming and going. True if the set of pads changed.
fn track(gilrs: &Gilrs, names: &mut HashMap<usize, String>, ev: &Event) -> bool {
    let id = usize::from(ev.id);
    match ev.event {
        EventType::Connected => {
            if let Some(pad) = gilrs.connected_gamepad(ev.id) {
                let name = describe(ev.id, &pad);
                if names.insert(id, name.clone()).is_none() {
                    log::info!("Controller connected: {name}");
                }
            }
            true
        }
        EventType::Disconnected => {
            let name = names.remove(&id).unwrap_or_else(|| format!("id {id}"));
            log::info!("Controller disconnected: {name}");
            true
        }
        _ => false,
    }
}

fn read(app: &AppHandle, reader: &Reader, mut gilrs: Gilrs) {
    let mut names = HashMap::new();
    for (id, pad) in gilrs.gamepads() {
        let name = describe(id, &pad);
        log::info!("Controller found: {name}");
        names.insert(usize::from(id), name);
    }
    if names.is_empty() {
        log::info!("No controllers found yet");
    }

    // Always starts with a full snapshot, so the frontend never works from
    // what was held before the reader (re)started.
    let mut last = pads(&gilrs);
    let mut last_sent = Instant::now();
    publish(
        app,
        Snapshot {
            ok: true,
            pads: last.clone(),
        },
    );

    while *reader.on.lock() {
        // Returns as soon as something happens; the timeout bounds how long
        // it takes to notice that TV mode ended, and paces the repeats of a
        // held direction.
        let wait = if direction_held(&last) {
            HELD_TICK
        } else {
            IDLE_WAIT
        };
        let mut set_changed = false;
        if let Some(ev) = gilrs.next_event_blocking(Some(wait)) {
            set_changed |= track(&gilrs, &mut names, &ev);
        }
        while let Some(ev) = gilrs.next_event() {
            set_changed |= track(&gilrs, &mut names, &ev);
        }
        let now = pads(&gilrs);
        let repeat = direction_held(&now) && last_sent.elapsed() >= HELD_TICK;
        if set_changed || repeat || now != last {
            if !*reader.on.lock() {
                break;
            }
            publish(
                app,
                Snapshot {
                    ok: true,
                    pads: now.clone(),
                },
            );
            last = now;
            last_sent = Instant::now();
        }
        thread::sleep(MIN_GAP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_follow_the_standard_order() {
        for (i, button) in BUTTON_ORDER.iter().enumerate() {
            let held = standard_buttons(|b| b == *button);
            assert_eq!(held.len(), 17);
            for (j, pressed) in held.iter().enumerate() {
                assert_eq!(*pressed, i == j, "button {i} vs {j}");
            }
        }
    }

    #[test]
    fn names_the_buttons_the_frontend_uses() {
        // input.ts: 0 select, 1 back, 4/5 shoulders, 9 menu, 12-15 d-pad.
        let at = |b: Button| BUTTON_ORDER.iter().position(|x| *x == b).unwrap();
        assert_eq!(at(Button::South), 0);
        assert_eq!(at(Button::East), 1);
        assert_eq!(at(Button::LeftTrigger), 4);
        assert_eq!(at(Button::RightTrigger), 5);
        assert_eq!(at(Button::Start), 9);
        assert_eq!(at(Button::DPadUp), 12);
        assert_eq!(at(Button::DPadDown), 13);
        assert_eq!(at(Button::DPadLeft), 14);
        assert_eq!(at(Button::DPadRight), 15);
    }

    #[test]
    fn nothing_pressed_is_all_false() {
        assert!(standard_buttons(|_| false).iter().all(|p| !p));
    }

    #[test]
    fn stick_up_is_negative_on_the_web() {
        // gilrs: up is +1.
        let axes = standard_axes(0.0, 1.0, 0.0, -1.0);
        assert_eq!(axes, vec![0.0, -1.0, 0.0, 1.0]);
    }

    #[test]
    fn stick_x_is_kept() {
        let axes = standard_axes(-0.8, 0.0, 0.3, 0.0);
        assert_eq!(axes[0], -0.8);
        assert_eq!(axes[2], 0.3);
    }

    #[test]
    fn centered_stick_has_no_negative_zero() {
        let axes = standard_axes(0.0, 0.0, 0.0, 0.0);
        assert!(axes.iter().all(|v| v.is_sign_positive() && *v == 0.0));
    }

    fn pad(pressed: &[usize], axes: [f32; 4]) -> Pad {
        Pad {
            buttons: (0..17).map(|i| pressed.contains(&i)).collect(),
            axes: axes.to_vec(),
        }
    }

    #[test]
    fn an_idle_pad_holds_no_direction() {
        assert!(!direction_held(&[]));
        assert!(!direction_held(&[pad(&[], [0.0; 4])]));
        // Other buttons and the right stick don't repeat.
        assert!(!direction_held(&[pad(&[0, 4, 9], [0.0, 0.0, 1.0, -1.0])]));
    }

    #[test]
    fn dpad_buttons_hold_a_direction() {
        for b in 12..=15 {
            assert!(direction_held(&[pad(&[b], [0.0; 4])]), "button {b}");
        }
    }

    #[test]
    fn the_left_stick_holds_a_direction_past_the_threshold() {
        assert!(!direction_held(&[pad(&[], [0.49, -0.3, 0.0, 0.0])]));
        assert!(direction_held(&[pad(&[], [0.5, 0.0, 0.0, 0.0])]));
        assert!(direction_held(&[pad(&[], [0.0, -0.9, 0.0, 0.0])]));
    }

    #[test]
    fn any_pad_can_hold_a_direction() {
        let pads = [pad(&[], [0.0; 4]), pad(&[13], [0.0; 4])];
        assert!(direction_held(&pads));
    }

    #[test]
    fn jitter_is_rounded_away() {
        let a = standard_axes(0.501, 0.0, 0.0, 0.0);
        let b = standard_axes(0.5004, 0.0, 0.0, 0.0);
        assert_eq!(a, b);
    }
}
