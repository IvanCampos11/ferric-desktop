<script lang="ts">
  // Queues every installed game with an update. Shown only for two or more;
  // a single update has its own button on the game page.
  import { ipc } from '../lib/ipc';
  import { attempt, toast } from '../lib/state.svelte';
  import { withUpdates } from '../lib/librarySort';
  import type { GameEntry } from '../lib/types';

  let { games }: { games: GameEntry[] } = $props();

  const pending = $derived(withUpdates(games));
  let busy = $state(false);

  async function updateAll() {
    busy = true;
    let queued = 0;
    for (const g of pending) {
      const ok = await attempt(async () => {
        await ipc.install(g.game.id);
        return true;
      });
      if (ok) queued++;
    }
    busy = false;
    if (queued) toast(`Queued ${queued} update${queued === 1 ? '' : 's'}`);
  }
</script>

{#if pending.length >= 2}
  <button class="primary" disabled={busy} onclick={updateAll} title="Download every available update">
    {busy ? 'Queuing…' : `Update all (${pending.length})`}
  </button>
{/if}
