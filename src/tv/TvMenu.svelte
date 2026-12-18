<script lang="ts">
  // The Start menu: downloads, the start-up setting, leaving TV mode.
  import { onMount, tick } from 'svelte';
  import { bytes, percent, phaseLabel } from '../lib/format';
  import { ipc } from '../lib/ipc';
  import { app, attempt } from '../lib/state.svelte';
  import type { DownloadsView, Settings } from '../lib/types';
  import { focusFirst } from './focus';
  import { exitTv } from './mode';

  let { onclose }: { onclose: () => void } = $props();

  let settings = $state<Settings | null>(null);
  let downloads = $state<DownloadsView | null>(null);
  let confirmQuit = $state(false);

  async function loadDownloads() {
    downloads = (await attempt(ipc.downloads)) ?? null;
  }

  onMount(async () => {
    tick().then(focusFirst);
    settings = (await attempt(ipc.settings)) ?? null;
    await loadDownloads();
  });

  $effect(() => {
    app.libraryTick;
    loadDownloads();
  });

  async function toggleStartInTv() {
    if (!settings) return;
    const next = await attempt(() => ipc.updateSettings({ start_in_tv: !settings?.start_in_tv }));
    if (next) settings = next;
  }

  async function pauseOrResume() {
    await attempt(downloads?.paused ? ipc.resumeAllDownloads : ipc.pauseAllDownloads);
    await loadDownloads();
  }

  async function exit() {
    onclose();
    await exitTv();
  }

  const dl = $derived(app.download);
  const queued = $derived(downloads?.queued.length ?? 0);
  const anyDownloads = $derived(!!dl || queued > 0 || !!downloads?.paused);
</script>

<div class="overlay">
  <div class="menu" role="dialog" aria-modal="true" aria-label="Menu" data-tv-scope>
    <h2>Ferric</h2>

    <button data-tv data-tv-default onclick={onclose}>Back to the library</button>

    <div class="group">
      <h3>Downloads</h3>
      {#if dl}
        <p>
          {phaseLabel(dl.phase)} {dl.title} · {Math.floor(percent(dl.done_bytes, dl.total_bytes))}%
          {#if dl.phase === 'downloading' && dl.bytes_per_sec > 0}<span class="muted"> · {bytes(dl.bytes_per_sec)}/s</span>{/if}
        </p>
      {:else if downloads?.paused}
        <p class="muted">Paused</p>
      {:else}
        <p class="muted">Nothing downloading</p>
      {/if}
      {#if queued > 0}<p class="muted">{queued} more queued</p>{/if}
      {#if anyDownloads}
        <button data-tv onclick={pauseOrResume}>{downloads?.paused ? 'Resume all downloads' : 'Pause all downloads'}</button>
      {/if}
    </div>

    <div class="group">
      <h3>Settings</h3>
      <button data-tv class="toggle" disabled={!settings} onclick={toggleStartInTv} role="switch" aria-checked={!!settings?.start_in_tv}>
        <span>Start in TV mode</span>
        <span class="state" class:on={settings?.start_in_tv}>{settings?.start_in_tv ? 'On' : 'Off'}</span>
      </button>
      <p class="muted small">Everything else is under Settings outside TV mode.</p>
    </div>

    <div class="group">
      <button data-tv onclick={exit}>Exit TV mode</button>
      {#if confirmQuit}
        <button data-tv class="danger" onclick={() => attempt(ipc.quit)}>Quit Ferric{dl ? ' (the download pauses)' : ''}</button>
      {:else}
        <button data-tv onclick={() => (confirmQuit = true)}>Quit Ferric</button>
      {/if}
    </div>
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.6);
    display: flex;
    justify-content: flex-end;
    z-index: 10;
  }
  .menu {
    width: min(100vw, 26em);
    height: 100%;
    overflow-y: auto;
    background: var(--surface);
    border-left: 1px solid var(--border);
    padding: 1.6em 1.4em;
    display: flex;
    flex-direction: column;
    gap: 0.8em;
  }
  h2 {
    font-size: 1.1em;
    font-weight: 800;
    letter-spacing: 0.16em;
    color: var(--accent);
    text-transform: uppercase;
  }
  h3 {
    font-size: 0.8em;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    color: var(--muted);
  }
  .group {
    display: flex;
    flex-direction: column;
    gap: 0.5em;
    padding-top: 0.8em;
    border-top: 1px solid var(--border);
  }
  button {
    text-align: left;
  }
  .toggle {
    display: flex;
    justify-content: space-between;
    gap: 1em;
  }
  .state {
    color: var(--muted);
    font-weight: 700;
  }
  .state.on {
    color: var(--play-hover);
  }
  .small {
    font-size: 0.8em;
  }
</style>
