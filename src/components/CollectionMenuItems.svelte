<script lang="ts">
  // The favourite and collection entries of a game's context menu.
  import { FAVOURITES, isMember, lists, listName, setMember } from '../lib/collections.svelte';

  let { gameId, onpick }: { gameId: string; onpick: () => void } = $props();

  const custom = $derived(lists().filter((c) => c.id !== FAVOURITES));
  const favourite = $derived(isMember(FAVOURITES, gameId));

  function toggle(id: string) {
    const member = !isMember(id, gameId);
    onpick();
    setMember(id, gameId, member);
  }
</script>

{#if lists().length}
  <hr />
  <button role="menuitem" onclick={() => toggle(FAVOURITES)}>
    {favourite ? 'Remove from favourites' : 'Add to favourites'}
  </button>
  {#each custom as c (c.id)}
    <button role="menuitemcheckbox" aria-checked={isMember(c.id, gameId)} onclick={() => toggle(c.id)}>
      <span class="check" aria-hidden="true">{isMember(c.id, gameId) ? '✓' : ''}</span>{listName(c)}
    </button>
  {/each}
{/if}

<style>
  button {
    border: none;
    background: none;
    text-align: left;
    padding: 6px 10px;
    border-radius: 4px;
    font-size: 13px;
    max-width: 280px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  button:hover:not(:disabled),
  button:focus-visible {
    background: var(--surface-3);
    outline: none;
  }
  .check {
    display: inline-block;
    width: 1.4em;
  }
  hr {
    border: none;
    border-top: 1px solid var(--border);
    margin: 4px 2px;
  }
</style>
