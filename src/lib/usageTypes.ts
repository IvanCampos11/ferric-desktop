// Mirrors src-tauri/src/usage.rs and the events of src-tauri/src/moves.rs.

export interface GameUsage {
  game_id: string;
  title: string;
  install_dir: string;
  /** What the files take on disk. */
  bytes: number;
  /** Index into `UsageView.disks`. */
  disk: number;
  /** Fully installed, not part-way through an install or update. */
  ready: boolean;
  running: boolean;
  /** Downloading or being moved. */
  busy: boolean;
  /** A move that was cut short, and the folder it was heading into. */
  interrupted_parent: string | null;
}

export interface DiskUsage {
  path: string;
  free: number | null;
  /** Holds the library folder, where new games go. */
  library: boolean;
}

export interface UsageView {
  games: GameUsage[];
  disks: DiskUsage[];
}

export type MovePhase = 'copying' | 'verifying' | 'switching' | 'cleaning';

export interface MoveProgress {
  game_id: string;
  phase: MovePhase;
  done: number;
  total: number;
}

export interface MoveFinished {
  game_id: string;
  title: string;
  ok: boolean;
  error: string | null;
  /** Something to tell the player although the move worked. */
  note: string | null;
}
