<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, toast } from '../lib/state.svelte';
  import { bytes, eta, percent, consolePlatforms, isConsole, platformLabel } from '../lib/format';
  import type { Platform, ScanSummary, UploadTargets, UploadView } from '../lib/types';
  import ProgressBar from '../components/ProgressBar.svelte';

  // ---- Uploads in progress ----

  let uploads = $state<UploadView[]>([]);
  let confirmCancel = $state<string | null>(null);

  $effect(() => {
    app.uploadTick;
    attempt(ipc.uploads).then((u) => {
      if (u) uploads = u;
    });
  });

  async function act(fn: () => Promise<unknown>) {
    await attempt(fn);
    app.uploadTick++;
  }

  // ---- New upload ----

  let targets = $state<UploadTargets | null>(null);
  let scan = $state<ScanSummary | null>(null);
  let mode = $state<'existing' | 'new'>('existing');
  let gameId = $state('');
  let newFolder = $state('');
  let newTitle = $state('');
  let library = $state('');
  let versionName = $state('');
  let platform = $state<Platform>('linux');
  let launch = $state('');
  let titleId = $state('');
  let setup = $state('');
  let channel = $state<'stable' | 'beta'>('stable');
  let makeCurrent = $state(true);
  let starting = $state(false);

  $effect(() => {
    attempt(ipc.uploadTargets).then((t) => {
      if (!t) return;
      targets = t;
      library = t.libraries[0]?.id ?? '';
      if (t.games.length === 0) mode = 'new';
    });
  });

  const games = $derived(
    [...(targets?.games ?? [])].sort((a, b) =>
      (a.title ?? a.folder ?? '').localeCompare(b.title ?? b.folder ?? ''),
    ),
  );
  const chosenGame = $derived(games.find((g) => g.id === gameId));
  const nameTaken = $derived(
    mode === 'existing' && !!chosenGame?.versions.some((v) => v === versionName.trim()),
  );
  const folderTaken = $derived(
    mode === 'new' && games.some((g) => g.folder === newFolder.trim() && (g.library_id ?? '') === library),
  );
  const ready = $derived(
    !!scan &&
      !!versionName.trim() &&
      !!launch.trim() &&
      !nameTaken &&
      (mode === 'existing' ? !!gameId : !!newFolder.trim() && !folderTaken),
  );

  async function pickFolder() {
    const s = await attempt(ipc.uploadPickDir);
    if (!s) return;
    scan = s;
    if (s.platform_guess) platform = s.platform_guess;
    launch = s.launch_candidates[0] ?? '';
    if (!newFolder) newFolder = s.folder_name;
    // Pre-select a game whose folder matches the picked folder's name.
    const match = games.find((g) => g.folder === s.folder_name);
    if (match && !gameId) gameId = match.id;
  }

  /** One console game file (ROM / ISO): just it and its companion files. */
  async function pickFile() {
    const s = await attempt(ipc.uploadPickFile);
    if (!s) return;
    scan = s;
    if (s.platform_guess) platform = s.platform_guess;
    launch = s.launch_candidates[0] ?? '';
    const match = games.find(
      (g) => g.folder === s.folder_name || (!!s.title && g.title === s.title),
    );
    if (match) {
      mode = 'existing';
      gameId = match.id;
    } else {
      mode = 'new';
      newFolder = s.folder_name;
      newTitle = s.title ?? '';
    }
    if (!versionName.trim()) versionName = '1.0';
  }

  async function start() {
    if (!scan || !ready) return;
    starting = true;
    const id = await attempt(() =>
      ipc.uploadStart({
        source_dir: scan!.dir,
        game_id: mode === 'existing' ? gameId : null,
        new_game:
          mode === 'new'
            ? {
                folder: newFolder.trim(),
                ...(newTitle.trim() ? { title: newTitle.trim() } : {}),
                ...((targets?.libraries.length ?? 0) > 1 ? { library_id: library } : {}),
              }
            : null,
        version: {
          name: versionName.trim(),
          platform,
          launch: launch.trim(),
          setup: setup.trim() || null,
          channel,
          make_current: makeCurrent,
        },
        only: scan!.only,
        ...(isConsole(platform) && titleId.trim() ? { title_id: titleId.trim() } : {}),
      }),
    );
    starting = false;
    if (id) {
      toast('Reading the files. Only what the server doesn\'t already have gets uploaded.');
      scan = null;
      versionName = '';
      setup = '';
      titleId = '';
      app.uploadTick++;
      ipc.uploadTargets().then((t) => (targets = t));
    }
  }

  function progressOf(u: UploadView) {
    const live = app.uploads[u.info.id] ?? u.progress;
    // Paused: how much of the whole version the server already has.
    const sent = live ? live.sent_bytes : u.info.total_size - u.info.missing_bytes;
    const total = live ? live.total_bytes : u.info.total_size;
    return { live, sent, total };
  }

  const phaseLabel = {
    hashing: 'Reading files',
    checking: 'Comparing with the server',
    uploading: 'Uploading',
    finishing: 'Finishing',
  };
</script>

<div class="page">
  <h1>Upload</h1>
  <p class="muted intro">Upload a game version from this computer to the server. Only admins can do this.</p>

  {#if uploads.length}
    <h3>In progress</h3>
    {#each uploads as u (u.info.id)}
      {@const p = progressOf(u)}
      <div class="item">
        <div class="row">
          <div>
            <strong>{u.title ?? u.info.game_folder ?? 'Upload'}</strong>
            <span class="muted">{u.info.version_name}</span>
          </div>
          <div class="buttons">
            {#if p.live && u.info.id !== 'preparing'}
              <button onclick={() => act(() => ipc.uploadPause(u.info.id))}>Pause</button>
            {:else if u.resumable}
              <button class="primary" onclick={() => act(() => ipc.uploadResume(u.info.id))}>Resume</button>
            {/if}
            {#if confirmCancel === u.info.id}
              <button class="danger" onclick={() => { confirmCancel = null; act(() => ipc.uploadCancel(u.info.id)); }}>Really cancel?</button>
              <button onclick={() => (confirmCancel = null)}>Keep</button>
            {:else}
              <button class="danger" onclick={() => (confirmCancel = u.info.id)}>Cancel</button>
            {/if}
          </div>
        </div>
        <div class="row muted">
          <span>
            {#if p.live}{phaseLabel[p.live.phase]}{:else if u.resumable}Paused{:else}Started on another computer: it can only be cancelled here{/if}
          </span>
          <span>
            {#if p.live?.phase === 'checking' || p.live?.phase === 'finishing'}
              {bytes(u.info.total_size)}
            {:else if p.live?.phase === 'uploading'}
              {bytes(p.sent)} / {bytes(p.total)} to send
            {:else}
              {bytes(p.sent)} / {bytes(p.total)}{p.live ? '' : ' on the server'}
            {/if}
            {#if (p.live?.phase === 'uploading' || p.live?.phase === 'hashing') && p.live.bytes_per_sec > 0} · {bytes(p.live.bytes_per_sec)}/s · {eta(p.total - p.sent, p.live.bytes_per_sec)}{/if}
          </span>
        </div>
        <ProgressBar value={p.live?.phase === 'finishing' ? 100 : percent(p.sent, p.total)} />
        {#if p.live?.phase === 'uploading' && u.info.total_size > p.total}
          <p class="muted small">{bytes(u.info.total_size - p.total)} of {bytes(u.info.total_size)} is already on the server and is skipped.</p>
        {/if}
        {#if u.source_dir}<code class="muted small">{u.source_dir}</code>{/if}
      </div>
    {/each}
  {/if}

  <h3>New upload</h3>
  <div class="form">
    <div class="field">
      <div>
        <div>Files</div>
        {#if scan && scan.only.length}
          <code class="muted">{scan.only.join(', ')}</code>
          <p class="muted small">From {scan.dir} · {scan.file_count} file{scan.file_count === 1 ? '' : 's'} · {bytes(scan.total_size)}</p>
        {:else if scan}
          <code class="muted">{scan.dir}</code>
          <p class="muted small">{scan.file_count} files · {bytes(scan.total_size)}</p>
        {:else}
          <p class="muted small">
            PC game: choose its folder. Console game: choose the game file (ROM / ISO); only it
            (and a disc's .cue/.bin or .m3u files) is uploaded.
          </p>
        {/if}
      </div>
      <div class="buttons">
        <button onclick={pickFolder}>Choose folder…</button>
        <button onclick={pickFile}>Choose game file…</button>
      </div>
    </div>

    {#if scan && targets}
      <div class="field">
        <div>Game</div>
        <div class="choice">
          <label class="inline"><input type="radio" bind:group={mode} value="existing" disabled={games.length === 0} /> Existing game</label>
          <label class="inline"><input type="radio" bind:group={mode} value="new" /> New game</label>
        </div>
      </div>

      {#if mode === 'existing'}
        <label class="field">
          <div>Add a version to</div>
          <select bind:value={gameId}>
            <option value="">Choose a game…</option>
            {#each games as g (g.id)}
              <option value={g.id}>{g.title ?? g.folder}{g.archived ? ' (archived)' : ''}</option>
            {/each}
          </select>
        </label>
      {:else}
        <label class="field">
          <div>
            <div>Game folder</div>
            <p class="muted small">The game's folder name on the server.</p>
            {#if folderTaken}<p class="error small">That folder is already a game. Choose it under "Existing game".</p>{/if}
          </div>
          <input bind:value={newFolder} placeholder="My Game" />
        </label>
        <label class="field">
          <div>
            <div>Title</div>
            <p class="muted small">Optional; the server can look it up.</p>
          </div>
          <input bind:value={newTitle} placeholder="My Game" />
        </label>
        {#if (targets.libraries.length ?? 0) > 1}
          <label class="field">
            <div>Library</div>
            <select bind:value={library}>
              {#each targets.libraries as l (l.id)}<option value={l.id}>{l.id}{l.storage ? ` (${l.storage})` : ''}</option>{/each}
            </select>
          </label>
        {/if}
      {/if}

      <label class="field">
        <div>
          <div>Version name</div>
          <p class="muted small">Becomes the version's folder name, e.g. 1.4.0.0-{platform}.</p>
          {#if nameTaken}<p class="error small">This game already has a version with that name.</p>{/if}
        </div>
        <input bind:value={versionName} placeholder="1.0.0-{platform}" />
      </label>

      <label class="field">
        <div>Platform</div>
        <select bind:value={platform}>
          <option value="linux">Linux</option>
          <option value="windows">Windows</option>
          <option value="macos">macOS</option>
          <optgroup label="Consoles (emulator)">
            {#each consolePlatforms as p}<option value={p}>{platformLabel(p)}</option>{/each}
          </optgroup>
        </select>
        {#if isConsole(platform)}<p class="muted small">Played with an emulator (Settings → Emulators). The launch file is the game image.</p>{/if}
      </label>

      {#if isConsole(platform)}
        <label class="field">
          <div>
            <div>Title ID</div>
            <p class="muted small">
              Needed for save sync. Switch: the 16-character ID Eden shows (Properties). GameCube/Wii:
              the 6-character game ID Dolphin shows. PSP: the disc ID (e.g. ABCD-12345). Leave empty
              for retro systems.
            </p>
          </div>
          <input bind:value={titleId} placeholder="Optional" />
        </label>
      {/if}

      <label class="field">
        <div>
          <div>{isConsole(platform) ? 'Launch file' : 'Launch command'}</div>
          <p class="muted small">{isConsole(platform) ? 'The game image inside the upload.' : 'Program path inside the folder, then any arguments.'}</p>
        </div>
        <input bind:value={launch} list="launch-candidates" placeholder="Game.exe" />
      </label>

      <label class="field">
        <div>
          <div>Setup command</div>
          <p class="muted small">Optional. Runs once before the first launch.</p>
        </div>
        <input bind:value={setup} list="launch-candidates" placeholder="None" />
      </label>
      <datalist id="launch-candidates">
        {#each scan.launch_candidates as c}<option value={c}></option>{/each}
      </datalist>

      <label class="field">
        <div>Channel</div>
        <select bind:value={channel}>
          <option value="stable">Stable</option>
          <option value="beta">Beta</option>
        </select>
      </label>

      <label class="field">
        <div>
          <div>Make current</div>
          <p class="muted small">Players on this channel get it as an update.</p>
        </div>
        <input type="checkbox" bind:checked={makeCurrent} />
      </label>

      <div class="actions">
        <button class="primary" disabled={!ready || starting} onclick={start}>
          {starting ? 'Starting…' : `Upload ${bytes(scan.total_size)}`}
        </button>
      </div>
    {/if}
  </div>
</div>

<style>
  .intro {
    margin: 6px 0 8px;
  }
  h3 {
    margin: 28px 0 12px;
    color: var(--muted);
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
  .item {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 14px 16px;
    margin-bottom: 8px;
    display: grid;
    gap: 10px;
    max-width: 760px;
  }
  .row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
  }
  .buttons {
    display: flex;
    gap: 8px;
  }
  .form {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 6px 18px;
    max-width: 760px;
  }
  .field {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 20px;
    padding: 14px 0;
    border-top: 1px solid var(--border);
  }
  .field:first-child {
    border-top: none;
  }
  .field > div:first-child {
    display: grid;
    gap: 4px;
  }
  .field input:not([type]),
  .field select {
    width: 300px;
    max-width: 100%;
  }
  .choice {
    display: flex;
    gap: 16px;
  }
  .inline {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    padding: 14px 0;
    border-top: 1px solid var(--border);
  }
  .small {
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
  input[type='checkbox'] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
  }
</style>
