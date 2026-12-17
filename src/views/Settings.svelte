<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc } from '../lib/ipc';
  import { app, attempt, signedOut, toast } from '../lib/state.svelte';
  import type { CompatToolsView, EmulatorView, Settings, SettingsPatch } from '../lib/types';

  let settings = $state<Settings | null>(null);
  let compat = $state<CompatToolsView | null>(null);
  let confirmSignOut = $state(false);

  async function loadCompat() {
    compat = (await attempt(ipc.compatTools)) ?? null;
  }

  let emulators = $state<EmulatorView[]>([]);

  async function pickEmulator(id: string, clear = false) {
    const next = await attempt(() => ipc.emulatorPick(id, clear));
    if (next) emulators = next;
  }

  onMount(async () => {
    settings = (await attempt(ipc.settings)) ?? null;
    emulators = (await attempt(ipc.emulators)) ?? [];
    await loadCompat();
  });

  async function save(patch: SettingsPatch) {
    const next = await attempt(() => ipc.updateSettings(patch));
    if (next) settings = next;
  }

  async function pickFolder() {
    const dir = await attempt(ipc.pickLibraryDir);
    if (dir) await save({ library_dir: dir });
  }

  let checking = $state(false);
  let checkResult = $state<string | null>(null);

  async function checkUpdates() {
    checking = true;
    checkResult = null;
    const info = await attempt(ipc.updateCheck);
    checking = false;
    if (!info) return;
    if (info.available) {
      app.update = info;
      app.updateDismissed = null;
      checkResult = `Ferric ${info.version} is available. Use the bar at the top to update.`;
    } else {
      checkResult = `You're on the latest version (${info.current}).`;
    }
  }

  async function signOut() {
    await attempt(ipc.signOut);
    signedOut();
    toast('Signed out. Installed games were kept.');
  }
</script>

<div class="page">
  <h1>Settings</h1>

  {#if settings}
    <section>
      <h3>Library</h3>
      <div class="field">
        <div>
          <div>Install folder</div>
          <code class="muted">{settings.library_dir}</code>
          <p class="muted small">New games go here. Games you already installed stay where they are.</p>
        </div>
        <button onclick={pickFolder}>Change…</button>
      </div>
      <label class="field">
        <div>
          <div>Parallel downloads</div>
          <p class="muted small">How many pieces to fetch at once. Lower this on slow connections.</p>
        </div>
        <select value={settings.max_parallel_downloads} onchange={(e) => save({ max_parallel_downloads: Number(e.currentTarget.value) })}>
          {#each [1, 2, 4, 6, 8, 12, 16] as n}<option value={n}>{n}</option>{/each}
        </select>
      </label>
      <label class="field">
        <div>
          <div>Beta versions</div>
          <p class="muted small">Get beta builds when a game has them. You can still roll back from the game page.</p>
        </div>
        <input type="checkbox" checked={settings.beta} onchange={(e) => save({ beta: e.currentTarget.checked })} />
      </label>
    </section>

    {#if compat?.supported}
      <section>
        <h3>Windows games</h3>
        <label class="field">
          <div>
            <div>Compatibility tool</div>
            <p class="muted small">
              {#if compat.error}
                <span class="error">{compat.error}</span>
              {:else}
                Automatic uses {compat.automatic}. Each game can override this on its page.
              {/if}
            </p>
          </div>
          <select value={settings.compat_tool ?? ''} onchange={(e) => save({ compat_tool: e.currentTarget.value })}>
            <option value="">Automatic (recommended)</option>
            {#each compat.tools as t (t.id)}<option value={t.id}>{t.name}</option>{/each}
          </select>
        </label>
        <div class="field">
          <div>
            <div>umu-launcher</div>
            <p class="muted small">
              {#if compat.umu}
                Found at <code>{compat.umu}</code>. Games run in the Steam Linux Runtime with per-game fixes, like on Steam.
              {:else}
                Not installed. Install <code>umu-launcher</code> from your distro for the best compatibility. Until then, Proton is run directly.
              {/if}
            </p>
          </div>
          <button onclick={loadCompat}>Rescan</button>
        </div>
        <p class="muted small hint">
          Found {compat.tools.length} tool{compat.tools.length === 1 ? '' : 's'}. Ferric finds Proton builds from Steam, ProtonUp-Qt and system packages. Install GE-Proton with ProtonUp-Qt to add more.
        </p>
      </section>
    {/if}

    <section>
      <h3>Emulators</h3>
      <p class="muted small hint">
        Console games play through these. Ferric finds them on your PATH or as Flatpaks, or you can pick the program.
        Saves sync for Eden, Dolphin, RetroArch and PPSSPP when the game has a title ID on the server.
      </p>
      {#each emulators as e (e.id)}
        <div class="field">
          <div>
            <div>{e.name} <span class="muted small">· {e.systems.join(', ')}</span></div>
            {#if e.program}
              <code class="muted small">{e.program}</code> <span class="muted small">({e.source})</span>
            {:else}
              <span class="muted small">Not found</span>
            {/if}
          </div>
          <div class="buttons">
            <button onclick={() => pickEmulator(e.id)}>Choose…</button>
            {#if e.picked}<button onclick={() => pickEmulator(e.id, true)}>Reset</button>{/if}
          </div>
        </div>
      {/each}
    </section>

    <section>
      <h3>Notifications</h3>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.notifications} onchange={(e) => save({ notifications: e.currentTarget.checked })} />
            Notifications
          </label>
          <p class="muted small">
            Shows a desktop notification when a download, update or upload finishes or fails, when cloud saves
            conflict, or when a new Ferric version is out, while Ferric isn't the active window.
          </p>
        </div>
      </div>
    </section>

    <section>
      <h3>Background</h3>
      <div class="field">
        <div>
          <label class="check">
            <input
              type="checkbox"
              disabled={!app.info?.tray}
              checked={settings.close_to_tray && !!app.info?.tray}
              onchange={(e) => save({ close_to_tray: e.currentTarget.checked })}
            />
            Keep running in the tray when closed
          </label>
          <p class="muted small">
            {#if app.info?.tray}
              Downloads keep going and games stay tracked. Quit from the tray icon's menu.
            {:else}
              No system tray is available, so closing the window quits Ferric. On Linux, install
              <code>libayatana-appindicator</code> and restart Ferric.
            {/if}
          </p>
        </div>
      </div>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.start_with_system} onchange={(e) => save({ start_with_system: e.currentTarget.checked })} />
            Start with the system
          </label>
          <label class="check small indent">
            <input
              type="checkbox"
              disabled={!settings.start_with_system || !app.info?.tray}
              checked={settings.start_minimized}
              onchange={(e) => save({ start_minimized: e.currentTarget.checked })}
            />
            Start minimized in the tray
          </label>
        </div>
      </div>
    </section>

    <section>
      <h3>Updates</h3>
      <div class="field">
        <div>
          <div>Ferric {app.info?.version}</div>
          <p class="muted small">Ferric checks for new versions on start and every few hours, and asks before installing.</p>
          <label class="check small">
            <input type="checkbox" checked={settings.app_prereleases} onchange={(e) => save({ app_prereleases: e.currentTarget.checked })} />
            Get pre-releases (test builds). Newer features sooner, but less tested.
          </label>
          {#if checkResult}<p class="small">{checkResult}</p>{/if}
        </div>
        <button disabled={checking} onclick={checkUpdates}>{checking ? 'Checking…' : 'Check for updates'}</button>
      </div>
    </section>

    <section>
      <h3>Account</h3>
      <div class="field">
        <div>
          <div>{app.session?.me?.user?.display_name ?? app.session?.me?.user?.username ?? 'Signed in'}</div>
          <code class="muted">{settings.server_url}</code>
          <p class="muted small">This device: {settings.device_name}</p>
        </div>
        {#if confirmSignOut}
          <div class="buttons">
            <button class="danger" onclick={signOut}>Sign out</button>
            <button onclick={() => (confirmSignOut = false)}>Cancel</button>
          </div>
        {:else}
          <button onclick={() => (confirmSignOut = true)}>Sign out…</button>
        {/if}
      </div>
    </section>

    <p class="muted small">Ferric {app.info?.version} · {app.info?.platform}</p>
  {/if}
</div>

<style>
  .indent {
    margin-left: 26px;
  }
  .check {
    display: flex;
    gap: 8px;
    align-items: center;
    margin-top: 8px;
  }
  h1 {
    margin-bottom: 24px;
  }
  section {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 6px 18px;
    margin-bottom: 20px;
    max-width: 720px;
  }
  h3 {
    color: var(--muted);
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    padding: 12px 0 4px;
  }
  .field {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 20px;
    padding: 14px 0;
    border-top: 1px solid var(--border);
  }
  h3 + .field {
    border-top: none;
  }
  .field > div {
    display: grid;
    gap: 4px;
  }
  .buttons {
    display: flex !important;
    gap: 8px;
  }
  .small {
    font-size: 12px;
  }
  .error {
    color: var(--danger);
  }
  .hint {
    padding: 0 0 14px;
  }
  select {
    max-width: 260px;
  }
  input[type='checkbox'] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
  }
</style>
