export function bytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.min(Math.floor(Math.log(n) / Math.log(1024)), units.length - 1);
  const v = n / 1024 ** i;
  return `${v >= 100 || i === 0 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

export function eta(remaining: number, perSec: number): string {
  if (perSec <= 0) return '';
  const s = Math.round(remaining / perSec);
  if (s < 60) return `${s}s left`;
  if (s < 3600) return `${Math.round(s / 60)} min left`;
  return `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min left`;
}

export function percent(done: number, total: number): number {
  return total > 0 ? Math.min(100, (done / total) * 100) : 0;
}

const phaseLabels: Record<string, string> = {
  preparing: 'Preparing',
  verifying: 'Checking files',
  downloading: 'Downloading',
  finalizing: 'Finishing up',
};

export function phaseLabel(phase: string): string {
  return phaseLabels[phase] ?? phase;
}

const platformLabels: Record<string, string> = {
  linux: 'Linux',
  windows: 'Windows',
  macos: 'macOS',
  switch: 'Nintendo Switch',
  gamecube: 'GameCube',
  wii: 'Wii',
  nes: 'NES',
  snes: 'SNES',
  n64: 'Nintendo 64',
  gb: 'Game Boy',
  gbc: 'Game Boy Color',
  gba: 'Game Boy Advance',
  nds: 'Nintendo DS',
  genesis: 'Genesis / Mega Drive',
  ps1: 'PlayStation',
  ps2: 'PlayStation 2',
  psp: 'PSP',
};

/** Consoles whose games play through an emulator. */
export const consolePlatforms = Object.keys(platformLabels).filter((p) => !['linux', 'windows', 'macos'].includes(p));

export function isConsole(platform: string): boolean {
  return consolePlatforms.includes(platform);
}

export function platformLabel(platform: string): string {
  return platformLabels[platform] ?? platform;
}

/** "12.5 hours", "45 minutes". */
export function duration(seconds: number): string {
  if (seconds < 60) return seconds > 0 ? 'less than a minute' : '0 minutes';
  if (seconds < 3600) {
    const m = Math.round(seconds / 60);
    return `${m} minute${m === 1 ? '' : 's'}`;
  }
  const h = seconds / 3600;
  const v = h >= 10 ? Math.round(h).toString() : h.toFixed(1).replace(/\.0$/, '');
  return `${v} hour${v === '1' ? '' : 's'}`;
}

/** "just now", "3 hours ago", "2 days ago", or a date for older times. */
export function ago(iso: string | null | undefined): string {
  if (!iso) return '';
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '';
  const s = (Date.now() - t) / 1000;
  if (s < 60) return 'just now';
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) {
    const h = Math.floor(s / 3600);
    return `${h} hour${h === 1 ? '' : 's'} ago`;
  }
  if (s < 7 * 86400) {
    const d = Math.floor(s / 86400);
    return d === 1 ? 'yesterday' : `${d} days ago`;
  }
  return new Date(t).toLocaleDateString();
}

/** A full local date and time, for comparing saves. */
export function when(iso: string | null | undefined): string {
  if (!iso) return 'unknown';
  const t = Date.parse(iso);
  return Number.isNaN(t) ? 'unknown' : new Date(t).toLocaleString();
}

/** Minutes after midnight as the "HH:MM" a time field uses. */
export function clock(minutes: number): string {
  const two = (n: number) => String(n).padStart(2, '0');
  return `${two(Math.floor(minutes / 60))}:${two(minutes % 60)}`;
}

/** "HH:MM" as minutes after midnight; null when it isn't a time. */
export function clockMinutes(value: string): number | null {
  const m = /^(\d{1,2}):(\d{2})/.exec(value);
  if (!m) return null;
  const [h, min] = [Number(m[1]), Number(m[2])];
  return h < 24 && min < 60 ? h * 60 + min : null;
}

/** The slowest speed limit the app applies, in bytes per second. */
export const MIN_SPEED_LIMIT = 64 * 1024;

/**
 * A typed limit in KB/s as bytes per second. Empty or 0 means no limit,
 * small values are raised to the minimum; null when it isn't a number.
 */
export function speedLimit(kbPerSec: string): number | null {
  const n = Number(kbPerSec.trim().replace(',', '.') || '0');
  if (!Number.isFinite(n) || n < 0) return null;
  return n === 0 ? 0 : Math.max(MIN_SPEED_LIMIT, Math.round(n * 1024));
}

