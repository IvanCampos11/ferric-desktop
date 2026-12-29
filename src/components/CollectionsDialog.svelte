<script lang="ts">
  // Create, rename and delete collections.
  import { onMount } from 'svelte';
  import {
    collections,
    createCollection,
    deleteCollection,
    FAVOURITES,
    lists,
    renameCollection,
  } from '../lib/collections.svelte';

  let { onclose }: { onclose: () => void } = $props();

  let newName = $state('');
  let editing = $state<{ id: string; name: string } | null>(null);
  let confirmDelete = $state<string | null>(null);
  let input: HTMLInputElement | undefined = $state();

  const custom = $derived(lists().filter((c) => c.id !== FAVOURITES));
  const max = $derived(collections.view?.limits.max_name_length);

  onMount(() => input?.focus());

  async function create(e: SubmitEvent) {
    e.preventDefault();
    if (newName.trim() && (await createCollection(newName))) newName = '';
  }

  async function rename(e: SubmitEvent) {
    e.preventDefault();
    if (editing && (await renameCollection(editing.id, editing.name))) editing = null;
  }

  function onKey(e: KeyboardEvent) {
    if (e.key !== 'Escape') return;
    e.preventDefault();
    onclose();
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="backdrop">
  <div class="dialog" role="dialog" aria-modal="true" aria-label="Collections">
    <h2>Collections</h2>
    <form onsubmit={create}>
      <input placeholder="New collection" aria-label="New collection" maxlength={max} bind:value={newName} bind:this={input} />
      <button type="submit" class="primary" disabled={!newName.trim()}>Create</button>
    </form>
    <ul>
      {#each custom as c (c.id)}
        <li>
          {#if editing?.id === c.id}
            <form onsubmit={rename}>
              <input aria-label="Name" maxlength={max} bind:value={editing.name} />
              <button type="submit">Save</button>
              <button type="button" onclick={() => (editing = null)}>Cancel</button>
            </form>
          {:else}
            <span class="name">{c.name}</span>
            {#if confirmDelete === c.id}
              <button class="danger" onclick={() => deleteCollection(c.id)}>Really delete?</button>
              <button onclick={() => (confirmDelete = null)}>Keep</button>
            {:else}
              <button onclick={() => (editing = { id: c.id, name: c.name })}>Rename</button>
              <button class="danger" onclick={() => (confirmDelete = c.id)}>Delete</button>
            {/if}
          {/if}
        </li>
      {:else}
        <li class="muted">No collections yet.</li>
      {/each}
    </ul>
    <p class="muted">Deleting a collection keeps its games. Add games from a game's page or its right-click menu.</p>
    <button onclick={onclose}>Close</button>
  </div>
</div>

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 15;
    display: grid;
    place-items: center;
    background: rgb(0 0 0 / 0.6);
  }
  .dialog {
    width: min(480px, calc(100vw - 32px));
    max-height: calc(100vh - 32px);
    overflow-y: auto;
    display: grid;
    gap: 14px;
    padding: 20px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }
  form,
  li {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  form input {
    flex: 1;
    min-width: 0;
  }
  li form {
    flex: 1;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 8px;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
</style>
