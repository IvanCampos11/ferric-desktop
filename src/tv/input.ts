// Gamepad input as actions: which buttons mean what, key repeat for held
// directions, and which of the pad sources to believe. Pure logic (no browser
// APIs) so it's testable with Node; `gamepad.ts` reads the pads and feeds
// snapshots in.
//
// No imports here: the tests run this file directly with Node.

export type Action =
  | 'up'
  | 'down'
  | 'left'
  | 'right'
  | 'select'
  | 'back'
  | 'menu'
  | 'prevRow'
  | 'nextRow';

/** One pad's state, as read from `navigator.getGamepads()`. */
export interface PadState {
  /** Pressed state per button index (W3C "standard" mapping). */
  buttons: readonly boolean[];
  axes: readonly number[];
}

/** One pad as the webview's Gamepad API reports it. */
export interface WebPad extends PadState {
  /** `'standard'` when the buttons follow the W3C layout, else `''`. */
  mapping: string;
}

/** What the native reader (`gamepad.rs`) last reported. */
export interface NativeSnapshot {
  /** The reader is running; if not, only the webview's pads are available. */
  ok: boolean;
  pads: readonly PadState[];
}

export type PadSource = 'native' | 'webview';

/**
 * Where to read pads from. The native reader wins whenever it sees a pad, and
 * the webview's pads are then ignored altogether: they'd be the same hardware
 * a second time, on a different clock and sometimes with different button
 * numbers.
 */
export function chooseSource(native: NativeSnapshot | null): PadSource {
  return native && native.ok && native.pads.length > 0 ? 'native' : 'webview';
}

/**
 * The webview's pads as input. Only pads with the standard mapping have the
 * buttons we expect; for any other the button numbers mean anything (one of
 * them could be Start), so just the left stick is used.
 */
export function webviewPads(pads: readonly WebPad[]): PadState[] {
  return pads.map((p) =>
    p.mapping === 'standard'
      ? { buttons: p.buttons, axes: p.axes }
      : { buttons: [], axes: p.axes.slice(0, 2) },
  );
}

/** Whether pads came or went, or the reader started or stopped. */
export function padSetChanged(prev: NativeSnapshot | null, next: NativeSnapshot): boolean {
  return !prev || prev.ok !== next.ok || prev.pads.length !== next.pads.length;
}

/** Standard mapping button indexes. */
const BUTTONS: Record<number, Action> = {
  0: 'select', // A / Cross
  1: 'back', // B / Circle
  4: 'prevRow', // LB / L1
  5: 'nextRow', // RB / R1
  9: 'menu', // Start / Options / ☰
  12: 'up',
  13: 'down',
  14: 'left',
  15: 'right',
};

/** How far the left stick must be pushed to count as a direction. */
export const STICK_THRESHOLD = 0.5;

/** Actions currently held on any of the pads. */
export function heldActions(pads: readonly PadState[]): Set<Action> {
  const held = new Set<Action>();
  for (const pad of pads) {
    pad.buttons.forEach((pressed, i) => {
      const a = BUTTONS[i];
      if (pressed && a) held.add(a);
    });
    const x = pad.axes[0] ?? 0;
    const y = pad.axes[1] ?? 0;
    // Only the dominant axis counts, so a diagonal push moves one way.
    if (Math.max(Math.abs(x), Math.abs(y)) >= STICK_THRESHOLD) {
      if (Math.abs(x) > Math.abs(y)) held.add(x < 0 ? 'left' : 'right');
      else held.add(y < 0 ? 'up' : 'down');
    }
  }
  return held;
}

const REPEATS: ReadonlySet<Action> = new Set(['up', 'down', 'left', 'right']);

/**
 * Turns held actions into presses. Every action fires once when first held;
 * directions held longer fire again after `delay` ms and then every
 * `interval` ms, like a held keyboard key.
 */
export class Repeater {
  private since = new Map<Action, { start: number; last: number }>();
  readonly delay: number;
  readonly interval: number;

  constructor(delay = 400, interval = 110) {
    this.delay = delay;
    this.interval = interval;
  }

  update(held: ReadonlySet<Action>, now: number): Action[] {
    const fired: Action[] = [];
    for (const a of [...this.since.keys()]) {
      if (!held.has(a)) this.since.delete(a);
    }
    for (const a of held) {
      const t = this.since.get(a);
      if (!t) {
        this.since.set(a, { start: now, last: now });
        fired.push(a);
      } else if (REPEATS.has(a) && now - t.start >= this.delay && now - t.last >= this.interval) {
        t.last = now;
        fired.push(a);
      }
    }
    return fired;
  }

  /** Forget what's held, e.g. after the window lost focus. */
  reset(held: ReadonlySet<Action> = new Set()) {
    this.since.clear();
    // Buttons still down when input resumes don't fire until released.
    for (const a of held) this.since.set(a, { start: Infinity, last: Infinity });
  }
}

/**
 * Feeds readings through a [Repeater], with a pause: while input isn't
 * accepted (a game has the controller) readings are only remembered, and what
 * was held before input resumes doesn't count as a new press.
 */
export class PadInput {
  private repeater = new Repeater();
  private prev: ReadonlySet<Action> = new Set();
  private paused = false;

  /** One reading of every pad at time `now`; returns the presses. */
  feed(pads: readonly PadState[], now: number, accepting: boolean): Action[] {
    const held = heldActions(pads);
    let fired: Action[] = [];
    if (!accepting) {
      this.paused = true;
    } else {
      if (this.paused) {
        this.repeater.reset(this.prev);
        this.paused = false;
      }
      fired = this.repeater.update(held, now);
    }
    this.prev = held;
    return fired;
  }

  /** The pads or their source changed: whatever is held waits for a release. */
  reset(pads: readonly PadState[]) {
    this.prev = heldActions(pads);
    this.repeater.reset(this.prev);
  }
}

/** Keyboard keys TV mode handles, as actions. */
export function keyAction(key: string): Action | null {
  switch (key) {
    case 'ArrowUp':
      return 'up';
    case 'ArrowDown':
      return 'down';
    case 'ArrowLeft':
      return 'left';
    case 'ArrowRight':
      return 'right';
    case 'Enter':
      return 'select';
    case 'Escape':
    case 'Backspace':
      return 'back';
    case 'PageUp':
      return 'prevRow';
    case 'PageDown':
      return 'nextRow';
    case 'F1':
    case 'ContextMenu':
      return 'menu';
    default:
      return null;
  }
}
