<script lang="ts">
  import Cover from '../components/Cover.svelte';
  import { percent } from '../lib/format';
  import { titleOf } from '../lib/librarySort';
  import { app } from '../lib/state.svelte';
  import type { GameEntry, GameStatus } from '../lib/types';

  let {
    entry,
    id,
    isDefault = false,
    onopen,
  }: { entry: GameEntry; id: string; isDefault?: boolean; onopen: () => void } = $props();

  const title = $derived(titleOf(entry));
  const dl = $derived(app.download?.game_id === entry.game.id ? app.download : null);

  const badges: Partial<Record<GameStatus, string>> = {
    running: 'Playing',
    update_available: 'Update',
    interrupted: 'Paused',
    queued: 'Queued',
    downloading: 'Downloading',
  };
  const badge = $derived(
    entry.status === 'downloading' && dl ? `${Math.floor(percent(dl.done_bytes, dl.total_bytes))}%` : badges[entry.status],
  );
</script>

<button {id} class="tile" class:dim={entry.status === 'not_installed' || entry.status === 'unavailable'} data-tv data-tv-default={isDefault ? '' : undefined} onclick={onopen} aria-label={title}>
  <Cover url={entry.game.cover_url} {title} />
  {#if badge}<span class="badge {entry.status}">{badge}</span>{/if}
  {#if dl}<span class="track"><span style="width: {percent(dl.done_bytes, dl.total_bytes)}%"></span></span>{/if}
  <span class="name">{title}</span>
</button>

<style>
  .tile {
    position: relative;
    flex: 0 0 auto;
    width: var(--tile-w);
    padding: 0;
    border: none;
    border-radius: 10px;
    background: none;
    display: grid;
    gap: 0.4em;
    text-align: left;
    transition: transform 0.12s ease-out;
    /* Where scrollIntoView (focus.ts) leaves the tile in the scrolling page.
       The top shows the row's heading and the tiles' padding above this tile
       (about 3.2em); the bottom keeps the scaled name clear of the edge. */
    scroll-margin: 4em 0 1.2em;
  }
  .tile :global(.cover) {
    border-radius: 10px;
    box-shadow: 0 6px 18px rgb(0 0 0 / 0.45);
  }
  .tile.dim :global(.cover) {
    filter: saturate(0.55) brightness(0.8);
  }
  .tile:focus,
  .tile:focus-visible {
    outline: none;
  }
  .tile:focus :global(.cover) {
    outline: 0.22em solid var(--accent);
    outline-offset: 0.18em;
  }
  .tile:focus {
    transform: scale(1.06);
    z-index: 1;
  }
  .tile:focus :global(.cover) {
    filter: none;
  }
  .name {
    font-size: 0.85em;
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--muted);
  }
  .tile:focus .name {
    color: var(--text);
  }
  .badge {
    position: absolute;
    top: 0.45em;
    left: 0.45em;
    padding: 0.15em 0.5em;
    border-radius: 4px;
    font-size: 0.7em;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    background: rgb(0 0 0 / 0.75);
  }
  .badge.running {
    background: var(--play);
  }
  .badge.update_available {
    background: var(--primary);
  }
  .track {
    position: absolute;
    left: 0.5em;
    right: 0.5em;
    top: calc(var(--tile-w) * 1.5 - 0.9em);
    height: 0.3em;
    border-radius: 0.15em;
    background: rgb(0 0 0 / 0.6);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
    background: var(--primary-hover);
  }
  @media (prefers-reduced-motion: reduce) {
    .tile {
      transition: none;
    }
    .tile:focus {
      transform: none;
    }
  }
</style>
