<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, openGame } from '../lib/state.svelte';
  import { percent } from '../lib/format';
  import type { GameEntry, GameStatus } from '../lib/types';
  import Cover from '../components/Cover.svelte';

  let games = $state<GameEntry[]>([]);
  let offline = $state(false);
  let query = $state('');
  let installedOnly = $state(false);
  let refreshing = $state(false);

  async function load(refresh: boolean) {
    refreshing = refresh;
    const view = await attempt(() => ipc.library(refresh));
    refreshing = false;
    if (view) {
      games = view.games;
      offline = view.offline;
    }
  }

  // First load asks the server; later state changes re-read the local cache.
  let first = true;
  $effect(() => {
    app.libraryTick;
    load(first);
    first = false;
  });

  const visible = $derived(
    games.filter((g) => {
      if (installedOnly && !g.installed) return false;
      const q = query.trim().toLowerCase();
      return !q || (g.game.title ?? g.game.slug ?? '').toLowerCase().includes(q);
    }),
  );

  const badges: Partial<Record<GameStatus, string>> = {
    installed: 'Installed',
    update_available: 'Update',
    interrupted: 'Paused',
    queued: 'Queued',
    running: 'Playing',
  };
</script>

<div class="page">
  <header>
    <h1>Library</h1>
    <input type="search" placeholder="Search" bind:value={query} />
    <label class="toggle"><input type="checkbox" bind:checked={installedOnly} /> Installed</label>
    <button onclick={() => load(true)} disabled={refreshing}>{refreshing ? 'Refreshing…' : 'Refresh'}</button>
  </header>

  {#if offline}
    <p class="notice">Can't reach the server. Showing your cached library; installed games still play.</p>
  {/if}

  {#if visible.length === 0}
    <p class="muted empty">
      {games.length === 0 ? 'No games yet. Ask your server admin to add some.' : 'No games match.'}
    </p>
  {:else}
    <div class="grid">
      {#each visible as g (g.game.id)}
        {@const title = g.game.title ?? g.game.slug ?? g.game.id}
        <button class="card" onclick={() => openGame(g.game.id)} title={title}>
          <Cover url={g.game.cover_url} {title} />
          {#if g.status === 'downloading' && app.download?.game_id === g.game.id}
            <div class="progress" style="width: {percent(app.download.done_bytes, app.download.total_bytes)}%"></div>
          {/if}
          {#if badges[g.status]}
            <span class="badge {g.status}">{badges[g.status]}</span>
          {/if}
          <span class="title">{title}</span>
          {#if g.compat}<span class="tag" title="Windows version, runs with Proton">Proton</span>{/if}
        </button>
      {/each}
    </div>
  {/if}
</div>

<style>
  header {
    display: flex;
    gap: 12px;
    align-items: center;
    margin-bottom: 24px;
  }
  header h1 {
    margin-right: auto;
  }
  input[type='search'] {
    width: 220px;
  }
  .toggle {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
  }
  .notice {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 10px 14px;
    margin-bottom: 20px;
    color: var(--muted);
  }
  .empty {
    margin-top: 60px;
    text-align: center;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: 20px;
  }
  .card {
    position: relative;
    background: none;
    border: none;
    padding: 0;
    display: grid;
    gap: 8px;
    text-align: left;
  }
  .card:hover :global(.cover) {
    outline: 2px solid var(--accent);
  }
  .title {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .badge {
    position: absolute;
    top: 8px;
    left: 8px;
    font-size: 11px;
    font-weight: 600;
    padding: 3px 7px;
    border-radius: 4px;
    background: rgb(0 0 0 / 0.75);
  }
  .badge.update_available,
  .badge.running {
    background: var(--accent);
  }
  .tag {
    position: absolute;
    top: 8px;
    right: 8px;
    font-size: 10px;
    font-weight: 600;
    padding: 2px 6px;
    border-radius: 4px;
    background: rgb(0 0 0 / 0.75);
    color: var(--muted);
  }
  .progress {
    position: absolute;
    top: 0;
    left: 0;
    height: 4px;
    background: var(--accent);
    border-radius: var(--radius) 0 0 0;
  }
</style>
