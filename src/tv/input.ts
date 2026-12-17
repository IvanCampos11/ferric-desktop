// Gamepad input as actions: which buttons mean what, and key repeat for held
// directions. Pure logic (no browser APIs) so it's testable with Node;
// `gamepad.ts` polls the Gamepad API and feeds snapshots in.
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
