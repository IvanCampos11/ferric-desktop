// Run with `npm test` (Node's built-in test runner).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { heldActions, keyAction, Repeater, type Action, type PadState } from '../src/tv/input.ts';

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
