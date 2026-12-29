<script lang="ts">
  // On a game's page: mark it as a favourite and choose its collections.
  import {
    collections,
    createCollection,
    FAVOURITES,
    isMember,
    lists,
    listName,
    loadCollections,
    setMember,
  } from '../lib/collections.svelte';
  import { onMount } from 'svelte';

  let { gameId }: { gameId: string } = $props();

  let name = $state('');

  const favourite = $derived(isMember(FAVOURITES, gameId));
  const custom = $derived(lists().filter((c) => c.id !== FAVOURITES));

  onMount(() => {
    if (!collections.view) loadCollections();
  });

  async function create(e: SubmitEvent) {
    e.preventDefault();
    if (name.trim() && (await createCollection(name, gameId))) name = '';
  }
</script>

{#if lists().length}
  <button aria-pressed={favourite} onclick={() => setMember(FAVOURITES, gameId, !favourite)}>
    {favourite ? '★ Favourite' : '☆ Add to favourites'}
  </button>
  <details>
    <summary>Collections</summary>
    <div class="drop">
      {#each custom as c (c.id)}
        <label>
          <input type="checkbox" checked={isMember(c.id, gameId)} onchange={(e) => setMember(c.id, gameId, e.currentTarget.checked)} />
          <span>{listName(c)}</span>
        </label>
      {/each}
      <form onsubmit={create}>
        <input placeholder="New collection" aria-label="New collection" maxlength={collections.view?.limits.max_name_length} bind:value={name} />
        <button type="submit" disabled={!name.trim()}>Add</button>
      </form>
    </div>
  </details>
{/if}

<style>
  details {
    position: relative;
  }
  summary {
    cursor: pointer;
    padding: 8px 14px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  .drop {
    position: absolute;
    z-index: 10;
    top: calc(100% + 4px);
    left: 0;
    width: 260px;
    max-height: 320px;
    overflow-y: auto;
    display: grid;
    gap: 8px;
    padding: 10px;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: 0 8px 24px rgb(0 0 0 / 0.5);
  }
  label {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  form {
    display: flex;
    gap: 6px;
  }
  form input {
    flex: 1;
    min-width: 0;
  }
</style>
