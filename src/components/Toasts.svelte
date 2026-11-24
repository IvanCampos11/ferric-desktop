<script lang="ts">
  import { app } from '../lib/state.svelte';
</script>

<div class="toasts" aria-live="polite">
  {#each app.toasts as t (t.id)}
    <div class="toast" class:error={t.error}>{t.text}</div>
  {/each}
</div>

<style>
  .toasts {
    position: fixed;
    right: 20px;
    bottom: 20px;
    display: grid;
    gap: 8px;
    max-width: 380px;
    z-index: 10;
  }
  .toast {
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-left: 3px solid var(--ok);
    border-radius: var(--radius);
    padding: 10px 14px;
    box-shadow: 0 6px 20px rgb(0 0 0 / 0.4);
    user-select: text;
  }
  .toast.error {
    border-left-color: var(--danger);
  }
</style>
