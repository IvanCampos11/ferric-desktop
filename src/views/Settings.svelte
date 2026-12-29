<script lang="ts">
  import { onMount } from 'svelte';
  import { ipc } from '../lib/ipc';
  import { app, attempt, signedOut, toast } from '../lib/state.svelte';
  import { enterTv } from '../tv/mode';
  import { clock, clockMinutes, speedLimit } from '../lib/format';
  import ProblemReports from '../components/ProblemReports.svelte';
  import DiskUsage from '../components/DiskUsage.svelte';
  import type { CompatToolsView, EmulatorView, LanStatus, Settings, SettingsPatch } from '../lib/types';

  let settings = $state<Settings | null>(null);
  let compat = $state<CompatToolsView | null>(null);
  let confirmSignOut = $state(false);
  let showUsage = $state(false);

  async function loadCompat() {
    compat = (await attempt(ipc.compatTools)) ?? null;
  }

  let emulators = $state<EmulatorView[]>([]);

  async function pickEmulator(id: string, clear = false) {
    const next = await attempt(() => ipc.emulatorPick(id, clear));
    if (next) emulators = next;
  }

  let lan = $state<LanStatus | null>(null);
  let portInput = $state('');
  let limitInput = $state('');

  async function saveLimit() {
    const limit = speedLimit(limitInput);
    if (limit === null) {
      toast('Enter a speed in KB/s, or 0 for no limit.', true);
      return;
    }
    await save({ download_limit: limit });
    limitInput = String((settings?.download_limit ?? 0) / 1024);
  }

  function saveTime(field: 'update_window_start' | 'update_window_end', value: string) {
    const minutes = clockMinutes(value);
    if (minutes !== null) save({ [field]: minutes });
  }

  async function loadLan() {
    // Sharing (re)starts in the background after a change.
    await new Promise((r) => setTimeout(r, 600));
    lan = (await attempt(ipc.lanStatus)) ?? null;
  }

  async function savePort() {
    const port = Number(portInput.trim() || '0');
    if (!Number.isInteger(port) || port < 0 || port > 65535) {
      toast('Enter a port from 1024 to 65535, or 0 for automatic.', true);
      return;
    }
    await save({ lan_port: port });
    loadLan();
  }

  onMount(async () => {
    settings = (await attempt(ipc.settings)) ?? null;
    portInput = String(settings?.lan_port ?? 0);
    limitInput = String((settings?.download_limit ?? 0) / 1024);
    lan = (await attempt(ipc.lanStatus)) ?? null;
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

  let exporting = $state(false);
  async function exportDiagnostics() {
    exporting = true;
    const path = await attempt(ipc.exportDiagnostics);
    exporting = false;
    if (path) toast(`Saved ${path}`);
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
      <div class="field">
        <div>
          <div>Download speed limit (KB/s)</div>
          <p class="muted small">
            For all downloads together, from the server and from other PCs, including one that's running. 0 means no
            limit; the lowest limit is 64 KB/s.
          </p>
        </div>
        <div class="buttons">
          <input class="port" inputmode="decimal" aria-label="Download speed limit in KB/s" bind:value={limitInput} />
          <button onclick={saveLimit}>Save</button>
        </div>
      </div>
      <label class="field">
        <div>
          <div>Beta versions</div>
          <p class="muted small">Get beta builds when a game has them. You can still roll back from the game page.</p>
        </div>
        <input type="checkbox" checked={settings.beta} onchange={(e) => save({ beta: e.currentTarget.checked })} />
      </label>
    </section>

    <section>
      <h3>Game updates</h3>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.game_auto_update} onchange={(e) => save({ game_auto_update: e.currentTarget.checked })} />
            Update installed games automatically
          </label>
          <p class="muted small">
            Does what the Update button does, without asking: changed game files are replaced and files the new version
            drops are deleted. If the server can't say what changed, every file that isn't part of the game is removed,
            including mods. Saves in the game's known save locations are kept. Each game can be set on its page.
          </p>
          <p class="muted small">
            One game at a time, when nothing else is downloading or uploading and no game is running. Pinned versions,
            unfinished downloads and games with unsettled cloud saves are left alone.
          </p>
        </div>
      </div>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.update_window} onchange={(e) => save({ update_window: e.currentTarget.checked })} />
            Only start them between
          </label>
          <p class="muted small">
            This computer's time; the window may run past midnight. An update that has started is allowed to finish.
          </p>
        </div>
        <div class="buttons">
          <input type="time" aria-label="Updates may start from" disabled={!settings.update_window}
            value={clock(settings.update_window_start)} onchange={(e) => saveTime('update_window_start', e.currentTarget.value)} />
          <input type="time" aria-label="Updates may start until" disabled={!settings.update_window}
            value={clock(settings.update_window_end)} onchange={(e) => saveTime('update_window_end', e.currentTarget.value)} />
        </div>
      </div>
    </section>

    <section>
      <h3>Disk usage</h3>
      {#if showUsage}
        <DiskUsage />
      {:else}
        <p class="muted small hint">
          See what each game takes, how much is free on each disk, and move a game to another drive without
          downloading it again.
        </p>
        <button onclick={() => (showUsage = true)}>Show disk usage</button>
      {/if}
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
      <h3>Local network</h3>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.lan_download} onchange={(e) => save({ lan_download: e.currentTarget.checked })} />
            Download from other PCs on my network
          </label>
          <p class="muted small">
            When another PC here has the same version installed, files come from it instead of the server. Everything is
            checked against the server's hashes.
          </p>
        </div>
      </div>
      <div class="field">
        <div>
          <label class="check">
            <input
              type="checkbox"
              checked={settings.lan_share}
              onchange={async (e) => {
                await save({ lan_share: e.currentTarget.checked });
                loadLan();
              }}
            />
            Share my installed games with other PCs on my network
          </label>
          <p class="muted small">
            Only with PCs signed in to the same server that already know the exact version. Read-only.
            {#if lan?.error}<span class="error">{lan.error}</span>{:else if lan?.sharing}Sharing on port {lan.port} (TCP) and 47652 (UDP).{/if}
          </p>
        </div>
      </div>
      {#if settings.lan_share}
        <label class="field">
          <div>
            <div>Upload speed limit</div>
            <p class="muted small">For sharing with other PCs.</p>
          </div>
          <select value={settings.lan_upload_limit_mbps} onchange={(e) => save({ lan_upload_limit_mbps: Number(e.currentTarget.value) })}>
            {#each [0, 5, 10, 25, 50, 100] as n}<option value={n}>{n === 0 ? 'No limit' : `${n} MB/s`}</option>{/each}
          </select>
        </label>
        <div class="field">
          <div>
            <div>Sharing port</div>
            <p class="muted small">0 picks a free port on each start. Set one to allow it through a firewall.</p>
          </div>
          <div class="buttons">
            <input class="port" inputmode="numeric" bind:value={portInput} />
            <button onclick={savePort}>Save</button>
          </div>
        </div>
      {/if}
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
          <label class="check small">
            <input
              type="checkbox"
              disabled={!app.info?.tray}
              checked={settings.start_minimized}
              onchange={(e) => save({ start_minimized: e.currentTarget.checked })}
            />
            Start minimized in the tray
          </label>
        </div>
      </div>
    </section>

    <section>
      <h3>TV mode</h3>
      <div class="field">
        <div>
          <label class="check">
            <input type="checkbox" checked={settings.start_in_tv} onchange={(e) => save({ start_in_tv: e.currentTarget.checked })} />
            Start in TV mode
          </label>
          <p class="muted small">
            Opens Ferric fullscreen, ready for a controller. Start Ferric with <code>--tv</code> to do this from a
            single shortcut (for example a non-Steam game entry). Leave TV mode with the Start button → Exit TV mode.
          </p>
        </div>
        <button onclick={enterTv}>Open TV mode</button>
      </div>
    </section>

    <section>
      <h3>Updates</h3>
      <div class="field">
        <div>
          <div>Ferric {app.info?.version}</div>
          <p class="muted small">Ferric checks for new versions on start and every few hours.</p>
          <label class="check small">
            <input type="checkbox" checked={settings.auto_update} onchange={(e) => save({ auto_update: e.currentTarget.checked })} />
            Install updates automatically. They download in the background and install when no game is running and
            nothing is downloading or uploading (or when you quit). On Linux packages (.deb/.rpm) installing needs your
            password, so Ferric only tells you when the update is ready.
          </label>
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
      <h3>Cloud saves</h3>
      <label class="field">
        <div>
          <div>Back up game saves to the server</div>
          <p class="muted small">
            Saves follow you between computers. Off keeps them on this one only. Has no effect when the server
            doesn't keep saves.
          </p>
        </div>
        <input type="checkbox" checked={settings.cloud_saves} onchange={(e) => save({ cloud_saves: e.currentTarget.checked })} />
      </label>
    </section>

    <section>
      <h3>Problem reports</h3>
      <ProblemReports sending={settings.problem_reports} onchange={(on) => save({ problem_reports: on })} />
    </section>

    <section>
      <h3>Diagnostics</h3>
      <div class="field">
        <div>
          <div>Export diagnostics</div>
          <p class="muted small">
            Saves a zip with the app log, versions, settings and recent problems to attach to a bug report. Home
            folder, user and device names and tokens are removed first. Look it over before you share it.
          </p>
        </div>
        <button onclick={exportDiagnostics} disabled={exporting}>{exporting ? 'Exporting…' : 'Export…'}</button>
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
  .port {
    width: 90px;
  }
  input[type='checkbox'] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
  }
</style>
