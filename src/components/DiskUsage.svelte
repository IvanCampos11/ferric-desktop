<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc, on } from '../lib/ipc';
  import { attempt } from '../lib/state.svelte';
  import { bytes } from '../lib/format';
  import type { MovePhase, MoveProgress, UsageView } from '../lib/usageTypes';

  let usage = $state<UsageView | null>(null);
  let loading = $state(true);
  let progress = $state<MoveProgress | null>(null);
  let confirmRemove = $state<string | null>(null);

  const PHASES: Record<MovePhase, string> = {
    copying: 'Copying',
    verifying: 'Checking the copy',
    switching: 'Switching over',
    cleaning: 'Removing the old folder',
  };

  const total = $derived(usage?.games.reduce((sum, g) => sum + g.bytes, 0) ?? 0);

  async function load() {
    usage = (await attempt(ipc.diskUsage)) ?? usage;
    loading = false;
  }

  onMount(() => {
    load();
    const unlisten = [
      on('moves:progress', (p) => (progress = p)),
      on('moves:finished', () => {
        progress = null;
        load();
      }),
    ];
    return () => unlisten.forEach((p) => p.then((f) => f()));
  });

  /** Picks the folder to move into, or continues towards `parent` after an interruption. */
  async function move(gameId: string, parent: string | null = null) {
    const dest = parent ?? (await attempt(ipc.pickLibraryDir));
    if (!dest) return;
    await attempt(() => ipc.installMove(gameId, dest));
    await load();
  }

  async function remove(gameId: string) {
    confirmRemove = null;
    await attempt(() => ipc.uninstall(gameId));
    await load();
  }
</script>

{#if loading}
  <p class="muted small">Measuring the install folders…</p>
{:else if usage}
  {#each usage.disks as d}
    <p class="small disk">
      <code>{d.path}</code>
      {d.free === null ? '' : `${bytes(d.free)} free`}
      {d.library ? ' · new games go here' : ''}
    </p>
  {/each}

  {#if usage.games.length === 0}
    <p class="muted small">No games are installed.</p>
  {:else}
    <p class="muted small">{usage.games.length} installed, {bytes(total)} in total.</p>
  {/if}

  {#each usage.games as g (g.game_id)}
    <div class="game">
      <div class="info">
        <div>{g.title}</div>
        <code class="muted small">{g.install_dir}</code>
        {#if progress && progress.game_id === g.game_id}
          <div class="small">
            {PHASES[progress.phase]}…
            {#if progress.total > 0}{bytes(progress.done)} of {bytes(progress.total)}{/if}
          </div>
          <progress value={progress.done} max={Math.max(progress.total, 1)}></progress>
        {:else if g.interrupted_parent}
          <div class="small">
            A move to <code>{g.interrupted_parent}</code> was interrupted. The game is still here and works.
          </div>
        {/if}
      </div>
      <div class="size">{bytes(g.bytes)}</div>
      <div class="actions">
        {#if g.interrupted_parent}
          <button disabled={g.busy || g.running} onclick={() => move(g.game_id, g.interrupted_parent)}>Resume move</button>
        {/if}
        <button disabled={!g.ready || g.busy || g.running} onclick={() => move(g.game_id)}>Move…</button>
        {#if confirmRemove === g.game_id}
          <button class="danger" disabled={g.busy || g.running} onclick={() => remove(g.game_id)}>Uninstall</button>
          <button onclick={() => (confirmRemove = null)}>Keep</button>
        {:else}
          <button disabled={g.busy || g.running} onclick={() => (confirmRemove = g.game_id)}>Uninstall…</button>
        {/if}
      </div>
    </div>
  {/each}
{/if}

<style>
  .game {
    display: grid;
    grid-template-columns: 1fr auto auto;
    gap: 12px;
    align-items: center;
    padding: 10px 0;
    border-top: 1px solid var(--border);
  }
  .info {
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  code {
    word-break: break-all;
  }
  .size {
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .actions {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    justify-content: flex-end;
  }
  .small {
    font-size: 12px;
  }
  .disk {
    margin: 0 0 4px;
  }
  progress {
    width: 100%;
  }
</style>
