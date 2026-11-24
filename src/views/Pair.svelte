<script lang="ts">
  import { onMount } from 'svelte';
  import { errorMessage, ipc, on } from '../lib/ipc';
  import type { PairInfo } from '../lib/types';

  let { serverUrl = '', onpaired }: { serverUrl?: string; onpaired: () => void } = $props();

  // svelte-ignore state_referenced_locally
  let server = $state(serverUrl);
  let deviceName = $state('');
  let pairing = $state<PairInfo | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  onMount(() => {
    ipc.settings().then((s) => (deviceName = s.device_name));
    const unlisten = on('pair:finished', (r) => {
      if (r.ok) {
        onpaired();
      } else {
        pairing = null;
        error = r.message;
      }
    });
    return () => {
      unlisten.then((f) => f());
      ipc.pairCancel();
    };
  });

  async function start(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      pairing = await ipc.pairStart(server, deviceName);
      await ipc.pairOpenBrowser().catch(() => {});
    } catch (err) {
      error = errorMessage(err);
    } finally {
      busy = false;
    }
  }

  function cancel() {
    ipc.pairCancel();
    pairing = null;
  }
</script>

<div class="wrap">
  <div class="card">
    <h1>Sign in to Ferric</h1>

    {#if !pairing}
      <p class="muted">Connect this computer to your Ferric server. You'll approve it in your browser, so your password never touches this app.</p>
      <form onsubmit={start}>
        <label>
          Server address
          <input bind:value={server} placeholder="games.example.com" required autocomplete="url" />
        </label>
        <label>
          Device name
          <input bind:value={deviceName} maxlength="64" required />
        </label>
        {#if error}<p class="error">{error}</p>{/if}
        <button class="primary" disabled={busy || !server.trim()}>
          {busy ? 'Connecting…' : 'Continue'}
        </button>
      </form>
    {:else}
      <p class="muted">Enter this code at <span class="mono">{pairing.verification_url}</span> to approve this device:</p>
      <div class="code mono">{pairing.user_code}</div>
      <div class="row">
        <button class="primary" onclick={() => ipc.pairOpenBrowser()}>Open browser</button>
        <button onclick={cancel}>Cancel</button>
      </div>
      <p class="muted small">Waiting for approval… The code expires at {new Date(pairing.expires_at).toLocaleTimeString()}.</p>
    {/if}
  </div>
</div>

<style>
  .wrap {
    display: grid;
    place-items: center;
    height: 100vh;
    padding: 24px;
  }
  .card {
    width: min(440px, 100%);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 32px;
    display: grid;
    gap: 18px;
  }
  form {
    display: grid;
    gap: 14px;
  }
  .code {
    font-size: 34px;
    letter-spacing: 4px;
    text-align: center;
    padding: 16px;
    background: var(--bg);
    border-radius: var(--radius);
    color: var(--accent);
  }
  .row {
    display: flex;
    gap: 10px;
  }
  .error {
    color: var(--danger);
  }
  .small {
    font-size: 12px;
  }
</style>
