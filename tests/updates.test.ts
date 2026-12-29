import assert from 'node:assert/strict';
import test from 'node:test';

import { MIN_SPEED_LIMIT, clock, clockMinutes, speedLimit } from '../src/lib/format.ts';

test('times of day round-trip', () => {
  for (const m of [0, 1, 7 * 60 + 5, 23 * 60 + 59]) assert.equal(clockMinutes(clock(m)), m);
  assert.equal(clock(7 * 60 + 5), '07:05');
  assert.equal(clockMinutes(''), null);
  assert.equal(clockMinutes('24:00'), null);
});

test('speed limit in KB/s to bytes per second', () => {
  assert.equal(speedLimit(''), 0);
  assert.equal(speedLimit('0'), 0);
  assert.equal(speedLimit('1024'), 1024 * 1024);
  assert.equal(speedLimit('1'), MIN_SPEED_LIMIT);
  assert.equal(speedLimit('-5'), null);
  assert.equal(speedLimit('fast'), null);
});
