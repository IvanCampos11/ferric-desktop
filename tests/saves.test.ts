// Run with `npm test` (Node's built-in test runner).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { backupReason, cloudButton, conflictIntro, newerSide } from '../src/lib/saves.ts';
import type { SaveConflict } from '../src/lib/types.ts';

function conflict(over: Partial<SaveConflict> = {}): SaveConflict {
  return {
    kind: 'both_changed',
    local_modified_at: '2026-12-21T20:00:00Z',
    local_device: 'This PC',
    local_files: 3,
    local_bytes: 1000,
    cloud: { id: 's', device_name: 'Desk', platform: 'windows', size: 500, created_at: '2026-12-18T10:00:00Z' },
    cloud_files: 40,
    cloud_bytes: 90_000_000,
    cloud_modified_at: '2026-12-18T09:59:00Z',
    platform_mismatch: false,
    local_missing: false,
    cloud_empty: false,
    suggested: null,
    ...over,
  };
}

test('newer side goes by file times, with slack for clock skew', () => {
  assert.equal(newerSide(conflict()), 'local');
  assert.equal(newerSide(conflict({ local_modified_at: '2026-12-01T00:00:00Z' })), 'cloud');
  assert.equal(
    newerSide(conflict({ local_modified_at: '2026-12-18T09:59:30Z' })),
    null,
    'within a minute is a tie',
  );
  assert.equal(newerSide(conflict({ local_modified_at: null })), null);
  // Without the cloud files' times, the upload time counts.
  assert.equal(
    newerSide(conflict({ cloud_modified_at: null, local_modified_at: '2026-12-18T09:00:00Z' })),
    'cloud',
  );
  assert.equal(newerSide(conflict({ local_missing: true })), null);
});

test('first sync explains that both are kept', () => {
  const c = conflict({ kind: 'first_sync', suggested: 'cloud' });
  assert.match(conflictIntro(c, 'The Game'), /never synced/);
  assert.match(conflictIntro(c, 'The Game'), /backup/);
  assert.match(cloudButton(c), /back up/);
  assert.equal(cloudButton(conflict({ local_missing: true })), 'Restore these');
  assert.equal(cloudButton(conflict({ cloud_empty: true })), 'Delete saves here too');
});

test('older conflicts without a kind still read well', () => {
  const c = conflict({ kind: undefined });
  assert.match(conflictIntro(c, 'X'), /changed on this computer and on Desk/);
});

test('backup reasons', () => {
  assert.equal(backupReason('before-cloud'), 'Before cloud saves replaced them');
  assert.equal(backupReason(''), 'Backup');
  assert.equal(backupReason('something-new'), 'something new');
});
