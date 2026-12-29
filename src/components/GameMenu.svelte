<script lang="ts">
  // Right-click menu for a library game. Arrow keys move, Enter/Space picks,
  // Esc or a click outside closes. Every action calls an existing command.
  import { onMount, tick } from 'svelte';
  import { ipc } from '../lib/ipc';
  import { app, attempt, openGame, toast } from '../lib/state.svelte';
  import { titleOf } from '../lib/librarySort';
  import type { GameEntry } from '../lib/types';
  import CollectionMenuItems from './CollectionMenuItems.svelte';

  let { entry, x, y, onclose }: { entry: GameEntry; x: number; y: number; onclose: () => void } = $props();

  let menu: HTMLDivElement | undefined = $state();
  let confirmUninstall = $state(false);
  let left = $state(0);
  let top = $state(0);

  const id = $derived(entry.game.id);
  const status = $derived(entry.status);
  const busy = $derived(status === 'running' || status === 'downloading' || status === 'queued');
  const playable = $derived(status === 'installed' || status === 'update_available');
  const hasSaves = $derived(entry.game.save_locations.length > 0);

  // Keep the menu inside the window.
  onMount(async () => {
    left = x;
    top = y;
    await tick();
    if (!menu) return;
    const r = menu.getBoundingClientRect();
    left = Math.max(4, Math.min(x, window.innerWidth - r.width - 4));
    top = Math.max(4, Math.min(y, window.innerHeight - r.height - 4));
    focusItem(0);
  });

  const items = () => Array.from(menu?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? []);

  function focusItem(i: number) {
    const all = items();
    if (all.length) all[(i + all.length) % all.length].focus();
  }

  function onKey(e: KeyboardEvent) {
    const all = items();
    const i = all.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onclose();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      focusItem(i + 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      focusItem(i - 1);
    } else if (e.key === 'Home') {
      e.preventDefault();
      focusItem(0);
    } else if (e.key === 'End') {
      e.preventDefault();
      focusItem(-1);
    } else if (e.key === 'Tab') {
      onclose();
    }
  }

  function onPointerDown(e: PointerEvent) {
    if (menu && !menu.contains(e.target as Node)) onclose();
  }

  function act(fn: () => Promise<unknown> | void) {
    onclose();
    fn();
  }

  // The game page runs Play so a cloud save conflict gets its usual prompt.
  function play() {
    app.autoPlay = id;
    openGame(id);
  }

  async function uninstall() {
    const ok = await attempt(async () => {
      await ipc.uninstall(id);
      return true;
    });
    if (ok) toast(`${titleOf(entry)} was uninstalled`);
  }
</script>

<svelte:window onpointerdown={onPointerDown} onblur={onclose} onresize={onclose} />

<div
  class="menu"
  role="menu"
  tabindex="-1"
  aria-label="{titleOf(entry)} actions"
  style="left: {left}px; top: {top}px"
  bind:this={menu}
  onkeydown={onKey}
  oncontextmenu={(e) => e.preventDefault()}
>
  <button role="menuitem" disabled={!playable} onclick={() => act(play)}>Play</button>
  {#if entry.installed}
    <button role="menuitem" onclick={() => act(() => attempt(() => ipc.openInstallDir(id)))}>Open install folder</button>
  {/if}
  {#if hasSaves}
    <button role="menuitem" onclick={() => act(() => attempt(() => ipc.openSaveLocation(id, 0)))}>Open save folder</button>
  {/if}
  {#if entry.installed}
    <button role="menuitem" disabled={busy} onclick={() => act(() => attempt(() => ipc.verify(id)))}>Verify files</button>
  {/if}
  <CollectionMenuItems gameId={id} onpick={onclose} />
  {#if entry.installed}
    <hr />
    {#if confirmUninstall}
      <button role="menuitem" class="danger" onclick={() => act(uninstall)}>Really uninstall?</button>
      <button role="menuitem" onclick={() => (confirmUninstall = false)}>Keep</button>
    {:else}
      <button
        role="menuitem"
        class="danger"
        disabled={busy}
        onclick={async () => {
          confirmUninstall = true;
          await tick();
          focusItem(items().length - 2);
        }}>Uninstall</button>
    {/if}
  {/if}
</div>

<style>
  .menu {
    position: fixed;
    z-index: 20;
    min-width: 200px;
    max-height: calc(100vh - 8px);
    overflow-y: auto;
    padding: 4px;
    display: grid;
    background: var(--surface-2);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: 0 8px 24px rgb(0 0 0 / 0.5);
    outline: none;
  }
  button {
    border: none;
    background: none;
    text-align: left;
    padding: 6px 10px;
    border-radius: 4px;
    font-size: 13px;
  }
  button:hover:not(:disabled),
  button:focus-visible {
    background: var(--surface-3);
    outline: none;
  }
  button.danger {
    color: var(--danger);
  }
  hr {
    border: none;
    border-top: 1px solid var(--border);
    margin: 4px 2px;
  }
</style>
