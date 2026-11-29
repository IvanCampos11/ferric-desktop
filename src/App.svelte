<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc, on } from './lib/ipc';
  import { app, attempt, signedOut, toast, type View } from './lib/state.svelte';
  import Toasts from './components/Toasts.svelte';
  import Pair from './views/Pair.svelte';
  import Library from './views/Library.svelte';
  import GameDetail from './views/GameDetail.svelte';
  import Downloads from './views/Downloads.svelte';
  import Settings from './views/Settings.svelte';
  import Uploads from './views/Uploads.svelte';

  let loading = $state(true);

  async function loadSession() {
    app.session = (await attempt(ipc.session)) ?? null;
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
      on('session:expired', () => {
        signedOut();
        toast('This device was signed out. Pair it again to continue.', true);
      }),
      on('game:error', (e) => toast(e.message, true)),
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

  const userName = $derived(
    app.session?.me?.user?.display_name ?? app.session?.me?.user?.username ?? null,
  );
</script>

{#if loading}
  <div class="center muted">Loading…</div>
{:else if !app.session?.signed_in}
  <Pair onpaired={loadSession} serverUrl={app.session?.server_url ?? ''} />
{:else}
  <div class="shell">
    <aside>
      <div class="brand">Ferric</div>
      <nav>
        {#each nav as item}
          <button
            class:active={app.view === item.view || (item.view === 'library' && app.view === 'game')}
            onclick={() => (app.view = item.view)}
          >
            {item.label}
            {#if (item.view === 'downloads' && app.download) || (item.view === 'uploads' && Object.keys(app.uploads).length)}
              <span class="badge">●</span>
            {/if}
          </button>
        {/each}
      </nav>
      <div class="who">
        {#if app.session.offline}
          <span class="offline">Offline</span>
        {/if}
        {#if userName}<div>{userName}</div>{/if}
        <div class="muted small">{app.session.server_url}</div>
      </div>
    </aside>
    <main>
      {#if app.view === 'library'}
        <Library />
      {:else if app.view === 'game' && app.gameId}
        {#key app.gameId}<GameDetail gameId={app.gameId} />{/key}
      {:else if app.view === 'downloads'}
        <Downloads />
      {:else if app.view === 'uploads'}
        <Uploads />
      {:else if app.view === 'settings'}
        <Settings />
      {/if}
    </main>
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
    display: grid;
    grid-template-columns: 200px 1fr;
    height: 100vh;
  }
  aside {
    background: var(--surface);
    border-right: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    padding: 20px 12px;
    gap: 20px;
  }
  .brand {
    font-weight: 700;
    font-size: 18px;
    color: var(--accent);
    padding: 0 10px;
  }
  nav {
    display: grid;
    gap: 2px;
  }
  nav button {
    background: none;
    border: none;
    text-align: left;
    padding: 9px 10px;
    color: var(--muted);
    display: flex;
    justify-content: space-between;
  }
  nav button:hover {
    color: var(--text);
    background: var(--surface-2);
  }
  nav button.active {
    color: var(--text);
    background: var(--surface-2);
  }
  .badge {
    color: var(--accent);
    font-size: 10px;
  }
  .who {
    margin-top: auto;
    padding: 0 10px;
    display: grid;
    gap: 4px;
    overflow: hidden;
  }
  .small {
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .offline {
    color: var(--danger);
    font-size: 12px;
    font-weight: 600;
  }
  main {
    overflow: hidden;
  }
</style>
