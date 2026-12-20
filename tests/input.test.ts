// Run with `npm test` (Node's built-in test runner).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  chooseSource,
  heldActions,
  keyAction,
  padSetChanged,
  PadInput,
  Repeater,
  webviewPads,
  type Action,
  type PadState,
} from '../src/tv/input.ts';

function pad(pressed: number[] = [], axes: number[] = [0, 0, 0, 0]): PadState {
  const buttons = Array.from({ length: 17 }, (_, i) => pressed.includes(i));
  return { buttons, axes };
}

const set = (...a: Action[]) => new Set<Action>(a);

test('maps the standard buttons', () => {
  assert.deepEqual(heldActions([pad([0])]), set('select'));
  assert.deepEqual(heldActions([pad([1])]), set('back'));
  assert.deepEqual(heldActions([pad([9])]), set('menu'));
  assert.deepEqual(heldActions([pad([4, 5])]), set('prevRow', 'nextRow'));
  assert.deepEqual(heldActions([pad([12])]), set('up'));
  assert.deepEqual(heldActions([pad([13])]), set('down'));
  assert.deepEqual(heldActions([pad([14])]), set('left'));
  assert.deepEqual(heldActions([pad([15])]), set('right'));
  assert.deepEqual(heldActions([pad([2, 3, 8])]), set());
});

test('left stick moves past the threshold, on its stronger axis', () => {
  assert.deepEqual(heldActions([pad([], [0.3, -0.2])]), set());
  assert.deepEqual(heldActions([pad([], [0.8, 0.1])]), set('right'));
  assert.deepEqual(heldActions([pad([], [-0.6, 0])]), set('left'));
  assert.deepEqual(heldActions([pad([], [0.1, -0.9])]), set('up'));
  assert.deepEqual(heldActions([pad([], [0.55, 0.7])]), set('down'));
});

test('combines every connected pad', () => {
  assert.deepEqual(heldActions([pad([0]), pad([13])]), set('select', 'down'));
  assert.deepEqual(heldActions([]), set());
});

test('a press fires once', () => {
  const r = new Repeater(400, 100);
  assert.deepEqual(r.update(set('select'), 0), ['select']);
  assert.deepEqual(r.update(set('select'), 1000), []);
  assert.deepEqual(r.update(set(), 1100), []);
  assert.deepEqual(r.update(set('select'), 1200), ['select']);
});

test('a held direction repeats after the delay', () => {
  const r = new Repeater(400, 100);
  assert.deepEqual(r.update(set('down'), 0), ['down']);
  assert.deepEqual(r.update(set('down'), 200), []);
  assert.deepEqual(r.update(set('down'), 399), []);
  assert.deepEqual(r.update(set('down'), 400), ['down']);
  assert.deepEqual(r.update(set('down'), 450), []);
  assert.deepEqual(r.update(set('down'), 500), ['down']);
  assert.deepEqual(r.update(set('down'), 616), ['down']);
});

test('releasing a direction restarts the delay', () => {
  const r = new Repeater(400, 100);
  r.update(set('left'), 0);
  r.update(set('left'), 500);
  r.update(set(), 520);
  assert.deepEqual(r.update(set('left'), 540), ['left']);
  assert.deepEqual(r.update(set('left'), 700), []);
});

test('buttons held while input was paused wait for a release', () => {
  const r = new Repeater(400, 100);
  r.reset(set('select', 'down'));
  assert.deepEqual(r.update(set('select', 'down'), 0), []);
  assert.deepEqual(r.update(set('select', 'down'), 5000), []);
  assert.deepEqual(r.update(set('down'), 5100), []);
  assert.deepEqual(r.update(set('down', 'select'), 5200), ['select']);
});

test('maps keyboard keys', () => {
  assert.equal(keyAction('ArrowLeft'), 'left');
  assert.equal(keyAction('Enter'), 'select');
  assert.equal(keyAction('Escape'), 'back');
  assert.equal(keyAction('PageDown'), 'nextRow');
  assert.equal(keyAction('F1'), 'menu');
  assert.equal(keyAction('a'), null);
});

test('native pads win whenever the reader sees one', () => {
  assert.equal(chooseSource(null), 'webview');
  assert.equal(chooseSource({ ok: false, pads: [] }), 'webview');
  assert.equal(chooseSource({ ok: true, pads: [] }), 'webview');
  assert.equal(chooseSource({ ok: true, pads: [pad()] }), 'native');
  // A reader that failed has no pads worth trusting.
  assert.equal(chooseSource({ ok: false, pads: [pad()] }), 'webview');
});

test('webview pads without the standard mapping only steer with the stick', () => {
  const buttons = Array.from({ length: 17 }, (_, i) => i === 9);
  const odd = { mapping: '', buttons, axes: [0.9, 0, 0, 0] };
  const std = { mapping: 'standard', buttons, axes: [0, 0, 0, 0] };
  assert.deepEqual(heldActions(webviewPads([odd])), set('right'));
  assert.deepEqual(heldActions(webviewPads([std])), set('menu'));
  assert.deepEqual(heldActions(webviewPads([{ ...odd, axes: [0, 0, 1, 1, 1, 1] }])), set());
});

test('notices pads coming and going', () => {
  const one = { ok: true, pads: [pad()] };
  assert.equal(padSetChanged(null, one), true);
  assert.equal(padSetChanged(one, { ok: true, pads: [pad([0])] }), false);
  assert.equal(padSetChanged(one, { ok: true, pads: [pad(), pad()] }), true);
  assert.equal(padSetChanged(one, { ok: true, pads: [] }), true);
  assert.equal(padSetChanged(one, { ok: false, pads: [pad()] }), true);
});

test('readings drive the repeat with whatever clock they bring', () => {
  const input = new PadInput();
  const down = [pad([13])];
  assert.deepEqual(input.feed(down, 1000, true), ['down']);
  assert.deepEqual(input.feed(down, 1040, true), []);
  assert.deepEqual(input.feed(down, 1399, true), []);
  assert.deepEqual(input.feed(down, 1400, true), ['down']);
  assert.deepEqual(input.feed(down, 1440, true), []);
  assert.deepEqual(input.feed(down, 1510, true), ['down']);
  assert.deepEqual(input.feed([pad()], 1600, true), []);
});

test('what was held while input was paused waits for a release', () => {
  const input = new PadInput();
  assert.deepEqual(input.feed([pad([0, 13])], 0, false), []);
  assert.deepEqual(input.feed([pad([0, 13])], 50, false), []);
  // Back in control with both still down: nothing fires, nothing repeats.
  assert.deepEqual(input.feed([pad([0, 13])], 100, true), []);
  assert.deepEqual(input.feed([pad([0, 13])], 2000, true), []);
  assert.deepEqual(input.feed([pad([13])], 2100, true), []);
  assert.deepEqual(input.feed([pad([13, 1])], 2200, true), ['back']);
});

test('the first press after input resumes still counts', () => {
  const input = new PadInput();
  input.feed([pad()], 0, false);
  assert.deepEqual(input.feed([pad([15])], 100, true), ['right']);
});

test('a release during the pause is not remembered as held', () => {
  const input = new PadInput();
  input.feed([pad([13])], 0, false);
  input.feed([pad()], 50, false);
  assert.deepEqual(input.feed([pad([13])], 100, true), ['down']);
});

test('a changed pad set forgets what was held', () => {
  const input = new PadInput();
  assert.deepEqual(input.feed([pad([14])], 0, true), ['left']);
  input.reset([pad([14]), pad()]);
  assert.deepEqual(input.feed([pad([14]), pad()], 5000, true), []);
  assert.deepEqual(input.feed([pad(), pad()], 5100, true), []);
  assert.deepEqual(input.feed([pad([14]), pad()], 5200, true), ['left']);
});
