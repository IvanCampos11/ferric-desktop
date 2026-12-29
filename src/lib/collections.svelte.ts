// Favourites and collections as the UI sees them. Rust owns the rules, the
// offline queue and the sync (src-tauri/src/collections).

import { ipc, on } from './ipc';
import { attempt, toast } from './state.svelte';
import type { Collection, CollectionsView } from './types';

export const FAVOURITES = 'favourites';

export const collections = $state({ view: null as CollectionsView | null });

let listening = false;

/** Reads what's known, then asks the server. Safe to call again. */
export async function loadCollections() {
  if (!listening) {
    listening = true;
    on('collections:changed', () => apply(() => ipc.collections()));
    on('collections:problem', (message) => toast(message, true));
  }
  await apply(() => ipc.collections());
  await apply(() => ipc.collectionsSync());
}

/** Runs a command that answers with the new lists. False when it failed. */
async function apply(fn: () => Promise<CollectionsView>): Promise<boolean> {
  const view = await attempt(fn);
  if (view) collections.view = view;
  return !!view;
}

/** Empty when the server doesn't have the feature. */
export const lists = (): Collection[] => (collections.view?.supported ? collections.view.collections : []);

export const isMember = (id: string, gameId: string) =>
  lists().some((c) => c.id === id && c.game_ids.includes(gameId));

export const listName = (c: Collection) => (c.id === FAVOURITES ? 'Favourites' : c.name);

export const setMember = (id: string, gameId: string, member: boolean) =>
  apply(() => ipc.collectionSetGame(id, gameId, member));
export const createCollection = (name: string, gameId: string | null = null) =>
  apply(() => ipc.collectionCreate(name, gameId));
export const renameCollection = (id: string, name: string) => apply(() => ipc.collectionRename(id, name));
export const deleteCollection = (id: string) => apply(() => ipc.collectionDelete(id));
