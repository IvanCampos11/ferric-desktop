<script lang="ts">
  // Every version of a game's saves the player can go back to: the cloud's
  // history and the local backups Ferric took before replacing saves.
  import { onMount, tick } from 'svelte';
  import { bytes, platformLabel, when } from '../lib/format';
  import { ipc } from '../lib/ipc';
  import { app, attempt, toast } from '../lib/state.svelte';
  import { backupReason } from '../lib/saves';
  import type { CloudSaveStatus, LocalBackup } from '../lib/types';
  import { focusFirst } from './focus';

  let {
    gameId,
    title,
    running,
    onclose,
  }: {
    gameId: string;
    title: string;
    running: boolean;
    onclose: () => void;
  } = $props();

  let status = $state<CloudSaveStatus | null>(null);
  let local = $state<LocalBackup[]>([]);
  let loading = $state(true);
  let busy = $state(false);
  let confirm = $state<{ kind: 'cloud' | 'local'; id: string; label: string } | null>(null);

  async function load() {
    loading = true;
    const [s, l] = await Promise.all([
      ipc.savesStatus(gameId).catch(() => null),
      ipc.saveBackups(gameId).catch(() => [] as LocalBackup[]),
    ]);
    status = s;
    local = l;
    loading = false;
    await tick();
    focusFirst();
  }

  onMount(() => {
    load();
  });

  async function ask(c: { kind: 'cloud' | 'local'; id: string; label: string }) {
    confirm = c;
    await tick();
    focusFirst();
  }

  async function cancelConfirm() {
    confirm = null;
    await tick();
    focusFirst();
  }

  async function restore() {
    const c = confirm;
    if (!c) return;
    confirm = null;
    busy = true;
    const ok = await attempt(() =>
      c.kind === 'cloud' ? ipc.restoreSaveBackup(gameId, c.id) : ipc.restoreLocalBackup(gameId, c.id),
    );
    busy = false;
    if (ok !== undefined) {
      toast("Restored. This computer's previous saves were backed up first.");
      app.libraryTick++;
      onclose();
    }
  }

  /** B / Esc: leaves the confirmation first. False when the panel should close. */
  export function back(): boolean {
    if (confirm) {
      cancelConfirm();
      return true;
    }
    return false;
  }

  const snapshots = $derived(status?.snapshots ?? []);
</script>

<div class="overlay">
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="tv-saves-title" data-tv-scope>
    <h2 id="tv-saves-title">Saves for {title}</h2>
    {#if confirm}
      <p>Replace the saves on this computer with {confirm.label}?</p>
      <p class="muted small">The current saves are backed up first, so you can come back to them.</p>
      <div class="actions">
        <button class="danger" data-tv disabled={busy} onclick={restore}>Replace my saves</button>
        <button data-tv data-tv-default onclick={cancelConfirm}>Keep</button>
      </div>
    {:else if loading}
      <p class="muted">Loading…</p>
    {:else}
      {#if running}<p class="muted small">Quit the game to restore a version.</p>{/if}
      {#if status?.upload_error}<p class="error small">The last upload failed: {status.upload_error}</p>{/if}
      {#if status?.warning}<p class="error small">{status.warning}</p>{/if}
      <div class="lists">
        {#if snapshots.length}
          <section>
            <h3>In the cloud</h3>
            {#each snapshots as snap, i (snap.id)}
              <button
                class="row"
                data-tv
                disabled={busy || running}
                onclick={() => ask({ kind: 'cloud', id: snap.id, label: `the cloud version from ${when(snap.created_at)}` })}
              >
                <span>{when(snap.created_at)}{i === 0 ? ' · current' : ''}</span>
                <span class="muted small">
                  {snap.device_name ?? 'Unknown device'} · {bytes(snap.size)}
                  {#if status?.cloud && snap.platform !== status.cloud.platform} · {platformLabel(snap.platform)}{/if}
                </span>
              </button>
            {/each}
          </section>
        {/if}
        {#if local.length}
          <section>
            <h3>On this computer</h3>
            {#each local as b (b.name)}
              <button
                class="row"
                data-tv
                disabled={busy || running}
                onclick={() => ask({ kind: 'local', id: b.name, label: `the backup from ${when(b.created_at)}` })}
              >
                <span>{when(b.created_at)}</span>
                <span class="muted small">
                  {backupReason(b.reason)} · {b.files != null ? `${b.files} files, ` : ''}{bytes(b.size)}
                </span>
              </button>
            {/each}
          </section>
        {/if}
      </div>
      {#if !snapshots.length && !local.length}<p class="muted">No earlier versions yet.</p>{/if}
      <div class="actions">
        <button data-tv data-tv-default onclick={onclose}>Close</button>
      </div>
    {/if}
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
    width: min(92vw, 56em);
    max-height: 86vh;
    overflow: auto;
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
  h3 {
    font-size: 1em;
    margin-bottom: 0.4em;
  }
  .lists {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(20em, 1fr));
    gap: 1.2em;
  }
  section {
    display: grid;
    gap: 0.4em;
    align-content: start;
  }
  .row {
    display: grid;
    gap: 0.2em;
    text-align: left;
    padding: 0.6em 0.9em;
  }
  .actions {
    display: flex;
    gap: 0.8em;
  }
  .small {
    font-size: 0.8em;
  }
</style>
