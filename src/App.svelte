<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc, on } from './lib/ipc';
  import { app, attempt, openGame, signedOut, toast, type View } from './lib/state.svelte';
  import Toasts from './components/Toasts.svelte';
  import ProblemNotice from './components/ProblemNotice.svelte';
  import Pair from './views/Pair.svelte';
  import Setup from './views/Setup.svelte';
  import Library from './views/Library.svelte';
  import { bytes, eta, percent, phaseLabel } from './lib/format';
  import Downloads from './views/Downloads.svelte';
  import Settings from './views/Settings.svelte';
  import Uploads from './views/Uploads.svelte';
  import TvMode from './tv/TvMode.svelte';
  import { enterTv, exitTv } from './tv/mode';

  let loading = $state(true);

  // First run after pairing: library folder, runner check, cloud saves.
  let setupNeeded = $state(false);
  async function loadSession() {
    app.session = (await attempt(ipc.session)) ?? null;
    if (app.session?.signed_in) {
      const s = await attempt(ipc.settings);
      setupNeeded = !!s && !s.setup_done;
    }
  }

  onMount(() => {
    const unlisten = [
      on('downloads:progress', (p) => (app.download = p)),
      on('downloads:finished', (f) => {
        app.download = null;
        if (f.ok) toast(`${f.title} is ready to play`);
        else if (f.error) toast(`${f.title}: ${f.error}`, true);
      }),
      on('library:changed', () => app.libraryTick++),
      on('moves:finished', (f) => {
        if (!f.ok) toast(`Couldn't move ${f.title}: ${f.error ?? 'something went wrong'}`, true);
        else toast(f.note ?? `${f.title} was moved.`, !!f.note);
      }),
      on('session:expired', () => {
        signedOut();
        toast('This device was signed out. Pair it again to continue.', true);
      }),
      on('game:error', (e) => toast(e.message, true)),
      on('problem:new', (p) => {
        app.problem = p;
        app.problemsTick++;
      }),
      on('problems:changed', () => {
        app.problemsTick++;
        if (app.problem) {
          const id = app.problem.id;
          attempt(ipc.problems).then((v) => {
            const fresh = v?.entries.find((e) => e.id === id);
            if (fresh && app.problem?.id === id) app.problem = fresh;
          });
        }
      }),
      on('tray:open-game', (id) => {
        app.autoPlay = id;
        openGame(id);
      }),
      on('tv:enter', () => app.session?.signed_in && enterTv()),
      on('update:available', (u) => (app.update = u)),
      on('update:progress', (p) => (app.updateProgress = p)),
      on('update:note', (n) => toast(n.text, n.error)),
      on('uploads:progress', (p) => (app.uploads[p.id] = p)),
      on('uploads:changed', () => {
        delete app.uploads.preparing;
        app.uploadTick++;
      }),
      on('uploads:finished', (u) => {
        delete app.uploads[u.id];
        delete app.uploads.preparing;
        app.uploadTick++;
        if (u.ok) toast(`${u.title} ${u.version_name} uploaded. It's ready to download.`);
        else if (u.error) toast(`Upload of ${u.title} ${u.version_name}: ${u.error}`, true);
      }),
    ];

    (async () => {
      app.info = await ipc.appInfo();
      await loadSession();
      app.download = (await ipc.downloads()).active;
      loading = false;
      // `--tv` or Settings → Start in TV mode.
      if (app.session?.signed_in && (await attempt(ipc.tvStart))) enterTv();
    })();

    return () => unlisten.forEach((p) => p.then((f) => f()));
  });

  // Uploading is for admins only (the server refuses everyone else).
  const nav = $derived(
    [
      { view: 'library' as View, label: 'Library' },
      { view: 'downloads' as View, label: 'Downloads' },
      ...(app.session?.me?.user?.is_admin ? [{ view: 'uploads' as View, label: 'Upload' }] : []),
      { view: 'settings' as View, label: 'Settings' },
    ],
  );

  // Set when installing failed (password prompt closed, package manager refused):
  // the bar then also offers the download page.
  let installFailed = $state(false);

  async function installUpdate() {
    installFailed = false;
    app.updateProgress = { done: 0, total: null };
    const ok = await attempt(ipc.updateInstall);
    // On success the app restarts; we only get here if it failed.
    if (ok === undefined) {
      app.updateProgress = null;
      installFailed = true;
    }
  }

  // A .deb/.rpm update shows the system password prompt once it's downloaded.
  const waitingForPassword = $derived(
    !!app.update?.needs_password &&
      !!app.updateProgress &&
      (app.update.ready || (!!app.updateProgress.total && app.updateProgress.done >= app.updateProgress.total)),
  );

  const showUpdate = $derived(
    !!app.update?.available && app.update.version !== app.updateDismissed,
  );

  // Ctrl/Cmd+F: jump to the library search from anywhere.
  function onKey(e: KeyboardEvent) {
    if (!app.session?.signed_in || e.key.toLowerCase() !== 'f' || e.altKey || e.shiftKey) return;
    if (!(e.ctrlKey || e.metaKey)) return;
    e.preventDefault();
    if (app.view !== 'library' && app.view !== 'game') app.view = 'library';
    app.focusSearch = true;
  }

  // Pairing again happens in the normal window.
  $effect(() => {
    if (app.tv && !loading && !app.session?.signed_in) exitTv();
  });

  const userName = $derived(
    app.session?.me?.user?.display_name ?? app.session?.me?.user?.username ?? null,
  );
</script>

<svelte:window onkeydown={onKey} />

{#if loading}
  <div class="center muted">Loading…</div>
{:else if !app.session?.signed_in}
  <Pair onpaired={loadSession} serverUrl={app.session?.server_url ?? ''} />
{:else if app.tv}
  <TvMode />
{:else if setupNeeded}
  <Setup ondone={() => (setupNeeded = false)} />
{:else}
  <div class="shell">
    <header class="topbar">
      <div class="brand">FERRIC</div>
      <nav>
        {#each nav as item}
          <button
            class:active={app.view === item.view || (item.view === 'library' && app.view === 'game')}
            onclick={() => (app.view = item.view)}
          >
            {item.label}
            {#if (item.view === 'downloads' && app.download) || (item.view === 'uploads' && Object.keys(app.uploads).length)}
              <span class="badge" aria-label="active">●</span>
            {/if}
          </button>
        {/each}
      </nav>
      <button class="tvbtn" onclick={enterTv} title="Fullscreen library for a TV or a controller">TV mode</button>
      <div class="who" title={app.session.server_url}>
        {#if app.session.offline}
          <span class="offline">Offline</span>
        {/if}
        {#if userName}<span class="avatar" aria-hidden="true">{userName.slice(0, 1).toUpperCase()}</span><span class="name">{userName}</span>{/if}
      </div>
    </header>
    {#if app.session.compat && app.session.compat.status !== 'ok'}
      <div class="compatbar" role="alert">
        <span>{app.session.compat.message}</span>
        {#if app.session.compat.status === 'update_app' && !app.update}
          <button class="small" onclick={() => attempt(ipc.updateOpenPage)}>Get the latest version</button>
        {/if}
      </div>
    {/if}
    {#if showUpdate && app.update}
      <div class="updatebar" role="status">
        {#if waitingForPassword}
          <span>Installing Ferric {app.update.version}…</span>
          <span class="muted">Enter your password in the system prompt. Ferric restarts when it's done.</span>
        {:else if app.updateProgress}
          <span>Updating to Ferric {app.update.version}…</span>
          <span class="dl-track"><span style="width: {app.updateProgress.total ? Math.floor(percent(app.updateProgress.done, app.updateProgress.total)) : 5}%"></span></span>
          <span class="muted">Ferric restarts when it's done.</span>
        {:else}
          {#if app.update.can_install}
            <span>
              <strong>Ferric {app.update.version}</strong>
              {app.update.ready ? 'is ready to install' : 'is available'}. You have {app.update.current}.
              {#if app.update.needs_password}
                <span class="muted">Installing asks for your password in a system prompt.</span>
              {/if}
            </span>
            <button class="play small" onclick={installUpdate}>{app.update.ready ? 'Restart to update' : 'Update and restart'}</button>
            {#if installFailed}
              <button class="small" onclick={() => attempt(ipc.updateOpenPage)}>Download instead</button>
            {/if}
            <button class="small" onclick={() => attempt(ipc.updateOpenPage)}>What's new</button>
          {:else}
            <span>
              <strong>Ferric {app.update.version}</strong> is available. You have {app.update.current}.
              {#if app.update.blocked}<span class="muted">{app.update.blocked}</span>{/if}
            </span>
            <button class="play small" onclick={() => attempt(ipc.updateOpenPage)}>Download</button>
          {/if}
          <button class="link small" onclick={() => (app.updateDismissed = app.update?.version ?? null)}>Later</button>
        {/if}
      </div>
    {/if}
    {#if app.problem}
      <ProblemNotice problem={app.problem} />
    {/if}
    <main>
      {#if app.view === 'library' || app.view === 'game'}
        <Library />
      {:else if app.view === 'downloads'}
        <Downloads />
      {:else if app.view === 'uploads'}
        <Uploads />
      {:else if app.view === 'settings'}
        <Settings />
      {/if}
    </main>
    {#if app.download && app.view !== 'downloads'}
      {@const dl = app.download}
      <button class="dlbar" onclick={() => (app.view = 'downloads')} title="Open Downloads">
        <span class="dl-title">{phaseLabel(dl.phase)} {dl.title}</span>
        <span class="dl-track"><span style="width: {percent(dl.done_bytes, dl.total_bytes)}%"></span></span>
        <span class="muted dl-meta">
          {Math.floor(percent(dl.done_bytes, dl.total_bytes))}%
          {#if dl.phase === 'downloading' && dl.bytes_per_sec > 0} · {bytes(dl.bytes_per_sec)}/s · {eta(dl.total_bytes - dl.done_bytes, dl.bytes_per_sec)}{/if}
        </span>
      </button>
    {/if}
  </div>
{/if}

<Toasts />

<style>
  .center {
    display: grid;
    place-items: center;
    height: 100vh;
  }
  .shell {
    display: flex;
    flex-direction: column;
    height: 100vh;
  }
  .topbar {
    display: flex;
    align-items: center;
    gap: 28px;
    padding: 0 20px;
    height: 56px;
    background: linear-gradient(180deg, #1a2638, var(--surface));
    border-bottom: 1px solid var(--border);
    box-shadow: 0 2px 10px rgb(0 0 0 / 0.35);
    z-index: 2;
  }
  .brand {
    font-weight: 800;
    font-size: 18px;
    letter-spacing: 0.16em;
    color: var(--accent);
  }
  nav {
    display: flex;
    gap: 4px;
    height: 100%;
  }
  nav button {
    background: none;
    border: none;
    border-radius: 0;
    border-bottom: 3px solid transparent;
    padding: 0 14px;
    height: 100%;
    color: var(--muted);
    font-size: 15px;
    font-weight: 700;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    display: flex;
    align-items: center;
    gap: 6px;
  }
  nav button:hover:not(:disabled) {
    color: var(--text);
    border-color: transparent;
    border-bottom-color: var(--surface-3);
  }
  nav button.active {
    color: var(--text);
    border-bottom-color: var(--primary-hover);
  }
  .badge {
    color: var(--play-hover);
    font-size: 10px;
  }
  .tvbtn {
    margin-left: auto;
    padding: 5px 12px;
    font-size: 13px;
    font-weight: 600;
  }
  .who {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }
  .avatar {
    width: 30px;
    height: 30px;
    border-radius: 4px;
    display: grid;
    place-items: center;
    font-weight: 700;
    background: linear-gradient(135deg, var(--accent), #b9512a);
    color: #fff;
    flex-shrink: 0;
  }
  .name {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .offline {
    color: var(--danger);
    font-size: 12px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.06em;
  }
  main {
    flex: 1;
    overflow: hidden;
    min-height: 0;
  }
  /* Update offer under the top bar. */
  .updatebar {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 20px;
    background: linear-gradient(90deg, #1f3a2a, var(--surface));
    border-bottom: 1px solid var(--border);
    font-size: 13px;
  }
  .compatbar {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 20px;
    background: linear-gradient(90deg, #4a1f24, var(--surface));
    border-bottom: 1px solid var(--border);
    font-size: 13px;
  }
  .compatbar > span:first-child {
    margin-right: auto;
  }
  .updatebar > span:first-child {
    margin-right: auto;
  }
  .updatebar .dl-track {
    flex: 1;
    max-width: 320px;
  }
  .small {
    padding: 5px 12px;
    font-size: 13px;
  }
  /* Slim download status along the bottom while something is downloading. */
  .dlbar {
    display: grid;
    grid-template-columns: minmax(0, auto) minmax(120px, 1fr) auto;
    align-items: center;
    gap: 16px;
    padding: 8px 20px;
    border: none;
    border-top: 1px solid var(--border);
    border-radius: 0;
    background: var(--surface);
    text-align: left;
    font-size: 13px;
  }
  .dlbar:hover:not(:disabled) {
    background: var(--surface-2);
    border-color: var(--border);
  }
  .dl-title {
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .dl-track {
    height: 6px;
    border-radius: 3px;
    background: var(--bg);
    overflow: hidden;
  }
  .dl-track span {
    display: block;
    height: 100%;
    background: var(--primary-hover);
  }
  .dl-meta {
    white-space: nowrap;
  }
</style>
