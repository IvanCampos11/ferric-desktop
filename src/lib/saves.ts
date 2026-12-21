// Wording and small decisions for the cloud save dialogs, shared by the
// desktop and TV pages.
// No value imports here: the tests run this file directly with Node.
import type { SaveConflict } from './types';

/** Which side changed last, going by file times. `null` when unknown or too close to call. */
export function newerSide(c: SaveConflict): 'local' | 'cloud' | null {
  if (c.local_missing || c.cloud_empty) return null;
  const local = c.local_modified_at ? Date.parse(c.local_modified_at) : NaN;
  // The newest file in the cloud version when known, else when it was uploaded.
  const cloudIso = c.cloud_modified_at ?? c.cloud.created_at;
  const cloud = cloudIso ? Date.parse(cloudIso) : NaN;
  if (Number.isNaN(local) || Number.isNaN(cloud)) return null;
  // Computers' clocks differ a little: don't call a winner within a minute.
  if (Math.abs(local - cloud) < 60_000) return null;
  return local > cloud ? 'local' : 'cloud';
}

/** The dialog's explanation. */
export function conflictIntro(c: SaveConflict, title: string): string {
  const device = c.cloud.device_name ?? 'another device';
  if (c.local_missing) {
    return `The save files for ${title} on this computer are gone. If you didn't delete them on purpose, restore the cloud saves.`;
  }
  if (c.cloud_empty) {
    return `The saves for ${title} were deleted on ${device}. Keep this computer's saves unless you want them gone here too.`;
  }
  if (c.kind === 'first_sync') {
    return `This computer already has saves for ${title} that were never synced, and the cloud has saves from ${device}. Using the cloud saves keeps a backup of this computer's, so nothing is lost.`;
  }
  return `Your saves for ${title} changed on this computer and on ${device} since they last synced.`;
}

/** Label for the cloud side's button. */
export function cloudButton(c: SaveConflict): string {
  if (c.cloud_empty) return 'Delete saves here too';
  if (c.local_missing) return 'Restore these';
  if (c.kind === 'first_sync') return 'Use these (back up this computer’s)';
  return 'Keep these';
}

/** Readable reason a local backup was taken. */
export function backupReason(reason: string): string {
  switch (reason) {
    case 'before-cloud':
      return 'Before cloud saves replaced them';
    case 'before-restore':
      return 'Before restoring a cloud version';
    case 'before-backup-restore':
      return 'Before restoring a backup';
    case '':
      return 'Backup';
    default:
      return reason.replace(/-/g, ' ');
  }
}
