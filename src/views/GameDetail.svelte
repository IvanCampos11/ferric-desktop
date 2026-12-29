<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, assetUrl, attempt, toast } from '../lib/state.svelte';
  import { ago, bytes, duration, eta, percent, phaseLabel, platformLabel, when, isConsole } from '../lib/format';
  import type { CloudSaveState, CloudSaveStatus, CompatTool, GameDetail, LocalBackup, SaveConflict } from '../lib/types';
  import { backupReason, cloudButton, conflictIntro, newerSide } from '../lib/saves';
  import ProgressBar from '../components/ProgressBar.svelte';
  import ImportDialog from '../components/ImportDialog.svelte';
  import CollectionButtons from '../components/CollectionButtons.svelte';
  import LaunchOptions from '../components/LaunchOptions.svelte';
  import AutoUpdate from '../components/AutoUpdate.svelte';

  let { gameId }: { gameId: string } = $props();

  let detail = $state<GameDetail | null>(null);
  let busy = $state(false);
  let confirmUninstall = $state(false);
  let importing = $state(false);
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

  // ---- Playing, with cloud saves synced first ----

  let launching = $state(false);
  let conflict = $state<SaveConflict | null>(null);
  /** Syncing failed before a launch: the message, while asking what to do. */
  let syncFailed = $state<string | null>(null);

  async function play(skipSync = false) {
    launching = true;
    syncFailed = null;
    const r = await attempt(() => ipc.launch(gameId, skipSync));
    launching = false;
    if (r?.conflict) conflict = r.conflict;
    else if (r?.sync_failed) syncFailed = r.sync_failed;
    else if (r?.notice) toast(r.notice);
  }

  async function keepSaves(keep: 'cloud' | 'local') {
    const firstSync = conflict?.kind === 'first_sync';
    conflict = null;
    launching = true;
    const ok = await attempt(() => ipc.resolveSaves(gameId, keep));
    launching = false;
    if (ok !== undefined) {
      toast(
        keep === 'local'
          ? 'Uploaded the saves from this computer'
          : firstSync
            ? "Restored the cloud saves. This computer's earlier saves are kept as a local backup."
            : 'Restored the cloud saves',
      );
      await play();
    }
  }

  const newer = $derived(conflict ? newerSide(conflict) : null);

  function sideFacts(files: number | null | undefined, size: number | null | undefined): string {
    if (files == null) return '';
    return `${files} file${files === 1 ? '' : 's'}${size != null ? ` · ${bytes(size)}` : ''}`;
  }

  // Play picked from the library's context menu: start once the page knows the game.
  $effect(() => {
    if (detail && app.autoPlay === gameId) {
      app.autoPlay = null;
      play();
    }
  });

  function playWithoutSync() {
    conflict = null;
    syncFailed = null;
    play(true);
  }

  // Cloud save status loads on its own (it asks the server and hashes the
  // save files), so the page shows right away with a placeholder there.
  let cs = $state<CloudSaveStatus | null>(null);
  let csRequest = 0;
  $effect(() => {
    app.libraryTick;
    const n = ++csRequest;
    ipc
      .savesStatus(gameId)
      .then((s) => n === csRequest && (cs = s))
      .catch(() => n === csRequest && (cs = { state: 'error', cloud: null, snapshots: [], synced_at: null, message: null }));
  });

  const cloudLabels: Record<CloudSaveState, string> = {
    disabled: '',
    no_locations: '',
    offline: "Can't reach the server. Saves sync when it's back.",
    synced: 'Synced with the cloud',
    local_changes: 'Changes on this computer upload before you next play',
    cloud_newer: 'A newer save from another device is restored when you play',
    first_sync:
      "This computer has saves that were never synced, and the cloud has some too. You'll choose when you play; nothing is lost either way.",
    interrupted: "Restoring the saves didn't finish. It will be finished before you next play.",
    conflict: "Saves changed here and on another device. You'll choose which to keep when you play.",
    missing: "The save files on this computer are gone. When you play, you'll be asked whether to restore them from the cloud.",
    empty: 'Nothing in the cloud yet. Saves upload after you play.',
    error: "Couldn't check the cloud save",
  };

  // ---- Restoring an older cloud backup ----

  let confirmRestore = $state<string | null>(null);

  // ---- Local backups (taken before anything replaced the saves) ----

  let localBackups = $state<LocalBackup[]>([]);
  let confirmLocal = $state<string | null>(null);
  let backupsOpen = $state(false);

  async function loadLocalBackups() {
    localBackups = (await attempt(() => ipc.saveBackups(gameId))) ?? [];
  }

  $effect(() => {
    app.libraryTick;
    if (backupsOpen) loadLocalBackups();
  });

  async function restoreLocal(name: string) {
    confirmLocal = null;
    busy = true;
    const ok = await attempt(() => ipc.restoreLocalBackup(gameId, name));
    busy = false;
    if (ok !== undefined) {
      toast("Restored that backup. This computer's previous saves were backed up first.");
      app.libraryTick++;
    }
  }

  async function restoreBackup(id: string) {
    confirmRestore = null;
    busy = true;
    const ok = await attempt(() => ipc.restoreSaveBackup(gameId, id));
    busy = false;
    if (ok !== undefined) {
      toast("Restored that backup. This computer's previous saves were backed up first.");
      app.libraryTick++;
    }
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
    <div class="banner" style={banner ? `background-image: url('${banner}')` : ''}>
      <h1>{title}</h1>
    </div>

    <div class="actionbar">
    <section class="actions">
      {#if entry.status === 'running'}
        <button class="play big" onclick={() => run(() => ipc.stop(gameId))}>Stop</button>
        <span class="muted">Playing now</span>
      {:else if entry.status === 'installed'}
        <button class="play big" disabled={busy || launching} onclick={() => play()}>
          {launching ? 'Syncing saves…' : 'Play'}
        </button>
      {:else if entry.status === 'update_available'}
        <button class="play big" disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
          Update to {entry.target?.name ?? 'latest'}
        </button>
        <button disabled={busy || launching} onclick={() => play()}>Play anyway</button>
      {:else if entry.status === 'not_installed'}
        <button class="play big" disabled={busy} onclick={() => run(() => ipc.install(gameId))}>
          Install{entry.target ? ` · ${bytes(entry.target.total_size)}` : ''}
        </button>
        <button disabled={busy} onclick={() => (importing = true)} title="Already installed elsewhere? Let Ferric take it over">Use existing install…</button>
        {#if entry.compat}<span class="muted">Windows version · runs with Proton</span>{/if}
        {#if entry.target && isConsole(entry.target.platform)}<span class="muted">{platformLabel(entry.target.platform)} game · plays with an emulator</span>{/if}
      {:else if entry.status === 'interrupted'}
        <button class="play big" disabled={busy} onclick={() => run(() => ipc.install(gameId, entry.installed?.pending_target?.id ?? null))}>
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
      <CollectionButtons {gameId} />
    </section>

    <dl class="stats">
      {#if game.playtime?.last_played_at}
        <div><dt>Last played</dt><dd>{ago(game.playtime.last_played_at)}</dd></div>
      {/if}
      <div><dt>Play time</dt><dd>{game.playtime && game.playtime.total_seconds > 0 ? duration(game.playtime.total_seconds) : 'Never played'}</dd></div>
      {#if installedVersion}
        <div><dt>Version</dt><dd>{installedVersion.name ?? installedVersion.id}</dd></div>
      {:else if entry.target}
        <div><dt>Size</dt><dd>{bytes(entry.target.total_size)}</dd></div>
      {/if}
    </dl>
    </div>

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
            {#if !entry.installed.pinned}<AutoUpdate {gameId} />{/if}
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

        {#if entry.installed}
          <LaunchOptions {gameId} />
        {/if}

        {#if detail.saves.length}
          <div class="box">
            <h3>Save files</h3>
            {#if !cs}
              <p class="cloud loading"><span class="dot"></span><span class="muted">Checking cloud save…</span></p>
            {:else if cloudLabels[cs.state]}
              <p class="cloud {cs.state}">
                <span class="dot"></span>
                <span>
                  {cloudLabels[cs.state]}
                  {#if cs.cloud && (cs.state === 'synced' || cs.state === 'local_changes')}
                    <span class="muted small">· cloud copy from {cs.cloud.device_name ?? 'a device'}, {ago(cs.cloud.created_at)}</span>
                  {/if}
                  {#if cs.message}<span class="muted small">· {cs.message}</span>{/if}
                </span>
              </p>
              {#if cs.upload_error}
                <p class="error small">
                  The last upload failed{cs.upload_error_at ? ` (${when(cs.upload_error_at)})` : ''}: {cs.upload_error}.
                  Your saves are safe on this computer and upload once that's fixed.
                </p>
              {/if}
              {#if cs.warning}<p class="error small">{cs.warning}</p>{/if}
              {#if cs.local_files != null && cs.state !== 'disabled' && cs.state !== 'no_locations'}
                <p class="muted small">
                  On this computer: {sideFacts(cs.local_files, cs.local_bytes)}{cs.local_modified_at
                    ? `, last changed ${when(cs.local_modified_at)}`
                    : ''}
                </p>
              {/if}
            {/if}
            {#if cs && cs.snapshots.length > 0}
              <details class="backups">
                <summary>Cloud backups ({cs.snapshots.length})</summary>
                {#each cs.snapshots as snap, i (snap.id)}
                  <div class="backup">
                    <div>
                      <div>{when(snap.created_at)}{i === 0 ? ' · current' : ''}</div>
                      <div class="muted small">
                        {snap.device_name ?? 'Unknown device'} · {bytes(snap.size)}
                        {#if snap.platform !== cs.cloud?.platform} · {platformLabel(snap.platform)}{/if}
                      </div>
                    </div>
                    {#if confirmRestore === snap.id}
                      <span class="buttons">
                        <button class="danger" disabled={busy || entry.status === 'running'} onclick={() => restoreBackup(snap.id)}>Replace my saves</button>
                        <button onclick={() => (confirmRestore = null)}>Keep</button>
                      </span>
                    {:else}
                      <button disabled={busy || entry.status === 'running'} onclick={() => (confirmRestore = snap.id)}>Restore</button>
                    {/if}
                  </div>
                {/each}
                <p class="muted small">Restoring replaces the saves on this computer (they're backed up first) and makes that backup the cloud version again.</p>
              </details>
            {/if}
            {#if cs && (cs.backups ?? 0) > 0}
              <details class="backups" bind:open={backupsOpen}>
                <summary>Backups on this computer ({cs.backups})</summary>
                {#each localBackups as b (b.name)}
                  <div class="backup">
                    <div>
                      <div>{when(b.created_at)}</div>
                      <div class="muted small">
                        {backupReason(b.reason)} · {b.files != null ? sideFacts(b.files, b.size) : bytes(b.size)}
                      </div>
                    </div>
                    {#if confirmLocal === b.name}
                      <span class="buttons">
                        <button class="danger" disabled={busy || entry.status === 'running'} onclick={() => restoreLocal(b.name)}>Replace my saves</button>
                        <button onclick={() => (confirmLocal = null)}>Keep</button>
                      </span>
                    {:else}
                      <button disabled={busy || entry.status === 'running'} onclick={() => (confirmLocal = b.name)}>Restore</button>
                    {/if}
                  </div>
                {/each}
                <p class="muted small">
                  Ferric keeps the saves it replaced. Restoring one backs up the current saves first, then uploads it as the cloud version.
                  <button class="link" onclick={() => run(() => ipc.openSaveBackups(gameId))}>Open folder</button>
                </p>
              </details>
            {/if}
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

  {#if importing}
    <ImportDialog {gameId} {title} onclose={() => (importing = false)} />
  {/if}

  {#if conflict}
    <div class="overlay" role="presentation">
      <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="conflict-title">
        <h2 id="conflict-title">Which saves do you want to keep?</h2>
        <p class="muted">{conflictIntro(conflict, title)}</p>
        <div class="sides">
          <div class="side" class:suggested={conflict.suggested === 'local'}>
            <h3>This computer{newer === 'local' ? ' · newer' : ''}</h3>
            <p>{conflict.local_device}</p>
            {#if conflict.local_missing}
              <p class="error small">No save files</p>
              <button class="danger" onclick={() => keepSaves('local')}>Start over (empty the cloud save)</button>
            {:else}
              <p class="muted">Last changed {when(conflict.local_modified_at)}</p>
              {#if conflict.local_files != null}<p class="muted small">{sideFacts(conflict.local_files, conflict.local_bytes)}</p>{/if}
              <button class={conflict.suggested === 'cloud' ? '' : 'primary'} onclick={() => keepSaves('local')}>
                {conflict.kind === 'first_sync' ? 'Keep these (replace the cloud saves)' : 'Keep these'}
              </button>
            {/if}
          </div>
          <div class="side" class:suggested={conflict.suggested === 'cloud'}>
            <h3>Cloud{newer === 'cloud' ? ' · newer' : ''}</h3>
            <p>{conflict.cloud.device_name ?? 'Another device'}</p>
            <p class="muted">
              {#if conflict.cloud_modified_at}Last changed {when(conflict.cloud_modified_at)}, uploaded {when(conflict.cloud.created_at)}{:else}Uploaded {when(conflict.cloud.created_at)}{/if}
            </p>
            {#if conflict.cloud_files != null}<p class="muted small">{sideFacts(conflict.cloud_files, conflict.cloud_bytes)}</p>{/if}
            {#if conflict.cloud_empty}<p class="error small">No save files</p>{/if}
            {#if conflict.platform_mismatch}
              <p class="error small">This save is from the {platformLabel(conflict.cloud.platform)} version of the game, so it can't be used here.</p>
            {/if}
            <button
              class={conflict.cloud_empty ? 'danger' : conflict.suggested === 'local' ? '' : 'primary'}
              disabled={conflict.platform_mismatch}
              onclick={() => keepSaves('cloud')}
            >
              {cloudButton(conflict)}
            </button>
          </div>
        </div>
        <p class="muted small">
          The saves you don't keep aren't lost: the cloud keeps older versions as backups, and Ferric backs up this computer's saves before replacing them
          (see "Backups on this computer" on the game page). Times come from each computer's clock.
        </p>
        <div class="dialog-actions">
          <button onclick={playWithoutSync}>Play without syncing</button>
          <button onclick={() => (conflict = null)}>Cancel</button>
        </div>
      </div>
    </div>
  {/if}

  {#if syncFailed}
    <div class="overlay" role="presentation">
      <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="sync-failed-title">
        <h2 id="sync-failed-title">Saves couldn't be synced</h2>
        <p class="muted">{syncFailed}</p>
        <p class="muted small">If you play anyway, nothing is overwritten: if the cloud turns out to have other saves, you'll choose which to keep next time.</p>
        <div class="dialog-actions">
          <button class="primary" onclick={() => play()}>Try again</button>
          <button onclick={playWithoutSync}>Play anyway</button>
          <button onclick={() => (syncFailed = null)}>Cancel</button>
        </div>
      </div>
    </div>
  {/if}
{/if}

<style>
  /* Full-width hero across the top of the pane. */
  .banner {
    margin: -28px -32px 0;
    height: clamp(180px, 34vh, 340px);
    background: linear-gradient(135deg, var(--surface-3), var(--surface)) center / cover;
    display: flex;
    align-items: flex-end;
    padding: 28px 32px;
    position: relative;
    overflow: hidden;
  }
  .banner::after {
    content: '';
    position: absolute;
    inset: 0;
    background: linear-gradient(rgb(14 20 29 / 0) 35%, rgb(14 20 29 / 0.92));
  }
  .banner h1 {
    position: relative;
    z-index: 1;
    font-size: 34px;
    font-weight: 700;
    text-shadow: 0 2px 10px rgb(0 0 0 / 0.7);
  }
  /* The action bar under the hero: big button on the left, stats on the right. */
  .actionbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 16px 32px;
    margin: 0 -32px 28px;
    padding: 16px 32px;
    background: linear-gradient(180deg, rgb(29 42 59 / 0.95), rgb(22 32 46 / 0.95));
    border-bottom: 1px solid var(--border);
    box-shadow: 0 4px 12px rgb(0 0 0 / 0.25);
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 12px;
    min-height: 48px;
    flex: 1 1 320px;
    min-width: 0;
  }
  .big {
    padding: 12px 34px;
    font-size: 16px;
    text-transform: uppercase;
  }
  .stats {
    display: flex;
    gap: 28px;
    margin: 0;
  }
  .stats div {
    display: grid;
    gap: 2px;
  }
  .stats dt {
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
  }
  .stats dd {
    margin: 0;
    font-weight: 600;
    white-space: nowrap;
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
    background: rgb(22 32 46 / 0.8);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 16px;
    display: grid;
    gap: 10px;
  }
  .box h3 {
    font-size: 12px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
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
  .cloud {
    display: flex;
    gap: 8px;
    align-items: baseline;
    margin: 0;
  }
  .cloud .dot {
    flex-shrink: 0;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--muted);
  }
  .cloud.loading .dot {
    animation: pulse 1.2s ease-in-out infinite;
  }
  @keyframes pulse {
    50% {
      opacity: 0.25;
    }
  }
  .cloud.synced .dot,
  .cloud.empty .dot {
    background: var(--ok);
  }
  .cloud.missing .dot,
  .cloud.conflict .dot,
  .cloud.error .dot {
    background: var(--danger);
  }
  .side.suggested {
    outline: 2px solid var(--accent, currentColor);
    outline-offset: -2px;
  }
  .backups summary {
    cursor: pointer;
    color: var(--muted);
    font-size: 13px;
  }
  .backups[open] summary {
    margin-bottom: 8px;
  }
  .backup {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    padding: 6px 0;
    border-top: 1px solid var(--border);
  }
  .backup button {
    flex-shrink: 0;
  }
  .overlay {
    position: fixed;
    inset: 0;
    background: rgb(0 0 0 / 0.6);
    display: grid;
    place-items: center;
    padding: 24px;
    z-index: 10;
  }
  .dialog {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 24px;
    max-width: 620px;
    width: 100%;
    display: grid;
    gap: 14px;
    overflow-wrap: anywhere;
  }
  .dialog h2 {
    margin: 0;
    font-size: 18px;
  }
  .dialog p {
    margin: 0;
  }
  .sides {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 12px;
  }
  .side {
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 14px;
    display: grid;
    gap: 6px;
    align-content: start;
  }
  .side h3 {
    margin: 0;
  }
  .side button {
    margin-top: 6px;
    justify-self: start;
  }
  .dialog-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }
  .error {
    color: var(--danger);
  }
</style>
