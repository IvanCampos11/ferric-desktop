// Polls the Gamepad API once per frame and reports actions. Mapping and key
// repeat live in input.ts.
//
// Pads come from two places: the webview's Gamepad API, and the `tv:pads`
// event from Rust. WebKitGTK only feeds the first while Ferric's window is
// the active one (not the case after a game exits and the compositor won't
// give focus back), and some builds have no Gamepad API at all, so the native
// reader is what keeps the controller working. A pad seen by both counts
// once: held actions are a union.

import { on, type NativePad } from '../lib/ipc';
import { heldActions, Repeater, type Action, type PadState } from './input';

function readPads(native: readonly NativePad[]): PadState[] {
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  const out: PadState[] = [];
  for (const p of pads) {
    // Pads without the standard layout have arbitrary button numbers; only
    // their stick and the first buttons are guessed at.
    if (!p || !p.connected) continue;
    out.push({ buttons: p.buttons.map((b) => b.pressed), axes: p.axes });
  }
  return out.concat(native);
}

/**
 * Starts polling. `onAction` gets each press; `accepting()` returning false
 * pauses input (e.g. while a game has the controller). Returns a stop function.
 */
export function pollGamepads(onAction: (a: Action) => void, accepting: () => boolean): () => void {
  const repeater = new Repeater();
  let frame = 0;
  let paused = false;
  // The latest snapshot from Rust; it only sends when something changes.
  let native: NativePad[] = [];
  const unlisten = on('tv:pads', (pads) => (native = pads));
  // Without the native events the webview's pads still work.
  unlisten.catch(() => {});

  const tick = (now: number) => {
    frame = requestAnimationFrame(tick);
    const held = heldActions(readPads(native));
    if (!accepting()) {
      paused = true;
      return;
    }
    if (paused) {
      // Whatever was held while paused (pressed for the game) doesn't count.
      repeater.reset(held);
      paused = false;
      return;
    }
    for (const a of repeater.update(held, now)) onAction(a);
  };
  frame = requestAnimationFrame(tick);
  return () => {
    cancelAnimationFrame(frame);
    unlisten.then((fn) => fn()).catch(() => {});
  };
}
