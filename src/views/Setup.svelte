<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc } from '../lib/ipc';
  import { app, attempt } from '../lib/state.svelte';
  import { bytes } from '../lib/format';
  import type { CompatToolsView, Settings } from '../lib/types';

  let { ondone }: { ondone: () => void } = $props();

  /** Below this, say so: a few modern games fill it on their own. */
  const LOW_SPACE = 20 * 1024 ** 3;

  let settings = $state<Settings | null>(null);
  let free = $state<number | null>(null);
  let compat = $state<CompatToolsView | null>(null);
  let cloudSaves = $state(true);
  let saving = $state(false);

  // Whether the server keeps saves at all. Unknown (offline) counts as yes.
  const serverSaves = $derived(app.session?.me?.server?.cloud_saves ?? true);

  async function loadFree() {
    const dir = settings?.library_dir;
    free = dir ? ((await attempt(() => ipc.diskFree(dir))) ?? null) : null;
  }

  onMount(async () => {
    settings = (await attempt(ipc.settings)) ?? null;
    cloudSaves = settings?.cloud_saves ?? true;
    compat = (await attempt(ipc.compatTools)) ?? null;
    await loadFree();
  });

  async function pickFolder() {
    const dir = await attempt(ipc.pickLibraryDir);
    if (!dir) return;
    const next = await attempt(() => ipc.updateSettings({ library_dir: dir }));
    if (next) {
      settings = next;
      await loadFree();
    }
  }

  async function finish() {
    saving = true;
    const next = await attempt(() => ipc.updateSettings({ cloud_saves: cloudSaves, setup_done: true }));
    saving = false;
    if (next) ondone();
  }
</script>

<div class="wrap">
  <div class="card">
    <h1>Set up this computer</h1>
    <p class="muted">Paired. A few choices before you start. You can change all of them later in Settings.</p>

    {#if settings}
      <section>
        <h3>Where to install games</h3>
        <code class="muted">{settings.library_dir}</code>
        {#if free !== null}
          <p class:warn={free < LOW_SPACE} class="small">
            {bytes(free)} free on this disk.
            {#if free < LOW_SPACE}Games can be large. Pick a roomier disk if you have one.{/if}
          </p>
        {/if}
        <div class="row"><button onclick={pickFolder}>Choose another folder…</button></div>
      </section>

      {#if compat?.supported}
        <section>
          <h3>Windows games</h3>
          {#if compat.error}
            <p class="small error">{compat.error}</p>
            <p class="muted small">
              Install <code>umu-launcher</code> from your distro, or Proton through Steam, so Ferric can run them.
              Native games work without it.
            </p>
          {:else}
            <p class="small">Ready: Ferric will use {compat.automatic ?? 'a compatibility tool'}.</p>
          {/if}
        </section>
      {/if}

      <section>
        <h3>Cloud saves</h3>
        <label class="check">
          <input type="checkbox" bind:checked={cloudSaves} disabled={!serverSaves} />
          Back up my game saves to the server
        </label>
        <p class="muted small">
          {#if serverSaves}
            Saves follow you between computers. Off keeps them on this one only.
          {:else}
            This server doesn't keep saves, so there's nothing to turn on.
          {/if}
        </p>
      </section>

      <section>
        <h3>Controller</h3>
        <p class="muted small">
          Playing from the couch? Ferric has a fullscreen TV mode you can drive with a controller. Open it from
          the button in the top bar, or start Ferric with <code>--tv</code>.
        </p>
      </section>

      <div class="row">
        <button class="primary" onclick={finish} disabled={saving}>{saving ? 'Saving…' : 'Done'}</button>
      </div>
    {:else}
      <p class="muted">Loading…</p>
    {/if}
  </div>
</div>

<style>
  .wrap {
    display: grid;
    place-items: center;
    min-height: 100vh;
    padding: 24px;
  }
  .card {
    width: min(540px, 100%);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 32px;
    display: grid;
    gap: 18px;
  }
  section {
    display: grid;
    gap: 8px;
  }
  h3 {
    margin: 0;
  }
  p {
    margin: 0;
  }
  code {
    word-break: break-all;
  }
  .row {
    display: flex;
    gap: 10px;
  }
  .small {
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
  .warn {
    color: var(--danger);
  }
</style>
