<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, toast } from '../lib/state.svelte';
  import { copyText } from '../lib/clipboard';
  import type { ProblemEntry } from '../lib/types';

  let { problem }: { problem: ProblemEntry } = $props();
  let open = $state(false);
  let sending = $state(false);

  async function copy() {
    if (await copyText(problem.details)) toast('Details copied.');
    else toast("Couldn't copy. Open the details and select the text instead.", true);
  }

  async function send() {
    sending = true;
    const done = await attempt(() => ipc.problemSend(problem.id));
    sending = false;
    if (done !== undefined) {
      app.problem = { ...problem, status: 'sent' };
      toast('Sent to your server.');
    }
  }
</script>

<div class="problembar" role="alert">
  <div class="text">
    <strong>{problem.title}{problem.game_title ? ` · ${problem.game_title}` : ''}</strong>
    {#if problem.cause}
      <span>Likely cause: {problem.cause}</span>
    {:else if problem.error_line}
      <span class="muted">{problem.error_line}</span>
    {/if}
  </div>
  <button class="small" onclick={copy}>Copy details</button>
  {#if problem.status === 'sent'}
    <span class="muted state">Sent to your server</span>
  {:else if problem.status === 'queued'}
    <span class="muted state">Will be sent to your server</span>
  {:else}
    <button class="small" disabled={sending} onclick={send}>{sending ? 'Sending…' : 'Send to server'}</button>
  {/if}
  <button class="link small" onclick={() => (open = !open)}>{open ? 'Hide report' : 'Show report'}</button>
  <button class="link small" aria-label="Dismiss" onclick={() => (app.problem = null)}>✕</button>
</div>
{#if open}
  <pre class="report">{problem.details}</pre>
{/if}

<style>
  .problembar {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 20px;
    background: linear-gradient(90deg, #4a3a1f, var(--surface));
    border-bottom: 1px solid var(--border);
    font-size: 13px;
  }
  .text {
    display: grid;
    gap: 2px;
    margin-right: auto;
    min-width: 0;
  }
  .text span {
    overflow-wrap: anywhere;
  }
  .state {
    white-space: nowrap;
  }
  .small {
    padding: 5px 12px;
    font-size: 12px;
  }
  .report {
    margin: 0;
    padding: 10px 20px;
    max-height: 40vh;
    overflow: auto;
    background: var(--surface-2);
    border-bottom: 1px solid var(--border);
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    user-select: text;
  }
</style>
