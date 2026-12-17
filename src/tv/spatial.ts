// Spatial focus navigation: given where focus is and where everything else
// is, which element does a D-pad press move to? Pure geometry, no DOM, so it
// can be tested on its own (tests/spatial.test.ts). `focus.ts` feeds it
// element rectangles.
//
// No imports here: the tests run this file directly with Node.

export type Dir = 'up' | 'down' | 'left' | 'right';

export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface Candidate<K> {
  key: K;
  rect: Rect;
}

const horizontal = (dir: Dir) => dir === 'left' || dir === 'right';

/** Length of the overlap of [a0, a1] and [b0, b1], or minus the gap between them. */
function overlap(a0: number, a1: number, b0: number, b1: number): number {
  return Math.min(a1, b1) - Math.max(a0, b0);
}

interface Scored<K> {
  key: K;
  /** Gap along the direction of travel (0 when touching or overlapping). */
  primary: number;
  /** Gap across the direction of travel (0 when the two line up). */
  cross: number;
  /** Distance between centres across the direction of travel. */
  offset: number;
}

function score<K>(from: Rect, c: Candidate<K>, dir: Dir): Scored<K> | null {
  const r = c.rect;
  const fcx = from.left + from.width / 2;
  const fcy = from.top + from.height / 2;
  const cx = r.left + r.width / 2;
  const cy = r.top + r.height / 2;
  let primary: number;
  switch (dir) {
    case 'right':
      if (cx <= fcx + 0.5) return null;
      primary = r.left - (from.left + from.width);
      break;
    case 'left':
      if (cx >= fcx - 0.5) return null;
      primary = from.left - (r.left + r.width);
      break;
    case 'down':
      if (cy <= fcy + 0.5) return null;
      primary = r.top - (from.top + from.height);
      break;
    case 'up':
      if (cy >= fcy - 0.5) return null;
      primary = from.top - (r.top + r.height);
      break;
  }
  const across = horizontal(dir)
    ? overlap(from.top, from.top + from.height, r.top, r.top + r.height)
    : overlap(from.left, from.left + from.width, r.left, r.left + r.width);
  return {
    key: c.key,
    primary: Math.max(0, primary),
    cross: Math.max(0, -across),
    offset: horizontal(dir) ? Math.abs(cy - fcy) : Math.abs(cx - fcx),
  };
}

/**
 * The candidate to move to from `from` in `dir`, or null if there's none.
 *
 * Left and right stay on the same line: only candidates that overlap `from`
 * vertically count, so the end of a row is the end. Up and down go to the
 * nearest line in that direction, even if nothing in it lines up exactly
 * (moving down from the end of a long row lands on the end of a short one).
 * Within the nearest line, the best aligned candidate wins.
 *
 * Candidates with the same rectangle as `from` (the focused element itself)
 * are skipped.
 */
export function findNext<K>(from: Rect, dir: Dir, candidates: readonly Candidate<K>[]): K | null {
  let scored: Scored<K>[] = [];
  for (const c of candidates) {
    if (sameRect(c.rect, from) || c.rect.width <= 0 || c.rect.height <= 0) continue;
    const s = score(from, c, dir);
    if (s) scored.push(s);
  }
  if (horizontal(dir)) scored = scored.filter((s) => s.cross === 0);
  if (!scored.length) return null;

  // The nearest line: everything within half the focused element's size of
  // the closest candidate along the direction of travel.
  const nearest = Math.min(...scored.map((s) => s.primary));
  const band = Math.max(8, (horizontal(dir) ? from.width : from.height) / 2);
  const line = scored.filter((s) => s.primary <= nearest + band);

  line.sort((a, b) => a.cross - b.cross || a.offset - b.offset || a.primary - b.primary);
  return line[0].key;
}

function sameRect(a: Rect, b: Rect): boolean {
  return a.left === b.left && a.top === b.top && a.width === b.width && a.height === b.height;
}

/** The candidate nearest the top-left corner: where focus goes when nothing has it. */
export function first<K>(candidates: readonly Candidate<K>[]): K | null {
  let best: Candidate<K> | null = null;
  for (const c of candidates) {
    if (c.rect.width <= 0 || c.rect.height <= 0) continue;
    if (!best || c.rect.top < best.rect.top - 0.5 || (Math.abs(c.rect.top - best.rect.top) <= 0.5 && c.rect.left < best.rect.left)) {
      best = c;
    }
  }
  return best ? best.key : null;
}
