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

const platformLabels: Record<string, string> = { linux: 'Linux', windows: 'Windows', macos: 'macOS' };

export function platformLabel(platform: string): string {
  return platformLabels[platform] ?? platform;
}
