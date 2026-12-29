<script lang="ts">
  // One game's automatic update choice.
  import { ipc } from '../lib/ipc';
  import { attempt } from '../lib/state.svelte';
  import type { AutoUpdateView } from '../lib/types';

  let { gameId }: { gameId: string } = $props();

  let view = $state<AutoUpdateView | null>(null);

  async function load(id: string) {
    const v = await attempt(() => ipc.autoUpdate(id));
    if (v && id === gameId) view = v;
  }

  $effect(() => {
    view = null;
    load(gameId);
  });

  async function choose(value: string) {
    await attempt(() => ipc.setAutoUpdate(gameId, value === '' ? null : value === 'on'));
    await load(gameId);
  }
</script>

{#if view}
  <label>
    Automatic updates
    <select value={view.enabled === null ? '' : view.enabled ? 'on' : 'off'} onchange={(e) => choose(e.currentTarget.value)}>
      <option value="">As in Settings ({view.default_on ? 'on' : 'off'})</option>
      <option value="on">On</option>
      <option value="off">Off</option>
    </select>
  </label>
  <p class="muted">
    Updates like the Update button does: files the new version drops are deleted, and sometimes every file that isn't
    part of the game, including mods. Saves in known save locations are kept.
  </p>
{/if}

<style>
  label {
    display: grid;
    gap: 4px;
  }
  p {
    margin: 0;
    font-size: 12px;
  }
</style>
