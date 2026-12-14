// Library sort and filter choices, remembered in localStorage.

import { isConsole } from './format';
import type { GameEntry } from './types';

export type SortBy = 'name' | 'recent' | 'added' | 'size';
export type FilterBy = 'all' | 'installed' | 'updates' | 'pc' | 'consoles';

export const sortOptions: { value: SortBy; label: string }[] = [
  { value: 'name', label: 'Name' },
  { value: 'recent', label: 'Recently played' },
  { value: 'added', label: 'Recently added' },
  { value: 'size', label: 'Size' },
];

export const filterOptions: { value: FilterBy; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'installed', label: 'Installed' },
  { value: 'updates', label: 'Updates available' },
  { value: 'pc', label: 'PC' },
  { value: 'consoles', label: 'Consoles' },
];

const SORT_KEY = 'library.sort';
const FILTER_KEY = 'library.filter';

function read<T extends string>(key: string, allowed: { value: T }[], fallback: T): T {
  try {
    const v = localStorage.getItem(key);
    return allowed.some((o) => o.value === v) ? (v as T) : fallback;
  } catch {
    return fallback;
  }
}

function write(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Storage unavailable: the choice just isn't remembered.
  }
}

export const loadSort = () => read<SortBy>(SORT_KEY, sortOptions, 'name');
export const loadFilter = () => read<FilterBy>(FILTER_KEY, filterOptions, 'all');
export const saveSort = (v: SortBy) => write(SORT_KEY, v);
export const saveFilter = (v: FilterBy) => write(FILTER_KEY, v);

export const titleOf = (g: GameEntry) => g.game.title ?? g.game.slug ?? g.game.id;

/** The platform of what's installed, else of what an install would pick. */
export function platformOf(g: GameEntry): string | null {
  return (
    g.installed?.version?.platform ??
    g.installed?.pending_target?.platform ??
    g.target?.platform ??
    g.game.versions[0]?.platform ??
    null
  );
}

export function matches(g: GameEntry, filter: FilterBy): boolean {
  const platform = platformOf(g);
  switch (filter) {
    case 'installed':
      return !!g.installed;
    case 'updates':
      return g.status === 'update_available';
    case 'pc':
      return !!platform && !isConsole(platform);
    case 'consoles':
      return !!platform && isConsole(platform);
    default:
      return true;
  }
}

const time = (iso: string | null | undefined) => {
  const t = iso ? Date.parse(iso) : NaN;
  return Number.isNaN(t) ? -Infinity : t;
};

const byName = (a: GameEntry, b: GameEntry) =>
  titleOf(a).localeCompare(titleOf(b), undefined, { sensitivity: 'base' });

/** A copy of `games` in the chosen order; ties fall back to the name. */
export function sorted(games: GameEntry[], by: SortBy): GameEntry[] {
  const key: (g: GameEntry) => number =
    by === 'recent'
      ? (g) => time(g.game.playtime?.last_played_at)
      : by === 'added'
        ? (g) => time(g.added_at)
        : by === 'size'
          ? (g) => g.size
          : () => 0;
  return [...games].sort((a, b) => {
    const ka = key(a);
    const kb = key(b);
    return ka === kb ? byName(a, b) : kb > ka ? 1 : -1;
  });
}

/** Installed games with an update waiting. */
export const withUpdates = (games: GameEntry[]) => games.filter((g) => g.status === 'update_available');
