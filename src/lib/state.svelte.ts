// App-wide reactive state. Components read and mutate `app` directly;
// anything that needs real logic belongs in Rust.

import { errorMessage, isUnauthorized } from './ipc';
import type {
  ActiveDownload,
  AppInfo,
  ProblemEntry,
  Session,
  UpdateInfo,
  UpdateProgress,
  UploadProgress,
} from './types';

export type View = 'library' | 'game' | 'downloads' | 'uploads' | 'settings';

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
  /** Live progress of running uploads, by id, from `uploads:progress`. */
  uploads: {} as Record<string, UploadProgress>,
  /** Bumped when an upload ends so the upload list re-fetches. */
  uploadTick: 0,
  /** Bumped on `library:changed` so views re-fetch. */
  libraryTick: 0,
  toasts: [] as Toast[],
  /** A newer Ferric, from `update:available` or Settings → Check for updates. */
  update: null as UpdateInfo | null,
  /** Set while an update downloads; the app restarts when it's done. */
  updateProgress: null as UpdateProgress | null,
  /** The user chose "Later" for this version: hide the banner until the next one. */
  updateDismissed: null as string | null,
  /** Set by Ctrl/Cmd+F; the library focuses its search box and clears it. */
  focusSearch: false,
  /** A game to start as soon as its page opens (Play from the context menu). */
  autoPlay: null as string | null,
  /** The fullscreen, controller-driven TV mode is showing (src/tv). */
  tv: false,
  /** The latest problem (game closed right after starting...), until dismissed. */
  problem: null as ProblemEntry | null,
  /** Bumped on `problems:changed` so the Settings list re-fetches. */
  problemsTick: 0,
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
