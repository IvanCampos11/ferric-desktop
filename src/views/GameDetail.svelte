<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, assetUrl, attempt, toast } from '../lib/state.svelte';
  import { bytes, eta, percent, phaseLabel, platformLabel } from '../lib/format';
  import type { CompatTool, GameDetail } from '../lib/types';
  import ProgressBar from '../components/ProgressBar.svelte';

  let { gameId }: { gameId: string } = $props();

  let detail = $state<GameDetail | null>(null);
  let busy = $state(false);
  let confirmUninstall = $state(false);
  let selectedVersion = $state('');

  let compatTools = $state<CompatTool[]>([]);

  $effect(() => {
    app.libraryTick;
    attempt(() => ipc.game(gameId)).then((d) => {
      if (d) detail = d;
      if (d?.compat && compatTools.length === 0) {
        ipc.compatTools().then((t) => (compatTools = t.tools));
      }
    });
  });

  function setTool(tool: string) {
    run(() => ipc.setGameCompatTool(gameId, tool || null));
  }

  const entry = $derived(detail?.entry);
  const game = $derived(entry?.game);
  const title = $derived(game?.title ?? game?.slug ?? gameId);
  const dl = $derived(app.download?.game_id === gameId ? app.download : null);
  const installedVersion = $derived(entry?.installed?.version ?? null);
  const banner = $derived(assetUrl(game?.banner_url));

  async function run(fn: () => Promise<unknown>) {
    busy = true;
    await attempt(fn);
    busy = false;
  }

  async function uninstall() {
    confirmUninstall = false;
    await run(async () => {
      await ipc.uninstall(gameId);
      toast(`${title} was uninstalled`);
    });
  }

  function installSelected() {
    if (selectedVersion) run(() => ipc.install(gameId, selectedVersion));
  }

  const facts = $derived(
    [
      ['Developer', game?.developers],
      ['Publisher', game?.publishers],
      ['Genres', game?.genres],
      ['Released', game?.release_date],
    ].filter(([, v]) => v) as [string, string][],
  );
</script>

{#if !detail || !entry || !game}
  <div class="page muted">Loading…</div>
{:else}
  <div class="page">
    <button class="link back" onclick={() => (app.view = 'library')}>← Library</button>

    <div class="banner" style={banner ? `background-image: url('${banner}')` : ''}>
      <h1>{title}</h1>
    </div>

    <section class="actions">
      {#if entry.status === 'running'}
        <button class="primary big" onclick={() => run(() => ipc.stop(gameId))}>Stop</button>
        <span class="muted">Playing now</span>
      {:else if entry.status === 'installed'}
        <button class="primary big" disabled={busy} onclick={() => run(() => ipc.launch(gameId))}>Play</button>
      {:else if entry.status === 'update_available'}
        <button class="primary big" disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
          Update to {entry.target?.name ?? 'latest'}
        </button>
        <button disabled={busy} onclick={() => run(() => ipc.launch(gameId))}>Play anyway</button>
      {:else if entry.status === 'not_installed'}
        <button class="primary big" disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
          Install{entry.target ? ` · ${bytes(entry.target.total_size)}` : ''}
        </button>
        {#if entry.compat}<span class="muted">Windows version · runs with Proton</span>{/if}
      {:else if entry.status === 'interrupted'}
        <button class="primary big" disabled={busy} onclick={() => run(() => ipc.install(gameId, entry.installed?.pending_target?.id ?? null))}>
          Resume
        </button>
        <span class="muted">The last download was interrupted.</span>
      {:else if entry.status === 'queued'}
        <button class="big" disabled>Queued</button>
        <button onclick={() => run(() => ipc.cancelDownload(gameId))}>Remove from queue</button>
      {:else if entry.status === 'downloading'}
        <div class="progress">
          <div class="row">
            <span>{dl ? phaseLabel(dl.phase) : 'Starting'}</span>
            {#if dl && dl.total_bytes > 0}
              <span class="muted">
                {bytes(dl.done_bytes)} / {bytes(dl.total_bytes)}
                {#if dl.phase === 'downloading'} · {bytes(dl.bytes_per_sec)}/s · {eta(dl.total_bytes - dl.done_bytes, dl.bytes_per_sec)}{/if}
              </span>
            {/if}
          </div>
          <ProgressBar value={dl ? percent(dl.done_bytes, dl.total_bytes) : 0} />
        </div>
        <button onclick={() => run(() => ipc.cancelDownload(gameId))}>Pause</button>
      {:else}
        <button class="big" disabled>No version for this computer yet</button>
      {/if}
    </section>

    <div class="columns">
      <div class="main">
        {#if game.description}
          <p class="description">{game.description}</p>
        {/if}
        {#if facts.length}
          <dl>
            {#each facts as [k, v]}<dt>{k}</dt><dd>{v}</dd>{/each}
          </dl>
        {/if}
      </div>

      <aside>
        {#if entry.installed}
          <div class="box">
            <h3>Installed</h3>
            <p class="muted">
              {installedVersion ? `Version ${installedVersion.name ?? installedVersion.id}` : 'Not finished'}
              {#if installedVersion?.channel === 'beta'} · beta{/if}
              {#if entry.installed.pinned} · pinned{/if}
            </p>
            <div class="buttons">
              <button onclick={() => run(() => ipc.openInstallDir(gameId))}>Open folder</button>
              <button disabled={busy || entry.status === 'downloading' || entry.status === 'queued' || entry.status === 'running'}
                onclick={() => run(() => ipc.verify(gameId))}>Verify files</button>
              {#if confirmUninstall}
                <button class="danger" onclick={uninstall}>Really uninstall?</button>
                <button onclick={() => (confirmUninstall = false)}>Keep</button>
              {:else}
                <button class="danger" disabled={busy || entry.status === 'running' || entry.status === 'downloading' || entry.status === 'queued'}
                  onclick={() => (confirmUninstall = true)}>Uninstall</button>
              {/if}
            </div>
          </div>
        {/if}

        {#if detail.versions.length > 1}
          <div class="box">
            <h3>Versions</h3>
            <select bind:value={selectedVersion}>
              <option value="">Choose a version…</option>
              {#each detail.versions as v (v.id)}
                <option value={v.id} disabled={v.id === installedVersion?.id}>
                  {v.name ?? v.id} · {platformLabel(v.platform)} · {v.channel}{v.is_current ? ' · current' : ''} · {bytes(v.total_size)}
                </option>
              {/each}
            </select>
            <button disabled={!selectedVersion || busy || entry.status === 'running'} onclick={installSelected}>Install this version</button>
            <p class="muted small">Picking an older version pins it, so you won't be asked to update.</p>
          </div>
        {/if}

        {#if detail.compat}
          <div class="box">
            <h3>Windows compatibility</h3>
            {#if detail.compat.error}
              <p class="error">{detail.compat.error}</p>
            {:else}
              <p class="muted">Runs with {detail.compat.runner}</p>
            {/if}
            {#if entry.installed}
              <select value={detail.compat.tool ?? ''} onchange={(e) => setTool(e.currentTarget.value)} disabled={busy || entry.status === 'running'}>
                <option value="">Default (from Settings)</option>
                {#each compatTools as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
                {#if detail.compat.tool && !compatTools.some((t) => t.id === detail?.compat?.tool)}
                  <option value={detail.compat.tool}>{detail.compat.tool} (missing)</option>
                {/if}
              </select>
            {/if}
            <div class="buttons">
              <button onclick={() => run(() => ipc.openPrefixDir(gameId))}>Open Windows drive</button>
            </div>
            <p class="muted small">The first launch sets up a Windows environment for this game, which can take a minute. Uninstalling keeps it, because your saves live there.</p>
          </div>
        {/if}

        {#if detail.saves.length}
          <div class="box">
            <h3>Save files</h3>
            {#if detail.compat}<p class="muted small">Windows save locations, inside this game's Windows drive.</p>{/if}
            {#each detail.saves as s, i}
              <div class="save">
                <code>{s.resolved ?? s.template}</code>
                {#if s.folder}
                  <button class="link" onclick={() => run(() => ipc.openSaveLocation(gameId, i))}>Open</button>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </aside>
    </div>
  </div>
{/if}

<style>
  .back {
    margin-bottom: 16px;
  }
  .banner {
    aspect-ratio: 31 / 10;
    max-height: 300px;
    width: 100%;
    border-radius: 12px;
    background: linear-gradient(135deg, var(--surface-2), var(--surface)) center / cover;
    display: flex;
    align-items: flex-end;
    padding: 24px;
    position: relative;
    overflow: hidden;
  }
  .banner::after {
    content: '';
    position: absolute;
    inset: 0;
    background: linear-gradient(transparent 50%, rgb(0 0 0 / 0.7));
  }
  .banner h1 {
    position: relative;
    z-index: 1;
    font-size: 30px;
    text-shadow: 0 2px 8px rgb(0 0 0 / 0.6);
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 12px;
    margin: 20px 0 28px;
    min-height: 44px;
  }
  .big {
    padding: 11px 28px;
    font-size: 15px;
  }
  .progress {
    flex: 1;
    max-width: 520px;
    display: grid;
    gap: 8px;
  }
  .row {
    display: flex;
    justify-content: space-between;
    gap: 12px;
  }
  .columns {
    display: grid;
    /* minmax(0, …): long content must not stretch the columns past the page. */
    grid-template-columns: minmax(0, 1fr) minmax(0, 300px);
    gap: 32px;
  }
  @media (max-width: 1000px) {
    .columns {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .description {
    line-height: 1.6;
    white-space: pre-line;
    user-select: text;
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 6px 16px;
    margin: 20px 0 0;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
  aside {
    display: grid;
    gap: 16px;
    align-content: start;
  }
  .box select {
    width: 100%;
  }
  .box {
    min-width: 0;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 16px;
    display: grid;
    gap: 10px;
  }
  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .save {
    min-width: 0;
    display: flex;
    justify-content: space-between;
    gap: 8px;
    align-items: baseline;
  }
  .save code {
    flex: 1;
    min-width: 0;
    word-break: break-all;
    color: var(--muted);
  }
  /* The path wraps; the button never shrinks or breaks into letters. */
  .save button {
    flex-shrink: 0;
    white-space: nowrap;
    overflow-wrap: normal;
  }
  .small {
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
</style>
