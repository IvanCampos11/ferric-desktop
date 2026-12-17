<script lang="ts">
  import { tick } from 'svelte';
  import ProgressBar from '../components/ProgressBar.svelte';
  import { ago, bytes, duration, eta, isConsole, percent, phaseLabel, platformLabel } from '../lib/format';
  import { ipc } from '../lib/ipc';
  import { app, assetUrl, attempt, toast } from '../lib/state.svelte';
  import type { GameDetail, SaveConflict } from '../lib/types';
  import { ensureFocus } from './focus';
  import TvConflict from './TvConflict.svelte';

  let { gameId }: { gameId: string } = $props();

  let detail = $state<GameDetail | null>(null);
  let busy = $state(false);
  let launching = $state(false);
  let confirmUninstall = $state(false);
  let conflict = $state<SaveConflict | null>(null);

  $effect(() => {
    app.libraryTick;
    attempt(() => ipc.game(gameId)).then((d) => {
      if (d) detail = d;
    });
  });

  // Buttons come and go with the game's state (Install becomes Pause, and so
  // on); keep focus on something.
  $effect(() => {
    detail;
    confirmUninstall;
    busy;
    tick().then(ensureFocus);
  });

  const entry = $derived(detail?.entry);
  const game = $derived(entry?.game);
  const title = $derived(game?.title ?? game?.slug ?? gameId);
  const banner = $derived(assetUrl(game?.banner_url ?? game?.cover_url));
  const dl = $derived(app.download?.game_id === gameId ? app.download : null);
  const installed = $derived(entry?.installed?.version ?? null);
  const canUninstall = $derived(
    !!entry?.installed && !['running', 'downloading', 'queued'].includes(entry.status),
  );

  async function run(fn: () => Promise<unknown>) {
    busy = true;
    await attempt(fn);
    busy = false;
  }

  async function play(skipSync = false) {
    launching = true;
    const r = await attempt(() => ipc.launch(gameId, skipSync));
    launching = false;
    if (r?.conflict) conflict = r.conflict;
    else if (r?.notice) toast(r.notice);
  }

  async function keep(which: 'cloud' | 'local') {
    conflict = null;
    launching = true;
    const ok = await attempt(() => ipc.resolveSaves(gameId, which));
    launching = false;
    if (ok !== undefined) await play();
  }

  async function uninstall() {
    confirmUninstall = false;
    await run(async () => {
      await ipc.uninstall(gameId);
      toast(`${title} was uninstalled`);
    });
  }

  /** B / Esc: closes what's open on this page. False when there's nothing, so the page closes. */
  export function back(): boolean {
    if (conflict) {
      conflict = null;
      return true;
    }
    if (confirmUninstall) {
      confirmUninstall = false;
      return true;
    }
    return false;
  }
</script>

<div class="game">
  <div class="hero" style={banner ? `background-image: url('${banner}')` : ''}></div>
  {#if !detail || !entry || !game}
    <p class="muted loading">Loading…</p>
  {:else}
    <div class="body">
      <h1>{title}</h1>
      <p class="facts muted">
        {#if entry.status === 'running'}<span class="playing">Playing now</span> ·{/if}
        {#if game.playtime?.last_played_at}Last played {ago(game.playtime.last_played_at)} ·{/if}
        {game.playtime && game.playtime.total_seconds > 0 ? `${duration(game.playtime.total_seconds)} played` : 'Never played'}
        {#if installed} · Version {installed.name ?? installed.id}{:else if entry.target} · {bytes(entry.target.total_size)}{/if}
        {#if entry.target && isConsole(entry.target.platform)} · {platformLabel(entry.target.platform)}{/if}
      </p>

      <div class="actions" data-tv-row>
        {#if confirmUninstall}
          <span class="ask">Uninstall {title}?</span>
          <button class="danger" data-tv onclick={uninstall}>Uninstall</button>
          <button data-tv data-tv-default onclick={() => (confirmUninstall = false)}>Keep it</button>
        {:else}
          {#if entry.status === 'running'}
            <button class="play" data-tv data-tv-default disabled={busy} onclick={() => run(() => ipc.stop(gameId))}>Stop</button>
          {:else if entry.status === 'installed'}
            <button class="play" data-tv data-tv-default disabled={busy || launching} onclick={() => play()}>
              {launching ? 'Syncing saves…' : 'Play'}
            </button>
          {:else if entry.status === 'update_available'}
            <button class="play" data-tv data-tv-default disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
              Update{entry.target?.name ? ` to ${entry.target.name}` : ''}
            </button>
            <button data-tv disabled={busy || launching} onclick={() => play()}>{launching ? 'Syncing saves…' : 'Play anyway'}</button>
          {:else if entry.status === 'not_installed'}
            <button class="play" data-tv data-tv-default disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
              Install{entry.target ? ` · ${bytes(entry.target.total_size)}` : ''}
            </button>
          {:else if entry.status === 'interrupted'}
            <button class="play" data-tv data-tv-default disabled={busy}
              onclick={() => run(() => ipc.install(gameId, entry?.installed?.pending_target?.id ?? null))}>Resume download</button>
          {:else if entry.status === 'queued'}
            <button data-tv data-tv-default disabled={busy} onclick={() => run(() => ipc.cancelDownload(gameId))}>Remove from queue</button>
          {:else if entry.status === 'downloading'}
            <button data-tv data-tv-default disabled={busy} onclick={() => run(() => ipc.cancelDownload(gameId))}>Pause download</button>
          {:else}
            <span class="ask muted">No version for this computer yet</span>
          {/if}
          {#if canUninstall}
            <button class="danger" data-tv disabled={busy} onclick={() => (confirmUninstall = true)}>Uninstall</button>
          {/if}
        {/if}
      </div>

      {#if entry.status === 'downloading' || entry.status === 'queued'}
        <div class="progress">
          <div class="line">
            <span>{entry.status === 'queued' ? 'Queued' : dl ? phaseLabel(dl.phase) : 'Starting'}</span>
            {#if dl && dl.total_bytes > 0}
              <span class="muted">
                {Math.floor(percent(dl.done_bytes, dl.total_bytes))}% · {bytes(dl.done_bytes)} / {bytes(dl.total_bytes)}
                {#if dl.phase === 'downloading' && dl.bytes_per_sec > 0} · {bytes(dl.bytes_per_sec)}/s · {eta(dl.total_bytes - dl.done_bytes, dl.bytes_per_sec)}{/if}
              </span>
            {/if}
          </div>
          <ProgressBar value={dl ? percent(dl.done_bytes, dl.total_bytes) : 0} />
        </div>
      {/if}

      {#if game.description}<p class="description">{game.description}</p>{/if}
    </div>
  {/if}
</div>

{#if conflict}
  <TvConflict
    {conflict}
    {title}
    onkeep={keep}
    onskip={() => {
      conflict = null;
      play(true);
    }}
    oncancel={() => (conflict = null)}
  />
{/if}

<style>
  .game {
    position: relative;
    min-height: 100%;
  }
  .hero {
    position: absolute;
    inset: 0 0 auto;
    height: 62vh;
    background: linear-gradient(135deg, var(--surface-3), var(--surface)) center / cover;
    mask-image: linear-gradient(rgb(0 0 0 / 0.85), transparent);
    opacity: 0.55;
  }
  .loading {
    position: relative;
    padding: 2em var(--pad-x);
  }
  .body {
    position: relative;
    padding: 24vh var(--pad-x) 2em;
    display: grid;
    gap: 0.9em;
    max-width: 70em;
  }
  h1 {
    font-size: 2.3em;
    font-weight: 800;
    line-height: 1.1;
    text-shadow: 0 2px 12px rgb(0 0 0 / 0.6);
  }
  .facts {
    font-size: 0.95em;
  }
  .playing {
    color: var(--play-hover);
    font-weight: 700;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.8em;
    margin-top: 0.4em;
  }
  .actions button {
    min-width: 8em;
  }
  .actions .play {
    min-width: 11em;
  }
  .ask {
    font-weight: 600;
  }
  .progress {
    display: grid;
    gap: 0.4em;
    max-width: 40em;
  }
  .line {
    display: flex;
    justify-content: space-between;
    gap: 1em;
    font-size: 0.9em;
  }
  .description {
    max-width: 52em;
    line-height: 1.45;
    color: var(--muted);
    display: -webkit-box;
    -webkit-line-clamp: 6;
    line-clamp: 6;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
</style>
