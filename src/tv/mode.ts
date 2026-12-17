// Entering and leaving TV mode.

import { ipc } from '../lib/ipc';
import { app } from '../lib/state.svelte';

export async function enterTv() {
  if (app.tv) return;
  app.tv = true;
  try {
    await ipc.tvFullscreen(true);
  } catch {
    // Still usable in a window.
  }
}

export async function exitTv() {
  if (!app.tv) return;
  app.tv = false;
  try {
    await ipc.tvFullscreen(false);
  } catch {
    // Nothing to undo.
  }
}
