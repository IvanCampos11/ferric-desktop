<script lang="ts">
  // Fullscreen library for a TV or handheld, driven by a gamepad or the
  // arrow keys, Enter and Esc. Uses the same commands and state as the
  // normal window.
  import { onMount, tick } from 'svelte';
  import { bytes, percent, phaseLabel } from '../lib/format';
  import { ipc } from '../lib/ipc';
  import { app, attempt } from '../lib/state.svelte';
  import type { GameEntry } from '../lib/types';
  import { activate, ensureFocus, focusFirst, focusId, jumpRow, move } from './focus';
  import { pollGamepads } from './gamepad';
  import { keyAction, type Action } from './input';
  import TvGame from './TvGame.svelte';
  import TvHome from './TvHome.svelte';
  import TvMenu from './TvMenu.svelte';

  let games = $state<GameEntry[]>([]);
  let offline = $state(false);
  let gameId = $state<string | null>(null);
  let menuOpen = $state(false);
  let gameView: ReturnType<typeof TvGame> | undefined = $state();
  /** The tile a game page was opened from, to return to. */
  let fromTile: string | null = null;
  /** The last focused element with an id, to come back to after playing. */
  let lastFocus: string | null = null;

  let first = true;
  // Answers can arrive out of order: only the latest request counts, or an
  // old "running" could outlive the game and keep input paused.
  let requests = 0;
  let retry: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    app.libraryTick;
    const refresh = first;
    first = false;
    const mine = ++requests;
    clearTimeout(retry);
    attempt(() => ipc.library(refresh)).then((v) => {
      if (mine !== requests) return;
      if (!v) {
        // Don't stay on a stale "game is running" because one fetch failed.
        if (running) retry = setTimeout(() => app.libraryTick++, 3000);
        return;
      }
      games = v.games;
      offline = v.offline;
      tick().then(ensureFocus);
    });
  });

  const running = $derived(games.some((g) => g.status === 'running'));

  // A game started from here has the screen and the controller. When it
  // exits, bring the window back and put focus where it was.
  let wasRunning = false;
  $effect(() => {
    const now = running;
    if (wasRunning && !now) {
      ipc.tvFocus().catch(() => {});
      tick().then(() => focusId(lastFocus));
    }
    wasRunning = now;
  });

  function openGame(id: string, tile: string) {
    fromTile = tile;
    gameId = id;
    tick().then(focusFirst);
  }

  function closeGame() {
    gameId = null;
    tick().then(() => focusId(fromTile));
  }

  function back() {
    if (menuOpen) {
      menuOpen = false;
      tick().then(() => focusId(lastFocus));
    } else if (gameId) {
      if (!gameView?.back()) closeGame();
    } else {
      menuOpen = true;
    }
  }

  function toggleMenu() {
    if (menuOpen) back();
    else menuOpen = true;
  }

  function handle(a: Action) {
    switch (a) {
      case 'up':
      case 'down':
      case 'left':
      case 'right':
        move(a);
        break;
      case 'select':
        activate();
        break;
      case 'back':
        back();
        break;
      case 'menu':
        toggleMenu();
        break;
      case 'prevRow':
        jumpRow(-1);
        break;
      case 'nextRow':
        jumpRow(1);
        break;
    }
  }

  // Steam Input and some desktop tools also turn the controller into key
  // presses, so one press can arrive as both a pad action and a key. The same
  // action from the other source within a moment is that echo, not a second
  // press.
  const ECHO_MS = 150;
  let lastInput = { action: '' as Action | '', pad: false, at: 0 };
  function fromSource(a: Action, pad: boolean) {
    const now = performance.now();
    if (lastInput.action === a && lastInput.pad !== pad && now - lastInput.at < ECHO_MS) return;
    // Only presses that counted move the window, so a held direction that
    // arrives from both keeps repeating at one source's pace.
    lastInput = { action: a, pad, at: now };
    handle(a);
  }

  function onKey(e: KeyboardEvent) {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    const a = keyAction(e.key);
    if (!a) return;
    e.preventDefault();
    e.stopPropagation();
    fromSource(a, false);
  }

  function onFocusIn(e: FocusEvent) {
    const el = e.target as HTMLElement | null;
    if (el?.id && el.hasAttribute('data-tv')) lastFocus = el.id;
  }

  onMount(() => {
    // While a game runs it gets the controller: input only counts when
    // Ferric's window is the active one. Without a game, focus doesn't matter:
    // after one exits the compositor may not give it back.
    const stop = pollGamepads((a) => fromSource(a, true), () => !running || document.hasFocus());
    tick().then(ensureFocus);
    return () => {
      stop();
      clearTimeout(retry);
    };
  });

  const dl = $derived(app.download);
</script>

<svelte:window onkeydowncapture={onKey} />

<div class="tv" data-tv-scope onfocusin={onFocusIn}>
  <header>
    <span class="brand">FERRIC</span>
    {#if running}<span class="running">A game is running</span>{/if}
    {#if offline || app.session?.offline}<span class="offline">Offline</span>{/if}
  </header>

  <main>
    {#if gameId}
      {#key gameId}<TvGame bind:this={gameView} {gameId} />{/key}
    {:else}
      <TvHome {games} onopen={openGame} />
    {/if}
  </main>

  <footer>
    {#if dl}
      <div class="dl">
        <span class="dl-title">{phaseLabel(dl.phase)} {dl.title}</span>
        <span class="track"><span style="width: {percent(dl.done_bytes, dl.total_bytes)}%"></span></span>
        <span class="muted">
          {Math.floor(percent(dl.done_bytes, dl.total_bytes))}%{#if dl.phase === 'downloading' && dl.bytes_per_sec > 0} · {bytes(dl.bytes_per_sec)}/s{/if}
        </span>
      </div>
    {/if}
    <div class="hints" aria-hidden="true">
      <span><kbd class="a">A</kbd> Select</span>
      <span><kbd class="b">B</kbd> Back</span>
      <span><kbd>☰</kbd> Menu</span>
      {#if !gameId}<span><kbd>LB</kbd><kbd>RB</kbd> Rows</span>{/if}
    </div>
  </footer>

  {#if menuOpen}
    <TvMenu onclose={back} />
  {/if}
</div>

<style>
  .tv {
    --pad-x: clamp(28px, 4vw, 72px);
    --tile-w: clamp(132px, 12vw, 240px);
    position: fixed;
    inset: 0;
    display: flex;
    flex-direction: column;
    font-size: clamp(18px, 2.4vh, 30px);
    background: radial-gradient(ellipse at top, #1b2a3e, var(--bg) 70%);
    z-index: 5;
  }
  header {
    display: flex;
    align-items: center;
    gap: 1em;
    padding: 0.9em var(--pad-x) 0.6em;
  }
  .brand {
    font-weight: 800;
    letter-spacing: 0.18em;
    color: var(--accent);
  }
  .running {
    color: var(--play-hover);
    font-weight: 600;
    font-size: 0.85em;
  }
  .offline {
    margin-left: auto;
    color: var(--danger);
    font-weight: 700;
    font-size: 0.8em;
    text-transform: uppercase;
  }
  main {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    scrollbar-width: none;
    padding-bottom: 1em;
  }
  footer {
    display: flex;
    align-items: center;
    gap: 2em;
    padding: 0.6em var(--pad-x) 0.8em;
    border-top: 1px solid rgb(255 255 255 / 0.06);
    font-size: 0.8em;
  }
  .dl {
    flex: 1;
    min-width: 0;
    display: grid;
    grid-template-columns: minmax(0, auto) minmax(4em, 1fr) auto;
    align-items: center;
    gap: 0.8em;
  }
  .dl-title {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 600;
  }
  .track {
    height: 0.35em;
    border-radius: 0.2em;
    background: var(--surface-2);
    overflow: hidden;
  }
  .track span {
    display: block;
    height: 100%;
    background: var(--primary-hover);
  }
  .hints {
    margin-left: auto;
    display: flex;
    gap: 1.4em;
    color: var(--muted);
    white-space: nowrap;
  }
  kbd {
    display: inline-grid;
    place-items: center;
    min-width: 1.6em;
    height: 1.6em;
    padding: 0 0.35em;
    margin-right: 0.25em;
    border-radius: 0.8em;
    background: var(--surface-3);
    color: var(--text);
    font: inherit;
    font-weight: 700;
    font-size: 0.85em;
  }
  kbd.a {
    background: var(--play);
  }
  kbd.b {
    background: var(--danger);
  }

  /* Buttons sized for the couch, with a focus ring you can see from there. */
  :global([data-tv-scope] button:not(.tile)) {
    font-size: 1em;
    padding: 0.55em 1.1em;
    border-radius: 0.4em;
  }
  :global([data-tv-scope] button[data-tv]:not(.tile):focus) {
    outline: 0.18em solid var(--accent);
    outline-offset: 0.15em;
  }
  @media (prefers-reduced-motion: reduce) {
    main {
      scroll-behavior: auto;
    }
  }
</style>
