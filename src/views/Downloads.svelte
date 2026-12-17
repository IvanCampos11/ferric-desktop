<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, openGame } from '../lib/state.svelte';
  import { bytes, eta, percent, phaseLabel } from '../lib/format';
  import type { DownloadsView, GameEntry } from '../lib/types';
  import ProgressBar from '../components/ProgressBar.svelte';
  import UpdateAllButton from '../components/UpdateAllButton.svelte';

  let view = $state<DownloadsView>({ active: null, queued: [], paused: false });
  let games = $state<GameEntry[]>([]);

  $effect(() => {
    app.libraryTick;
    attempt(ipc.downloads).then((v) => {
      if (v) view = v;
    });
    // Cached library only, for "Update all".
    ipc.library(false).then(
      (l) => (games = l.games),
      () => {},
    );
  });

  // Live progress comes from events; the snapshot only fills the gap until the first one.
  const active = $derived(app.download ?? view.active);
  const kindLabel = { install: 'Installing', update: 'Updating', verify: 'Verifying' };
</script>

<div class="page">
  <div class="heading">
    <h1>Downloads</h1>
    <div class="actions">
      {#if view.paused}
        <button onclick={() => attempt(ipc.resumeAllDownloads)}>Resume all</button>
      {:else if active || view.queued.length}
        <button onclick={() => attempt(ipc.pauseAllDownloads)}>Pause all</button>
      {/if}
      <UpdateAllButton {games} />
    </div>
  </div>

  {#if view.paused}
    <p class="muted paused">Downloads are paused. Nothing starts until you resume.</p>
  {/if}

  {#if !active && view.queued.length === 0 && !view.paused}
    <p class="muted empty">Nothing downloading.</p>
  {/if}

  {#if active}
    <div class="item active">
      <div class="row">
        <button class="link title" onclick={() => openGame(active.game_id)}>{active.title}</button>
        <button onclick={() => attempt(() => ipc.cancelDownload(active.game_id))}>Pause</button>
      </div>
      <div class="row muted">
        <span>{kindLabel[active.kind]} {active.version_name} · {phaseLabel(active.phase)}</span>
        {#if active.total_bytes > 0}
          <span>
            {bytes(active.done_bytes)} / {bytes(active.total_bytes)}
            {#if active.phase === 'downloading'} · {bytes(active.bytes_per_sec)}/s · {eta(active.total_bytes - active.done_bytes, active.bytes_per_sec)}{/if}
          </span>
        {/if}
      </div>
      <ProgressBar value={percent(active.done_bytes, active.total_bytes)} />
      {#if active.lan_bytes > 0}
        <div class="muted small">
          {bytes(active.lan_bytes)} from other PCs on your network · {bytes(active.server_bytes)} from the server
        </div>
      {/if}
    </div>
  {/if}

  {#if view.queued.length}
    <h3>Up next</h3>
    {#each view.queued as q (q.game_id)}
      <div class="item row">
        <span><button class="link title" onclick={() => openGame(q.game_id)}>{q.title}</button> <span class="muted">{q.version_name}</span></span>
        <button onclick={() => attempt(() => ipc.cancelDownload(q.game_id))}>Remove</button>
      </div>
    {/each}
  {/if}
</div>

<style>
  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  h1 {
    margin-bottom: 24px;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  .paused {
    margin-bottom: 16px;
  }
  h3 {
    margin: 28px 0 12px;
    color: var(--muted);
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
  .empty {
    margin-top: 60px;
    text-align: center;
  }
  .item {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 14px 16px;
    margin-bottom: 8px;
  }
  .item.active {
    display: grid;
    gap: 10px;
  }
  .row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
  }
  .small {
    font-size: 12px;
  }
  .title {
    color: var(--text);
    font-weight: 600;
    font-size: 15px;
  }
</style>
