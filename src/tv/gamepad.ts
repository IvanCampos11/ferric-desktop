// Polls the Gamepad API once per frame and reports actions. Mapping and key
// repeat live in input.ts.

import { heldActions, Repeater, type Action, type PadState } from './input';

function readPads(): PadState[] {
  const pads = navigator.getGamepads ? navigator.getGamepads() : [];
  const out: PadState[] = [];
  for (const p of pads) {
    // Pads without the standard layout have arbitrary button numbers; only
    // their stick and the first buttons are guessed at.
    if (!p || !p.connected) continue;
    out.push({ buttons: p.buttons.map((b) => b.pressed), axes: p.axes });
  }
  return out;
}

/**
 * Starts polling. `onAction` gets each press; `accepting()` returning false
 * pauses input (e.g. while a game has the controller). Returns a stop function.
 */
export function pollGamepads(onAction: (a: Action) => void, accepting: () => boolean): () => void {
  const repeater = new Repeater();
  let frame = 0;
  let paused = false;

  const tick = (now: number) => {
    frame = requestAnimationFrame(tick);
    const held = heldActions(readPads());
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
  return () => cancelAnimationFrame(frame);
}
