// Mirrors the Rust types sent over IPC. Keep in sync with src-tauri/src.

export type Platform =
  | 'windows'
  | 'linux'
  | 'macos'
  // Consoles, played through an emulator.
  | 'switch'
  | 'gamecube'
  | 'wii'
  | 'nes'
  | 'snes'
  | 'n64'
  | 'gb'
  | 'gbc'
  | 'gba'
  | 'nds'
  | 'genesis'
  | 'ps1'
  | 'ps2'
  | 'psp';

export interface EmulatorView {
  id: string;
  name: string;
  systems: string[];
  program: string | null;
  source: string | null;
  picked: string | null;
}

export interface AppError {
  kind: string;
  message: string;
}

// ---- Importing an existing install ----

export interface ImportCandidate {
  name: string;
  dir: string;
  prefix: string | null;
  source: string;
}

export interface ImportPreview {
  root: string;
  version_id: string;
  version_name: string | null;
  platform: string;
  matched_files: number;
  total_files: number;
  matched_bytes: number;
  total_bytes: number;
  fetch_bytes: number;
  extra_count: number;
  extra_sample: string[];
  prefix: string | null;
  saves: string[];
  can_move: boolean;
  library_dir: string;
}

export interface ImportStarted {
  install_dir: string;
  saves: { files: number; skipped: number };
}

export interface UpdateInfo {
  current: string;
  available: boolean;
  version: string | null;
  notes: string | null;
  date: string | null;
  /** False when this copy can't replace itself: send people to the download page instead. */
  can_install: boolean;
  /** How this copy updates: in place, through a .deb/.rpm (password prompt), or not at all. */
  kind: 'in_place' | 'deb' | 'rpm' | 'unsupported';
  /** Installing shows the system password prompt (.deb / .rpm). */
  needs_password: boolean;
  /** Already downloaded in the background; installing is quick. */
  ready: boolean;
  /** Why can_install is false. */
  blocked: string | null;
}

export interface UpdateNote {
  text: string;
  error: boolean;
}

export interface UpdateProgress {
  done: number;
  total: number | null;
}

export interface AppInfo {
  version: string;
  platform: Platform;
  asset_base: string;
  /** A tray icon is up (on Linux it needs libayatana-appindicator). */
  tray: boolean;
}

export interface Me {
  server: {
    version: string | null;
    api_version: number | null;
    capabilities: string[] | null;
    cloud_saves: boolean;
    max_save_snapshot_bytes: number;
  } | null;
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
  /** Missing while signed out or offline. */
  compat: Compat | null;
}

export interface Compat {
  status: 'ok' | 'update_app' | 'update_server';
  message: string | null;
  api_version: number;
  /** Server features; ignore names you don't know. */
  capabilities: string[];
  /** The server is older than capabilities, so they were assumed. */
  legacy: boolean;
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
  /** The signed-in user's playtime on all devices. */
  playtime: Playtime | null;
}

export interface Playtime {
  total_seconds: number;
  sessions: number;
  last_played_at: string | null;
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
  /** When the game's first build was added to the server. */
  added_at: string | null;
  /** Size of the installed build, else of the one an install would pick. */
  size: number;
  /** This game's place in each sort order (library list only). */
  ranks: { name: number; recent: number; added: number; size: number; playtime: number };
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

// ---- Cloud saves ----

export interface SaveSnapshot {
  id: string;
  device_name: string | null;
  platform: string;
  size: number;
  created_at: string | null;
}

export type CloudSaveState =
  | 'disabled'
  | 'no_locations'
  | 'offline'
  | 'synced'
  | 'local_changes'
  | 'cloud_newer'
  | 'first_sync'
  | 'conflict'
  | 'missing'
  | 'interrupted'
  | 'empty'
  | 'error';

export interface CloudSaveStatus {
  state: CloudSaveState;
  cloud: SaveSnapshot | null;
  /** Every snapshot on the server, newest first; older ones are backups. */
  snapshots: SaveSnapshot[];
  synced_at: string | null;
  message: string | null;
  /** The last upload failed and is still to do. */
  upload_error?: string | null;
  upload_error_at?: string | null;
  /** Something looks off with where the saves are read from. */
  warning?: string | null;
  local_files?: number | null;
  local_bytes?: number | null;
  local_modified_at?: string | null;
  /** Local backups kept for this game. */
  backups?: number;
}

/**
 * Why the player is asked: `first_sync` (this computer has saves it never
 * synced, and the cloud has some too), `both_changed`, or `local_missing`.
 */
export type SaveConflictKind = 'first_sync' | 'both_changed' | 'local_missing';

export interface SaveConflict {
  kind?: SaveConflictKind;
  local_modified_at: string | null;
  local_device: string;
  local_files?: number;
  local_bytes?: number;
  cloud: SaveSnapshot;
  /** From the cloud version's contents, when they could be read. */
  cloud_files?: number | null;
  cloud_bytes?: number | null;
  cloud_modified_at?: string | null;
  /** The cloud version is from another platform's build and can't be restored. */
  platform_mismatch: boolean;
  /** Every local save file is gone. */
  local_missing: boolean;
  /** The cloud version has no save files (deleted on another device). */
  cloud_empty: boolean;
  /** The side to suggest; `cloud` keeps both (this computer's saves are backed up first). */
  suggested?: 'cloud' | 'local' | null;
}

export interface Launched {
  conflict: SaveConflict | null;
  notice: string | null;
  /** Syncing failed in a way that makes playing now risky; nothing started. */
  sync_failed?: string | null;
}

/** A local backup of a game's saves, taken before something replaced them. */
export interface LocalBackup {
  name: string;
  created_at: string | null;
  /** Why it was taken: `before-cloud`, `before-backup-restore`... */
  reason: string;
  size: number;
  files: number | null;
}

// Generated from the Rust types (src-tauri, `cargo test`); see src/lib/generated.
export type { Collection } from './generated/Collection';
export type { CollectionLimits } from './generated/CollectionLimits';
export type { CollectionsView } from './generated/CollectionsView';
export type { CompatTool } from './generated/CompatTool';
export type { CompatToolsView } from './generated/CompatToolsView';
export type { ToolKind } from './generated/ToolKind';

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
  /** Downloaded from other PCs on the network / from the server, this job. */
  lan_bytes: number;
  server_bytes: number;
}

export interface DownloadsView {
  active: ActiveDownload | null;
  queued: { game_id: string; title: string; version_name: string }[];
  /** "Pause all": nothing starts until resumed. */
  paused: boolean;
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
  app_prereleases: boolean;
  /** Download updates in the background and install them when nothing is running. */
  auto_update: boolean;
  /** Update installed games on their own; each game can override it. */
  game_auto_update: boolean;
  /** Only start those updates between the two times. */
  update_window: boolean;
  /** Minutes after local midnight; the window may cross midnight. */
  update_window_start: number;
  update_window_end: number;
  /** Bytes per second, 0 = no limit. */
  download_limit: number;
  /** Desktop notifications while Ferric is in the background. */
  notifications: boolean;
  /** Download from other PCs on the network that have the version. */
  lan_download: boolean;
  /** Share installed games with other PCs on the network. */
  lan_share: boolean;
  /** MB/s, 0 = no limit. */
  lan_upload_limit_mbps: number;
  /** 0 = any free port. */
  lan_port: number;
  /** Closing the window hides it to the tray. */
  close_to_tray: boolean;
  start_with_system: boolean;
  /** Stay in the tray on start. */
  start_minimized: boolean;
  /** Open TV mode on start. */
  start_in_tv: boolean;
  /** Send problem reports to the server (when it takes them). */
  problem_reports: boolean;
  /** Back up game saves to the server (when it takes them). */
  cloud_saves: boolean;
  /** The first-run setup was finished or skipped. */
  setup_done: boolean;
}

export type { LanStatus } from './generated/LanStatus';
export type { LaunchOptions } from './generated/LaunchOptions';
export type { LaunchOptionsView } from './generated/LaunchOptionsView';

export type SettingsPatch = Partial<
  Pick<
    Settings,
    | 'library_dir'
    | 'beta'
    | 'max_parallel_downloads'
    | 'device_name'
    | 'app_prereleases'
    | 'auto_update'
    | 'game_auto_update'
    | 'update_window'
    | 'update_window_start'
    | 'update_window_end'
    | 'download_limit'
    | 'notifications'
    | 'lan_download'
    | 'lan_share'
    | 'lan_upload_limit_mbps'
    | 'lan_port'
    | 'close_to_tray'
    | 'start_with_system'
    | 'start_minimized'
    | 'start_in_tv'
    | 'problem_reports'
    | 'cloud_saves'
    | 'setup_done'
  >
> & {
  /** A tool id, or '' for automatic. */
  compat_tool?: string;
};

// ---- Uploads (admins only) ----

export interface UploadTargets {
  layout: { chunk_size: number; pack_threshold: number; pack_size: number };
  libraries: { id: string; storage: string | null }[];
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
  platform_guess: Platform | '';
  launch_candidates: string[];
  /** Set when a single game file was picked: only these files upload. */
  only: string[];
  title: string | null;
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
  /** Upload only these files (relative to source_dir); empty = everything. */
  only?: string[];
  title_id?: string;
}

export type UploadPhase = 'hashing' | 'checking' | 'uploading' | 'finishing';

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
    storage: string | null;
    total_size: number;
    file_count: number;
    blob_count: number;
    /** Bytes the server still needs (what's already in its storage is skipped). */
    missing_bytes: number;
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

export type ProblemKind =
  | 'game_exit'
  | 'game_crash'
  | 'launch_failed'
  | 'install_failed'
  | 'update_failed'
  | 'verify_failed'
  | 'save_sync_failed'
  | 'app_panic';

/** A problem report kept on this PC (src-tauri/src/problems). */
export interface ProblemEntry {
  id: string;
  kind: ProblemKind;
  /** "Game closed right after starting", ... */
  title: string;
  game_id: string | null;
  game_title: string | null;
  /** The likely cause and its fix, when Ferric recognised it. */
  cause: string | null;
  error_line: string | null;
  status: 'queued' | 'sent' | 'off' | 'rejected';
  /** Why the server refused it. */
  error: string | null;
  occurred_at: string;
  count: number;
  /** The whole report as text. */
  details: string;
}

export interface ProblemsView {
  sending: boolean;
  /** Whether the server takes reports (null until asked). */
  server_supports: boolean | null;
  entries: ProblemEntry[];
}

export interface AutoUpdateView {
  /** This game's own choice; null follows Settings. */
  enabled: boolean | null;
  /** What Settings says. */
  default_on: boolean;
}
