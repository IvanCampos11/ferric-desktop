<script lang="ts">
  // Extra arguments, environment variables and Linux tools for one game.
  // Saved as soon as a field is left or a box is ticked.
  import { errorMessage, ipc } from '../lib/ipc';
  import { attempt } from '../lib/state.svelte';
  import type { LaunchOptionsView } from '../lib/types';

  let { gameId }: { gameId: string } = $props();

  let view = $state<LaunchOptionsView | null>(null);
  let error = $state('');

  $effect(() => {
    const id = gameId;
    view = null;
    error = '';
    attempt(() => ipc.launchOptions(id)).then((v) => {
      if (v && id === gameId) view = v;
    });
  });

  async function save() {
    if (!view) return;
    try {
      await ipc.setLaunchOptions(gameId, view.options);
      error = '';
    } catch (e) {
      error = errorMessage(e);
    }
  }
</script>

{#if view}
  <div class="box">
    <h3>Launch options</h3>
    <label>
      Extra arguments
      <input bind:value={view.options.arguments} onchange={save} placeholder={'-windowed --name "Two words"'} spellcheck="false" />
    </label>
    <label>
      Environment variables
      <textarea bind:value={view.options.environment} onchange={save} rows="3" placeholder="NAME=value" spellcheck="false"></textarea>
    </label>
    {#if view.linux}
      <!-- A tool that has gone missing can still be unticked. -->
      <label class="check">
        <input type="checkbox" bind:checked={view.options.mangohud} onchange={save}
          disabled={!view.mangohud_available && !view.options.mangohud} />
        MangoHud overlay{view.mangohud_available ? '' : ' (not installed)'}
      </label>
      <label class="check">
        <input type="checkbox" bind:checked={view.options.gamemode} onchange={save}
          disabled={!view.gamemode_available && !view.options.gamemode} />
        GameMode{view.gamemode_available ? '' : ' (not installed)'}
      </label>
    {/if}
    {#if error}<p class="error">Not saved: {error}</p>{/if}
    <p class="muted">One variable per line, without quotes around the value. These stay on this computer.</p>
  </div>
{/if}

<style>
  .box {
    min-width: 0;
    background: rgb(22 32 46 / 0.8);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 16px;
    display: grid;
    gap: 10px;
  }
  h3 {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
  }
  label input:not([type='checkbox']),
  textarea {
    width: 100%;
    min-width: 0;
  }
  textarea {
    resize: vertical;
    font-family: monospace;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 8px 10px;
    user-select: text;
  }
  textarea:focus {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  p {
    margin: 0;
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
</style>
