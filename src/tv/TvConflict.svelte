<script lang="ts">
  // Local and cloud saves both changed: pick one before playing.
  import { tick } from 'svelte';
  import { platformLabel, when } from '../lib/format';
  import type { SaveConflict } from '../lib/types';
  import { focusFirst } from './focus';

  let {
    conflict,
    title,
    onkeep,
    onskip,
    oncancel,
  }: {
    conflict: SaveConflict;
    title: string;
    onkeep: (keep: 'cloud' | 'local') => void;
    onskip: () => void;
    oncancel: () => void;
  } = $props();

  $effect(() => {
    tick().then(focusFirst);
  });
</script>

<div class="overlay">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="tv-conflict-title" data-tv-scope>
    <h2 id="tv-conflict-title">Which saves do you want to keep?</h2>
    <p class="muted">
      {#if conflict.local_missing}
        The save files for {title} on this computer are gone.
      {:else if conflict.cloud_empty}
        The saves for {title} were deleted on {conflict.cloud.device_name ?? 'another device'}.
      {:else}
        Your saves for {title} changed on this computer and on another device.
      {/if}
    </p>
    <div class="sides">
      <button class="side" data-tv data-tv-default={conflict.local_missing ? undefined : ''} onclick={() => onkeep('local')}>
        <strong>This computer</strong>
        <span class="muted">{conflict.local_missing ? 'No save files (start over)' : `Changed ${when(conflict.local_modified_at)}`}</span>
      </button>
      <button
        class="side"
        data-tv
        data-tv-default={conflict.local_missing ? '' : undefined}
        disabled={conflict.platform_mismatch}
        onclick={() => onkeep('cloud')}
      >
        <strong>Cloud · {conflict.cloud.device_name ?? 'another device'}</strong>
        <span class="muted">
          {#if conflict.platform_mismatch}
            From the {platformLabel(conflict.cloud.platform)} version, can't be used here
          {:else if conflict.cloud_empty}
            No save files (delete them here too)
          {:else}
            Uploaded {when(conflict.cloud.created_at)}
          {/if}
        </span>
      </button>
    </div>
    <p class="muted small">The saves you don't keep stay available as backups.</p>
    <div class="actions">
      <button data-tv onclick={onskip}>Play without syncing</button>
      <button data-tv onclick={oncancel}>Cancel</button>
    </div>
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.7);
    display: grid;
    place-items: center;
    z-index: 20;
  }
  .dialog {
    width: min(90vw, 46em);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 1.4em 1.6em;
    display: grid;
    gap: 0.9em;
  }
  h2 {
    font-size: 1.3em;
  }
  .sides {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 0.8em;
  }
  .side {
    display: grid;
    gap: 0.3em;
    text-align: left;
    padding: 0.9em 1em;
  }
  .actions {
    display: flex;
    gap: 0.8em;
  }
  .small {
    font-size: 0.8em;
  }
</style>
