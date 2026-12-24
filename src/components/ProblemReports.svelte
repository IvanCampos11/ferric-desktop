<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, toast } from '../lib/state.svelte';
  import { copyText } from '../lib/clipboard';
  import type { ProblemsView } from '../lib/types';

  let { sending, onchange }: { sending: boolean; onchange: (on: boolean) => void } = $props();

  let view = $state<ProblemsView | null>(null);
  let openId = $state<string | null>(null);
  let busy = $state<string | null>(null);

  async function load() {
    view = (await attempt(ipc.problems)) ?? null;
  }

  $effect(() => {
    void app.problemsTick;
    load();
  });

  async function send(id: string) {
    busy = id;
    const done = await attempt(() => ipc.problemSend(id));
    busy = null;
    if (done !== undefined) toast('Sent to your server.');
    load();
  }

  async function copy(text: string) {
    if (await copyText(text)) toast('Details copied.');
    else toast("Couldn't copy. Select the text instead.", true);
  }

  const statusLabel = {
    queued: 'Waiting to send',
    sent: 'Sent',
    off: 'Not sent',
    rejected: 'Refused by the server',
  } as const;

  function when(iso: string) {
    const d = new Date(iso);
    return isNaN(d.getTime()) ? iso : d.toLocaleString();
  }
</script>

<div class="field">
  <div>
    <label class="check">
      <input type="checkbox" checked={sending} onchange={(e) => onchange(e.currentTarget.checked)} />
      Send problem reports to my server
    </label>
    <p class="muted small">
      When a game closes right after starting or crashes, or an install or cloud save sync fails, Ferric tells your
      server what happened: the game's id, how it exited, the compatibility tool, your system and the end of the
      game's log. Your home folder, user name and passwords are removed first.
      {#if view?.server_supports === false}
        <span class="warn">Your server doesn't take reports yet; they stay here.</span>
      {/if}
    </p>
  </div>
</div>

{#if view && view.entries.length > 0}
  <ul class="reports">
    {#each view.entries as entry (entry.id)}
      <li>
        <div class="row">
          <div class="what">
            <strong>{entry.title}</strong>
            <span class="muted small">
              {entry.game_title ?? ''}{entry.game_title ? ' · ' : ''}{when(entry.occurred_at)}{entry.count > 1
                ? ` · ${entry.count} times`
                : ''}
            </span>
            {#if entry.cause}<span class="small">{entry.cause}</span>{/if}
          </div>
          <span class="muted small status" title={entry.error ?? ''}>{statusLabel[entry.status]}</span>
          <button class="small" onclick={() => (openId = openId === entry.id ? null : entry.id)}>
            {openId === entry.id ? 'Hide' : 'Show'}
          </button>
          {#if entry.status === 'off' || entry.status === 'rejected'}
            <button class="small" disabled={busy === entry.id} onclick={() => send(entry.id)}>Send</button>
          {/if}
        </div>
        {#if openId === entry.id}
          <pre>{entry.details}</pre>
          <button class="small" onclick={() => copy(entry.details)}>Copy details</button>
        {/if}
      </li>
    {/each}
  </ul>
{/if}

<style>
  .field {
    padding: 14px 0;
  }
  .check {
    display: flex;
    gap: 8px;
    align-items: center;
    margin-top: 8px;
  }
  input[type='checkbox'] {
    width: 18px;
    height: 18px;
    accent-color: var(--accent);
  }
  .small {
    font-size: 12px;
  }
  button.small {
    padding: 4px 10px;
  }
  .warn {
    color: var(--danger);
  }
  .reports {
    list-style: none;
    margin: 0;
    padding: 0 0 12px;
  }
  .reports li {
    border-top: 1px solid var(--border);
    padding: 10px 0;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .what {
    display: grid;
    gap: 2px;
    margin-right: auto;
    min-width: 0;
  }
  .status {
    white-space: nowrap;
  }
  pre {
    margin: 8px 0;
    padding: 10px;
    max-height: 320px;
    overflow: auto;
    background: var(--surface-2);
    border-radius: var(--radius);
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
  }
</style>
