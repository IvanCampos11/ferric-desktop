// Moves focus between TV mode's focusable elements with spatial.ts.
//
// Focusable elements carry `data-tv`. Focus stays inside the last open
// `[data-tv-scope]` (a dialog or the menu), else the TV root.

import { findNext, first, type Candidate, type Dir } from './spatial';

export const reducedMotion = () =>
  typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;

function scope(): HTMLElement | null {
  const scopes = document.querySelectorAll<HTMLElement>('[data-tv-scope]');
  return scopes.length ? scopes[scopes.length - 1] : null;
}

function focusables(root: HTMLElement): HTMLElement[] {
  return [...root.querySelectorAll<HTMLElement>('[data-tv]')].filter(
    (el) => !(el as HTMLButtonElement).disabled && el.closest('[data-tv-scope]') === root,
  );
}

function candidates(els: HTMLElement[]): Candidate<HTMLElement>[] {
  return els.map((el) => {
    const r = el.getBoundingClientRect();
    return { key: el, rect: { left: r.left, top: r.top, width: r.width, height: r.height } };
  });
}

export function focusEl(el: HTMLElement) {
  el.focus({ preventScroll: true });
  el.scrollIntoView({
    block: 'nearest',
    inline: 'center',
    behavior: reducedMotion() ? 'auto' : 'smooth',
  });
}

/** The focused element if it belongs to the current scope. */
function current(root: HTMLElement): HTMLElement | null {
  const el = document.activeElement as HTMLElement | null;
  return el && el.hasAttribute('data-tv') && el.closest('[data-tv-scope]') === root ? el : null;
}

/** Moves focus one step. Returns false if there was nowhere to go. */
export function move(dir: Dir): boolean {
  const root = scope();
  if (!root) return false;
  const els = focusables(root);
  const from = current(root);
  if (!from) return focusFirst();
  const r = from.getBoundingClientRect();
  const next = findNext({ left: r.left, top: r.top, width: r.width, height: r.height }, dir, candidates(els));
  if (!next) return false;
  focusEl(next);
  return true;
}

/** Focuses `[data-tv-default]` in the current scope, else the top-left element. */
export function focusFirst(): boolean {
  const root = scope();
  if (!root) return false;
  const els = focusables(root);
  const el = els.find((e) => e.hasAttribute('data-tv-default')) ?? first(candidates(els));
  if (!el) return false;
  focusEl(el);
  return true;
}

/** Focuses the element with this id, falling back to the default one. */
export function focusId(id: string | null): boolean {
  const el = id ? document.getElementById(id) : null;
  if (el && el.hasAttribute('data-tv') && !(el as HTMLButtonElement).disabled) {
    focusEl(el);
    return true;
  }
  return focusFirst();
}

/** Makes sure something in the current scope has focus. */
export function ensureFocus() {
  const root = scope();
  if (root && !current(root)) focusFirst();
}

/** Clicks the focused element. */
export function activate(): boolean {
  const root = scope();
  const el = root && current(root);
  if (!el) return focusFirst();
  el.click();
  return true;
}

/** Jumps to the first element of the previous or next row (`[data-tv-row]`). */
export function jumpRow(delta: -1 | 1): boolean {
  const root = scope();
  if (!root) return false;
  const rows = [...root.querySelectorAll<HTMLElement>('[data-tv-row]')];
  if (!rows.length) return false;
  const from = current(root);
  const at = from ? rows.findIndex((r) => r.contains(from)) : -1;
  const target = rows[Math.max(0, Math.min(rows.length - 1, at + delta))];
  if (!target || (at >= 0 && rows[at] === target)) return false;
  const els = focusables(root).filter((el) => target.contains(el));
  if (!els.length) return false;
  focusEl(els[0]);
  return true;
}
