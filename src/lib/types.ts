// Mirrors the Rust types sent over IPC. Keep in sync with src-tauri/src.

export type Platform = 'windows' | 'linux' | 'macos';

export interface AppError {
  kind: string;
  message: string;
}

export interface AppInfo {
  version: string;
  platform: Platform;
  asset_base: string;
}

export interface Me {
  client: { id: string | null; name: string | null; platform: string | null } | null;
  user: {
    id: string | null;
    username: string | null;
    display_name: string | null;
    is_admin: boolean;
  } | null;
}

export interface Session {
  server_url: string | null;
  signed_in: boolean;
  offline: boolean;
  me: Me | null;
}

export interface PairInfo {
  server_url: string;
  user_code: string;
  verification_url: string;
  expires_at: string;
}

export interface PairFinished {
  ok: boolean;
  message: string | null;
}

export interface SaveLocation {
  platform: string;
  path: string;
}

export interface Version {
  id: string;
  name: string | null;
  platform: string;
  channel: 'stable' | 'beta' | string;
  is_current: boolean;
  launch_command: string | null;
  setup_command: string | null;
  total_size: number;
  created_at: string | null;
}

export interface Game {
  id: string;
  slug: string | null;
  title: string | null;
  description: string | null;
  developers: string | null;
  publishers: string | null;
  genres: string | null;
  release_date: string | null;
  steam_app_id: number | null;
  cover_url: string | null;
  banner_url: string | null;
  save_locations: SaveLocation[];
  updated_at: string | null;
  versions: Version[];
}

export type GameStatus =
  | 'unavailable'
  | 'not_installed'
  | 'installed'
  | 'update_available'
  | 'interrupted'
  | 'queued'
  | 'downloading'
  | 'running';

export interface GameEntry {
  game: Game;
  status: GameStatus;
  target: Version | null;
  installed: {
    version: Version | null;
    pending_target: Version | null;
    install_dir: string;
    pinned: boolean;
  } | null;
  /** Runs through Proton/Wine (a Windows build on Linux). */
  compat: boolean;
}

export interface LibraryView {
  games: GameEntry[];
  offline: boolean;
}

export interface SaveView {
  template: string;
  resolved: string | null;
  folder: string | null;
}

export interface CompatInfo {
  tool: string | null;
  runner: string | null;
  error: string | null;
  prefix_dir: string;
}

export interface GameDetail {
  entry: GameEntry;
  versions: Version[];
  saves: SaveView[];
  compat: CompatInfo | null;
}

export interface CompatTool {
  id: string;
  name: string;
  kind: 'proton' | 'wine';
  path: string;
}

export interface CompatToolsView {
  supported: boolean;
  umu: string | null;
  tools: CompatTool[];
  automatic: string | null;
  error: string | null;
}

export type JobKind = 'install' | 'update' | 'verify';
export type Phase = 'preparing' | 'verifying' | 'downloading' | 'finalizing';

export interface ActiveDownload {
  game_id: string;
  title: string;
  version_name: string;
  kind: JobKind;
  phase: Phase;
  done_bytes: number;
  total_bytes: number;
  bytes_per_sec: number;
}

export interface DownloadsView {
  active: ActiveDownload | null;
  queued: { game_id: string; title: string; version_name: string }[];
}

export interface DownloadFinished {
  game_id: string;
  title: string;
  ok: boolean;
  cancelled: boolean;
  error: string | null;
}

export interface Settings {
  server_url: string | null;
  library_dir: string;
  beta: boolean;
  max_parallel_downloads: number;
  device_name: string;
  compat_tool: string | null;
}

export type SettingsPatch = Partial<
  Pick<Settings, 'library_dir' | 'beta' | 'max_parallel_downloads' | 'device_name'>
> & {
  /** A tool id, or '' for automatic. */
  compat_tool?: string;
};

// ---- Uploads (admins only) ----

export interface UploadTargets {
  part_size: number;
  libraries: string[];
  games: {
    id: string;
    title: string | null;
    library_id: string | null;
    folder: string | null;
    archived: boolean;
    versions: string[];
  }[];
}

export interface ScanSummary {
  dir: string;
  folder_name: string;
  file_count: number;
  total_size: number;
  platform_guess: Platform;
  launch_candidates: string[];
}

export interface UploadVersion {
  name: string;
  platform: Platform;
  launch: string;
  setup: string | null;
  channel: 'stable' | 'beta';
  make_current: boolean;
}

export interface StartUploadRequest {
  source_dir: string;
  game_id: string | null;
  new_game: { folder: string; title?: string; library_id?: string } | null;
  version: UploadVersion;
}

export type UploadPhase = 'checking' | 'uploading' | 'finishing';

export interface UploadProgress {
  id: string;
  phase: UploadPhase;
  sent_bytes: number;
  total_bytes: number;
  bytes_per_sec: number;
}

export interface UploadView {
  info: {
    id: string;
    game_folder: string | null;
    version_name: string | null;
    total_size: number;
    part_count: number;
    received_parts: number[];
    received_bytes: number;
    expires_at: string | null;
  };
  title: string | null;
  resumable: boolean;
  source_dir: string | null;
  progress: UploadProgress | null;
}

export interface UploadDone {
  id: string;
  title: string;
  version_name: string;
  ok: boolean;
  paused: boolean;
  error: string | null;
  game_id: string | null;
  version_id: string | null;
}
