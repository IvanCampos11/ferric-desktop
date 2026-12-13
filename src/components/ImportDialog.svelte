<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc } from '../lib/ipc';
  import { app, attempt, toast } from '../lib/state.svelte';
  import { bytes, platformLabel } from '../lib/format';
  import type { ImportCandidate, ImportPreview } from '../lib/types';

  let { gameId, title, onclose }: { gameId: string; title: string; onclose: () => void } = $props();

  let candidates = $state<ImportCandidate[]>([]);
  let preview = $state<ImportPreview | null>(null);
  let checking = $state(false);
  let starting = $state(false);
  let error = $state<string | null>(null);
  let moveIntoLibrary = $state(false);
  let prefix = $state<string | null>(null);

  onMount(async () => {
    candidates = (await attempt(() => ipc.importCandidates(gameId))) ?? [];
  });

  async function check(dir: string, withPrefix: string | null) {
    checking = true;
    error = null;
    preview = null;
    try {
      preview = await ipc.importPreview(gameId, dir, withPrefix);
      prefix = preview.prefix;
      moveIntoLibrary = false;
    } catch (e) {
      error = (e as { message?: string })?.message ?? String(e);
    } finally {
      checking = false;
    }
  }

  async function browse() {
    const dir = await attempt(ipc.importPickDir);
    if (dir) await check(dir, null);
  }

  async function start() {
    if (!preview) return;
    starting = true;
    const done = await attempt(() =>
      ipc.importStart(gameId, {
        root: preview!.root,
        version_id: preview!.version_id,
        move_into_library: moveIntoLibrary,
        prefix,
      }),
    );
    starting = false;
    if (!done) return;
    const saves = done.saves.files
      ? ` Copied ${done.saves.files} save file${done.saves.files === 1 ? '' : 's'} into Ferric's prefix.`
      : '';
    toast(`${title} added. Ferric is checking its files and will fix anything that differs.${saves}`);
    app.libraryTick++;
    onclose();
  }

  const pct = $derived(preview && preview.total_bytes ? Math.floor((100 * preview.matched_bytes) / preview.total_bytes) : 0);
</script>

<div class="overlay" role="presentation" onclick={(e) => e.target === e.currentTarget && !starting && onclose()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="import-title">
    <h2 id="import-title">Use an existing install of {title}</h2>
    <p class="muted">
      Already have this game from the server installed elsewhere (Lutris, a copy, an old install)? Ferric checks the
      folder against the server, takes it over and repairs anything that's different, instead of downloading it all again.
    </p>

    {#if !preview}
      {#if candidates.length}
        <h3>Found in other launchers</h3>
        <div class="cands">
          {#each candidates as c (c.dir)}
            <button class="cand" disabled={checking} onclick={() => check(c.dir, c.prefix)}>
              <span class="cname">{c.name} <span class="muted small">· {c.source}</span></span>
              <code class="muted small">{c.dir}</code>
            </button>
          {/each}
        </div>
      {/if}
      <div class="buttons">
        <button class="primary" disabled={checking} onclick={browse}>{checking ? 'Checking…' : 'Choose folder…'}</button>
        <button disabled={checking} onclick={onclose}>Cancel</button>
      </div>
      {#if error}<p class="error">{error}</p>{/if}
    {:else}
      <dl>
        <dt>Folder</dt><dd><code>{preview.root}</code></dd>
        <dt>Matches</dt>
        <dd>
          Version {preview.version_name ?? preview.version_id} · {platformLabel(preview.platform)} ·
          {preview.matched_files} of {preview.total_files} files ({pct}%)
        </dd>
        <dt>To download</dt><dd>{preview.fetch_bytes ? `at least ${bytes(preview.fetch_bytes)}` : 'probably nothing'} (every file is checked)</dd>
        {#if preview.extra_count}
          <dt>Removed</dt>
          <dd>
            {preview.extra_count} file{preview.extra_count === 1 ? '' : 's'} that aren't part of the game
            <details><summary class="small">Show</summary>{#each preview.extra_sample as f}<div><code class="small">{f}</code></div>{/each}{#if preview.extra_count > preview.extra_sample.length}<div class="small muted">…and {preview.extra_count - preview.extra_sample.length} more</div>{/if}</details>
          </dd>
        {/if}
        {#if preview.prefix}
          <dt>Saves</dt>
          <dd>
            {#if preview.saves.length}
              Copied from <code class="small">{preview.prefix}</code> into Ferric's own prefix:
              {#each preview.saves as s}<div><code class="small">{s}</code></div>{/each}
            {:else}
              No saves found in <code class="small">{preview.prefix}</code>.
            {/if}
            <div class="small muted">The old prefix isn't changed.</div>
          </dd>
        {/if}
      </dl>

      <fieldset>
        <label class="radio"><input type="radio" bind:group={moveIntoLibrary} value={false} /> Keep it where it is</label>
        <label class="radio" class:off={!preview.can_move}>
          <input type="radio" bind:group={moveIntoLibrary} value={true} disabled={!preview.can_move} />
          Move it into Ferric's library (<code class="small">{preview.library_dir}</code>)
          {#if !preview.can_move}<span class="small muted"> · only on the same drive</span>{/if}
        </label>
      </fieldset>
      <p class="small muted">
        From now on Ferric manages this folder: updates, repairs, and Uninstall deletes it. The other launcher's
        shortcut won't be updated.
      </p>
      <div class="buttons">
        <button class="play" disabled={starting} onclick={start}>{starting ? 'Starting…' : 'Import and check files'}</button>
        <button disabled={starting} onclick={() => (preview = null)}>Back</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .overlay {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.6);
    display: grid;
    place-items: center;
    z-index: 20;
  }
  .dialog {
    width: min(680px, 92vw);
    max-height: 86vh;
    overflow-y: auto;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 22px 24px;
    display: grid;
    gap: 14px;
    overflow-wrap: anywhere;
  }
  h3 {
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    color: var(--muted);
  }
  .cands {
    display: grid;
    gap: 6px;
  }
  .cand {
    display: grid;
    gap: 2px;
    text-align: left;
  }
  .cname {
    font-weight: 600;
  }
  dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 8px 16px;
    margin: 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
  fieldset {
    border: none;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 6px;
  }
  .radio {
    display: flex;
    gap: 8px;
    align-items: baseline;
  }
  .off {
    opacity: 0.6;
  }
  .buttons {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .error {
    color: var(--danger);
  }
  .small {
    font-size: 12px;
  }
</style>
