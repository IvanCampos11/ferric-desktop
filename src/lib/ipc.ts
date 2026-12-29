// Typed wrappers around the Rust commands in src-tauri/src/commands.rs.
// This is the only file that calls `invoke`.

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type {
  ActiveDownload,
  AppError,
  AppInfo,
  AutoUpdateView,
  CloudSaveStatus,
  CollectionsView,
  CompatToolsView,
  DownloadFinished,
  DownloadsView,
  LanStatus,
  LaunchOptions,
  LaunchOptionsView,
  GameDetail,
  Launched,
  LocalBackup,
  LibraryView,
  PairFinished,
  PairInfo,
  Session,
  ScanSummary,
  Settings,
  SettingsPatch,
  StartUploadRequest,
  UploadDone,
  UploadProgress,
  UploadTargets,
  UploadView,
  UpdateInfo,
  UpdateNote,
  UpdateProgress,
  ImportCandidate,
  ImportPreview,
  ImportStarted,
  EmulatorView,
  ProblemEntry,
  ProblemsView,
} from './types';
import type { MoveFinished, MoveProgress, UsageView } from './usageTypes';

export const ipc = {
  emulators: () => invoke<EmulatorView[]>('emulators_get'),
  emulatorPick: (id: string, clear = false) => invoke<EmulatorView[]>('emulator_pick', { id, clear }),
  importCandidates: (gameId: string) => invoke<ImportCandidate[]>('import_candidates', { gameId }),
  importPickDir: () => invoke<string | null>('import_pick_dir'),
  importPreview: (gameId: string, dir: string, prefix: string | null) =>
    invoke<ImportPreview>('import_preview', { gameId, dir, prefix }),
  importStart: (
    gameId: string,
    request: { root: string; version_id: string; move_into_library: boolean; prefix: string | null },
  ) => invoke<ImportStarted>('import_start', { gameId, request }),
  updateCheck: () => invoke<UpdateInfo>('update_check'),
  updateInstall: () => invoke<void>('update_install'),
  updateOpenPage: () => invoke<void>('update_open_page'),

  appInfo: () => invoke<AppInfo>('app_info'),
  session: () => invoke<Session>('session_get'),

  pairStart: (serverUrl: string, deviceName: string) =>
    invoke<PairInfo>('pair_start', { serverUrl, deviceName }),
  pairCancel: () => invoke<void>('pair_cancel'),
  pairOpenBrowser: () => invoke<void>('pair_open_browser'),
  signOut: () => invoke<void>('sign_out'),

  library: (refresh = false) => invoke<LibraryView>('library_get', { refresh }),
  game: (gameId: string) => invoke<GameDetail>('game_get', { gameId }),

  collections: () => invoke<CollectionsView>('collections_get'),
  /** Sends queued changes and reads the lists again. */
  collectionsSync: () => invoke<CollectionsView>('collections_sync'),
  collectionCreate: (name: string, gameId: string | null = null) =>
    invoke<CollectionsView>('collections_create', { name, gameId }),
  collectionRename: (id: string, name: string) => invoke<CollectionsView>('collections_rename', { id, name }),
  collectionDelete: (id: string) => invoke<CollectionsView>('collections_delete', { id }),
  collectionSetGame: (id: string, gameId: string, member: boolean) =>
    invoke<CollectionsView>('collections_set_game', { id, gameId, member }),

  install: (gameId: string, versionId: string | null = null) =>
    invoke<void>('install_game', { gameId, versionId }),
  verify: (gameId: string) => invoke<void>('verify_game', { gameId }),
  cancelDownload: (gameId: string) => invoke<void>('cancel_download', { gameId }),
  downloads: () => invoke<DownloadsView>('downloads_get'),
  pauseAllDownloads: () => invoke<void>('downloads_pause_all'),
  resumeAllDownloads: () => invoke<void>('downloads_resume_all'),
  uninstall: (gameId: string) => invoke<void>('uninstall_game', { gameId }),

  /** Syncs cloud saves first (unless `skipSync`); a conflict means nothing started. */
  launch: (gameId: string, skipSync = false) => invoke<Launched>('launch_game', { gameId, skipSync }),
  savesStatus: (gameId: string) => invoke<CloudSaveStatus>('saves_status', { gameId }),
  restoreSaveBackup: (gameId: string, snapshotId: string) =>
    invoke<void>('saves_restore', { gameId, snapshotId }),
  resolveSaves: (gameId: string, keep: 'cloud' | 'local') =>
    invoke<void>('saves_resolve', { gameId, keep }),
  saveBackups: (gameId: string) => invoke<LocalBackup[]>('saves_backups', { gameId }),
  restoreLocalBackup: (gameId: string, name: string) =>
    invoke<void>('saves_restore_backup', { gameId, name }),
  openSaveBackups: (gameId: string) => invoke<void>('open_save_backups', { gameId }),
  stop: (gameId: string) => invoke<boolean>('stop_game', { gameId }),
  openInstallDir: (gameId: string) => invoke<void>('open_install_dir', { gameId }),
  openSaveLocation: (gameId: string, index: number) =>
    invoke<void>('open_save_location', { gameId, index }),

  launchOptions: (gameId: string) => invoke<LaunchOptionsView>('launch_options_get', { gameId }),
  setLaunchOptions: (gameId: string, options: LaunchOptions) =>
    invoke<void>('launch_options_set', { gameId, options }),

  autoUpdate: (gameId: string) => invoke<AutoUpdateView>('auto_update_get', { gameId }),
  setAutoUpdate: (gameId: string, enabled: boolean | null) =>
    invoke<void>('auto_update_set', { gameId, enabled }),

  compatTools: () => invoke<CompatToolsView>('compat_tools'),
  setGameCompatTool: (gameId: string, tool: string | null) =>
    invoke<void>('set_game_compat_tool', { gameId, tool }),
  openPrefixDir: (gameId: string) => invoke<void>('open_prefix_dir', { gameId }),

  uploadTargets: () => invoke<UploadTargets>('upload_targets'),
  uploadPickDir: () => invoke<ScanSummary | null>('upload_pick_dir'),
  uploadPickFile: () => invoke<ScanSummary | null>('upload_pick_file'),
  uploadStart: (request: StartUploadRequest) => invoke<string>('upload_start', { request }),
  uploads: () => invoke<UploadView[]>('uploads_list'),
  uploadResume: (id: string) => invoke<void>('upload_resume', { id }),
  uploadPause: (id: string) => invoke<void>('upload_pause', { id }),
  uploadCancel: (id: string) => invoke<void>('upload_cancel', { id }),

  settings: () => invoke<Settings>('settings_get'),
  updateSettings: (patch: SettingsPatch) => invoke<Settings>('settings_update', { patch }),
  lanStatus: () => invoke<LanStatus>('lan_status'),
  problems: () => invoke<ProblemsView>('problems_list'),
  /** Sends one report now (also with sending switched off). */
  problemSend: (id: string) => invoke<void>('problem_send', { id }),
  pickLibraryDir: () => invoke<string | null>('pick_library_dir'),
  /** Free bytes on the disk that holds the folder; null when unknown. */
  diskFree: (path: string) => invoke<number | null>('disk_free', { path }),
  /** What each install takes and the free space per disk. Walks the install folders. */
  diskUsage: () => invoke<UsageView>('disk_usage'),
  /** Moves a game's folder into `parent`; progress comes as `moves:progress`. */
  installMove: (gameId: string, parent: string) => invoke<void>('install_move', { gameId, parent }),
  quit: () => invoke<void>('quit_app'),
  /** Asks where to save, then writes a redacted zip; the path, or null when cancelled. */
  exportDiagnostics: () => invoke<string | null>('diagnostics_export'),

  /** Launched with `--tv` or Settings → Start in TV mode. */
  tvStart: () => invoke<boolean>('tv_start'),
  tvFullscreen: (on: boolean) => invoke<void>('tv_fullscreen', { on }),
  tvFocus: () => invoke<void>('tv_focus'),
  /** What the native controller reader last reported. */
  tvPads: () => invoke<NativePads>('tv_pads'),
  /** Adds a controller problem to the log file. */
  tvLog: (message: string) => invoke<void>('tv_log', { message }),
};

/** A controller as read natively: W3C standard button order, y down-positive. */
export interface NativePad {
  buttons: boolean[];
  axes: number[];
}

/** Every controller as read natively, and whether the native reader is running. */
export interface NativePads {
  ok: boolean;
  pads: NativePad[];
}

interface EventMap {
  'update:available': UpdateInfo;
  'update:progress': UpdateProgress;
  'update:note': UpdateNote;
  'pair:finished': PairFinished;
  'downloads:progress': ActiveDownload;
  'downloads:finished': DownloadFinished;
  'library:changed': null;
  /** Favourites and collections were synced. */
  'collections:changed': null;
  /** The server refused a change (a limit is reached). */
  'collections:problem': string;
  'session:expired': null;
  'game:error': { game_id: string; message: string };
  /** Something went wrong: show the player the notice. */
  'problem:new': ProblemEntry;
  /** A report was sent or refused. */
  'problems:changed': null;
  /** A game started from the tray needs its page (to pick which saves to keep). */
  'tray:open-game': string;
  'uploads:progress': UploadProgress;
  'uploads:finished': UploadDone;
  'moves:progress': MoveProgress;
  'moves:finished': MoveFinished;
  /** An upload being prepared got its id from the server. */
  'uploads:changed': null;
  /** Another launch asked for TV mode (`--tv`). */
  'tv:enter': null;
  /**
   * Every connected controller (read natively in TV mode), whenever one
   * changes and every few milliseconds while a direction is held.
   */
  'tv:pads': NativePads;
}

export function on<K extends keyof EventMap>(
  event: K,
  handler: (payload: EventMap[K]) => void,
): Promise<UnlistenFn> {
  return listen<EventMap[K]>(event, (e) => handler(e.payload));
}

export function errorMessage(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) return String((e as AppError).message);
  return String(e);
}

export function isUnauthorized(e: unknown): boolean {
  return !!e && typeof e === 'object' && (e as AppError).kind === 'unauthorized';
}
