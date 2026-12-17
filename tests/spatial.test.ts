// Run with `npm test` (Node's built-in test runner).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findNext, first, type Candidate, type Rect } from '../src/tv/spatial.ts';

const rect = (left: number, top: number, width = 100, height = 150): Rect => ({ left, top, width, height });

/** Rows of tiles: `rows[r]` tiles in row r, 120px apart, rows 200px apart. */
function grid(rows: number[], x0 = 0): Candidate<string>[] {
  const out: Candidate<string>[] = [];
  rows.forEach((n, r) => {
    for (let c = 0; c < n; c++) out.push({ key: `${r}:${c}`, rect: rect(x0 + c * 120, r * 200) });
  });
  return out;
}

const at = (cands: Candidate<string>[], key: string) => cands.find((c) => c.key === key)!.rect;

test('moves left and right along a row', () => {
  const g = grid([5]);
  assert.equal(findNext(at(g, '0:2'), 'right', g), '0:3');
  assert.equal(findNext(at(g, '0:2'), 'left', g), '0:1');
});

test('stops at the ends of a row', () => {
  const g = grid([3, 5]);
  assert.equal(findNext(at(g, '0:2'), 'right', g), null);
  assert.equal(findNext(at(g, '0:0'), 'left', g), null);
});

test('moves between rows to the tile that lines up', () => {
  const g = grid([5, 5, 5]);
  assert.equal(findNext(at(g, '1:3'), 'down', g), '2:3');
  assert.equal(findNext(at(g, '1:3'), 'up', g), '0:3');
});

test('stops at the first and last row', () => {
  const g = grid([4, 4]);
  assert.equal(findNext(at(g, '0:1'), 'up', g), null);
  assert.equal(findNext(at(g, '1:1'), 'down', g), null);
});

test('goes to the next row even when it is shorter, not past it', () => {
  // Row 1 has two tiles; from the end of row 0 down lands on row 1's last
  // tile, not on row 2's tile that lines up better.
  const g = grid([6, 2, 6]);
  assert.equal(findNext(at(g, '0:5'), 'down', g), '1:1');
  assert.equal(findNext(at(g, '2:5'), 'up', g), '1:1');
});

test('lines up with tiles scrolled off to the side', () => {
  // Row 1 is scrolled left: its tiles start far left of the screen.
  const top = grid([5]);
  const below = [0, 1, 2, 3, 4, 5, 6, 7].map((c) => ({ key: `1:${c}`, rect: rect(-480 + c * 120, 200) }));
  const all = [...top, ...below];
  // Tile 0:2 sits at x=240; row 1's tile at x=240 is index 6.
  assert.equal(findNext(at(all, '0:2'), 'down', all), '1:6');
});

test('prefers overlap, then the closest centre', () => {
  const from = rect(100, 0, 200, 50);
  const cands = [
    { key: 'off', rect: rect(320, 100, 100, 50) },
    { key: 'left', rect: rect(60, 100, 100, 50) },
    { key: 'centre', rect: rect(170, 100, 60, 50) },
  ];
  assert.equal(findNext(from, 'down', cands), 'centre');
});

test('moves from a wide button down into a row of tiles', () => {
  const button = rect(0, 0, 400, 50);
  const tiles = grid([4]).map((c) => ({ ...c, rect: { ...c.rect, top: 120 } }));
  assert.equal(findNext(button, 'down', tiles), '0:1');
});

test('moves between buttons of different heights on one line', () => {
  const play = rect(0, 0, 220, 60);
  const cands = [
    { key: 'uninstall', rect: rect(240, 8, 140, 44) },
    { key: 'below', rect: rect(240, 200, 140, 44) },
  ];
  assert.equal(findNext(play, 'right', cands), 'uninstall');
  assert.equal(findNext(cands[0].rect, 'left', [{ key: 'play', rect: play }, ...cands]), 'play');
});

test('skips the focused element itself and hidden elements', () => {
  const from = rect(0, 0);
  const cands = [
    { key: 'self', rect: rect(0, 0) },
    { key: 'hidden', rect: rect(120, 0, 0, 0) },
    { key: 'next', rect: rect(240, 0) },
  ];
  assert.equal(findNext(from, 'right', cands), 'next');
});

test('nothing to move to', () => {
  assert.equal(findNext(rect(0, 0), 'down', []), null);
  assert.equal(findNext(rect(0, 0), 'left', [{ key: 'right', rect: rect(200, 0) }]), null);
});

test('overlapping neighbours (a scaled-up focused tile) still count', () => {
  // The focused tile is scaled and overlaps its neighbours a little.
  const from = rect(114, -5, 112, 160);
  const g = grid([3]);
  assert.equal(findNext(from, 'right', g), '0:2');
  assert.equal(findNext(from, 'left', g), '0:0');
});

test('first picks the top-left element', () => {
  const g = grid([3, 3]);
  assert.equal(first([...g].reverse()), '0:0');
  assert.equal(first([]), null);
  assert.equal(first([{ key: 'hidden', rect: rect(0, 0, 0, 0) }, { key: 'b', rect: rect(50, 50) }]), 'b');
});
