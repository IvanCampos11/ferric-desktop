//! Reads controllers for TV mode natively, so they work when the webview
//! doesn't see them.
//!
//! The webview's Gamepad API only reports input while its window is the
//! active one, and on Linux a game that just exited often leaves Ferric's
//! window without focus (compositors won't let an app take it back). Some
//! WebKitGTK builds have no gamepad support at all. So while TV mode is on, a
//! background thread reads the pads with `gilrs` and emits `tv:pads`, a
//! snapshot of every connected pad in the W3C "standard" layout the frontend
//! already understands (`src/tv/input.ts`). Snapshots are only sent when
//! something changed.

use std::{sync::OnceLock, thread, time::Duration};

use gilrs::{Axis, Button, Gilrs};
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use tauri::{AppHandle, Emitter};

/// How long to wait for input before checking whether TV mode is still on.
const IDLE_WAIT: Duration = Duration::from_millis(250);
/// Pause after each snapshot, which caps the event rate (~120 Hz) when a stick
/// is being moved.
const MIN_GAP: Duration = Duration::from_millis(8);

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

fn snapshot(gilrs: &Gilrs) -> Vec<Pad> {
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
            Ok(gilrs) => read(app, reader, gilrs),
            Err(e) => {
                log::warn!("Controllers unavailable natively: {e}");
                // The webview's Gamepad API may still work; wait for the next
                // time TV mode is turned on.
                let mut on = reader.on.lock();
                while *on {
                    reader.changed.wait(&mut on);
                }
            }
        }
    }
}

fn read(app: &AppHandle, reader: &Reader, mut gilrs: Gilrs) {
    let mut last: Option<Vec<Pad>> = None;
    while *reader.on.lock() {
        // Returns as soon as something happens; the timeout only bounds how
        // long it takes to notice that TV mode ended.
        if gilrs.next_event_blocking(Some(IDLE_WAIT)).is_none() && last.is_some() {
            continue;
        }
        while gilrs.next_event().is_some() {}
        let now = snapshot(&gilrs);
        if last.as_ref() != Some(&now) {
            if !*reader.on.lock() {
                break;
            }
            let _ = app.emit("tv:pads", &now);
            last = Some(now);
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

    #[test]
    fn jitter_is_rounded_away() {
        let a = standard_axes(0.501, 0.0, 0.0, 0.0);
        let b = standard_axes(0.5004, 0.0, 0.0, 0.0);
        assert_eq!(a, b);
    }
}
