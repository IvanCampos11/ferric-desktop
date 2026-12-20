// Reads the controllers and reports actions. Mapping, key repeat and choosing
// between the pad sources live in input.ts.
//
// Nothing here depends on the webview drawing frames: WebKitGTK stops
// `requestAnimationFrame` for a window that isn't the active one, which is
// what Ferric is after a game exits and the compositor doesn't hand focus
// back. Instead the `tv:pads` events from Rust drive everything. Rust sends
// the whole state of every pad on each change, and again every few
// milliseconds while a direction is held, so key repeat works off those
// deliveries and their `performance.now()` times.
//
// The webview's own Gamepad API is a fallback for when the native reader isn't
// running or sees no pads; it's polled on a timer then, and never alongside
// the native pads (they'd be the same hardware twice).

import { ipc, on, type NativePads } from '../lib/ipc';
import {
  chooseSource,
  padSetChanged,
  PadInput,
  webviewPads,
  type Action,
  type NativeSnapshot,
  type PadSource,
  type PadState,
  type WebPad,
} from './input';

/** How often the webview's pads are read when the native reader has none. */
const WEBVIEW_POLL_MS = 16;

function readWebview(): { pads: WebPad[]; ids: string[] } {
  const list = navigator.getGamepads ? navigator.getGamepads() : [];
  const pads: WebPad[] = [];
  const ids: string[] = [];
  for (const p of list) {
    if (!p || !p.connected) continue;
    pads.push({
      mapping: p.mapping,
      buttons: p.buttons.map((b) => b.pressed),
      axes: Array.from(p.axes),
    });
    ids.push(`${p.id} (mapping '${p.mapping}')`);
  }
  return { pads, ids };
}

/**
 * Starts listening. `onAction` gets each press; `accepting()` returning false
 * pauses input (e.g. while a game has the controller). Returns a stop function.
 */
export function pollGamepads(onAction: (a: Action) => void, accepting: () => boolean): () => void {
  const input = new PadInput();
  let stopped = false;
  let native: NativeSnapshot | null = null;
  let source: PadSource = 'webview';
  let timer: ReturnType<typeof setTimeout> | undefined;
  let webCount = 0;
  const reported = new Set<string>();

  const feed = (pads: readonly PadState[]) => {
    for (const a of input.feed(pads, performance.now(), accepting())) onAction(a);
  };

  const pollWebview = () => {
    if (stopped || source !== 'webview') return;
    timer = setTimeout(pollWebview, WEBVIEW_POLL_MS);
    const { pads, ids } = readWebview();
    const mapped = webviewPads(pads);
    if (pads.length !== webCount) {
      webCount = pads.length;
      input.reset(mapped);
      // The webview has a pad the native reader doesn't: worth knowing when
      // the controller turns out not to work.
      if (native?.ok) {
        for (const id of ids) {
          if (reported.has(id)) continue;
          reported.add(id);
          ipc.tvLog(`the webview sees ${id} but the native reader sees no controllers`).catch(() => {});
        }
      }
      return;
    }
    feed(mapped);
  };

  const use = (next: PadSource) => {
    if (next === source) return;
    source = next;
    clearTimeout(timer);
    timer = undefined;
    webCount = 0;
    if (next === 'webview') pollWebview();
  };

  const receive = (snap: NativePads) => {
    if (stopped) return;
    const changed = padSetChanged(native, snap);
    native = snap;
    use(chooseSource(snap));
    if (source !== 'native') return;
    // A pad came or went (or the reader restarted): what was held before
    // doesn't carry over, so a missed release can't leave a direction stuck.
    if (changed) input.reset(snap.pads);
    else feed(snap.pads);
  };

  const unlisten = on('tv:pads', receive);
  // The reader may have said its piece before the listener was in place.
  unlisten
    .then(() => (native ? undefined : ipc.tvPads().then((snap) => !native && receive(snap))))
    .catch(() => {});
  // Until the native reader reports pads, the webview's are all there is.
  pollWebview();

  return () => {
    stopped = true;
    clearTimeout(timer);
    unlisten.then((fn) => fn()).catch(() => {});
  };
}
