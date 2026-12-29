<script lang="ts">
  import { onMount } from 'svelte';
  import { FAVOURITES, lists, loadCollections } from '../lib/collections.svelte';
  import { isConsole } from '../lib/format';
  import { platformOf, sorted } from '../lib/librarySort';
  import type { GameEntry } from '../lib/types';
  import TvTile from './TvTile.svelte';

  let { games, onopen }: { games: GameEntry[]; onopen: (gameId: string, tileId: string) => void } = $props();

  const onDisk = (g: GameEntry) => g.status !== 'not_installed' && g.status !== 'unavailable';

  onMount(() => {
    loadCollections();
  });

  // Empty when the server has no collections, which hides the row.
  const favourites = $derived(new Set(lists().find((c) => c.id === FAVOURITES)?.game_ids));

  const rows = $derived(
    [
      {
        key: 'favourites',
        label: 'Favourites',
        items: sorted(games.filter((g) => favourites.has(g.game.id)), 'name'),
      },
      {
        key: 'recent',
        label: 'Recently played',
        items: sorted(
          games.filter((g) => g.game.playtime?.last_played_at),
          'recent',
        ).slice(0, 12),
      },
      { key: 'installed', label: 'Installed', items: sorted(games.filter(onDisk), 'name') },
      { key: 'all', label: 'All games', items: sorted(games, 'name') },
      {
        key: 'consoles',
        label: 'Consoles',
        items: sorted(
          games.filter((g) => {
            const p = platformOf(g);
            return !!p && isConsole(p);
          }),
          'name',
        ),
      },
    ].filter((r) => r.items.length),
  );

  const tileId = (row: string, g: GameEntry) => `tv-${row}-${g.game.id}`;
</script>

{#if rows.length === 0}
  <p class="empty">No games yet. Ask your server admin to add some.</p>
{:else}
  {#each rows as row, i (row.key)}
    <section class="row" data-tv-row aria-label={row.label}>
      <h2>{row.label} <span>{row.items.length}</span></h2>
      <div class="tiles">
        {#each row.items as g (g.game.id)}
          {@const id = tileId(row.key, g)}
          <TvTile entry={g} {id} isDefault={i === 0 && g === row.items[0]} onopen={() => onopen(g.game.id, id)} />
        {/each}
      </div>
    </section>
  {/each}
{/if}

<style>
  .row {
    margin-bottom: 0.7em;
  }
  h2 {
    font-size: 1.15em;
    font-weight: 700;
    margin: 0 0 0.5em var(--pad-x);
  }
  h2 span {
    color: var(--muted);
    font-weight: 500;
    font-size: 0.8em;
    margin-left: 0.3em;
  }
  .tiles {
    display: flex;
    gap: 1.1em;
    overflow-x: hidden;
    /* Room for the focus ring and the scaled tile, since overflow-x: hidden
       clips vertically too. A focused tile grows 3% of its height (about 0.45em
       at 1080p) on each side and its ring sticks out another 0.4em; 1.1em on
       top and 1em below leave a little to spare (the shadow reaches further
       down, but faintly). */
    padding: 1.1em var(--pad-x) 1em;
    scroll-padding: 0 var(--pad-x);
  }
  .empty {
    margin: 2em var(--pad-x);
    color: var(--muted);
    font-size: 1.2em;
  }
</style>
