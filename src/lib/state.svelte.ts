// App-wide reactive state. Components read and mutate `app` directly;
// anything that needs real logic belongs in Rust.

import { errorMessage, isUnauthorized } from './ipc';
import type { ActiveDownload, AppInfo, Session } from './types';

export type View = 'library' | 'game' | 'downloads' | 'settings';

export interface Toast {
  id: number;
  text: string;
  error: boolean;
}

export const app = $state({
  info: null as AppInfo | null,
  session: null as Session | null,
  view: 'library' as View,
  gameId: null as string | null,
  /** Latest progress of the active download, from `downloads:progress`. */
  download: null as ActiveDownload | null,
  /** Bumped on `library:changed` so views re-fetch. */
  libraryTick: 0,
  toasts: [] as Toast[],
});

let toastId = 0;

export function toast(text: string, error = false) {
  const id = ++toastId;
  app.toasts.push({ id, text, error });
  setTimeout(() => {
    app.toasts = app.toasts.filter((t) => t.id !== id);
  }, error ? 8000 : 4000);
}

/** Runs an action and shows its error as a toast. Revoked tokens send the user to pairing. */
export async function attempt<T>(fn: () => Promise<T>): Promise<T | undefined> {
  try {
    return await fn();
  } catch (e) {
    if (isUnauthorized(e)) signedOut();
    toast(errorMessage(e), true);
    return undefined;
  }
}

export function signedOut() {
  if (app.session) app.session = { ...app.session, signed_in: false, me: null };
}

export function openGame(id: string) {
  app.gameId = id;
  app.view = 'game';
}

/** Artwork goes through the `ferric://` protocol so Rust can add auth and cache it. */
export function assetUrl(path: string | null | undefined): string | null {
  if (!path || !app.info || !path.startsWith('/assets/')) return null;
  return app.info.asset_base + path;
}
