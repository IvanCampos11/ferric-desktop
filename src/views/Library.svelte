<script lang="ts">
  import { ipc } from '../lib/ipc';
  import { app, attempt, openGame } from '../lib/state.svelte';
  import { ago, duration, percent } from '../lib/format';
  import type { GameEntry, GameStatus } from '../lib/types';
  import {
    filterOptions,
    loadFilter,
    loadSort,
    matches,
    saveFilter,
    saveSort,
    sortOptions,
    sorted,
    titleOf,
    type FilterBy,
    type SortBy,
  } from '../lib/librarySort';
  import Cover from '../components/Cover.svelte';
  import GameMenu from '../components/GameMenu.svelte';
  import UpdateAllButton from '../components/UpdateAllButton.svelte';
  import GameDetail from './GameDetail.svelte';
  import CollectionsDialog from '../components/CollectionsDialog.svelte';
  import { collections, FAVOURITES, lists, listName, loadCollections } from '../lib/collections.svelte';

  // Which collection the library is narrowed to ('' = everything).
  let listId = $state(localStorage.getItem('library.collection') ?? '');
  let editing = $state(false);
  const picked = $derived(lists().find((c) => c.id === listId));
  const favourites = $derived(new Set(lists().find((c) => c.id === FAVOURITES)?.game_ids));
  $effect(() => localStorage.setItem('library.collection', listId));

  let games = $state<GameEntry[]>([]);
  let offline = $state(false);
  let query = $state('');
  let sortBy = $state<SortBy>(loadSort());
  let filterBy = $state<FilterBy>(loadFilter());
  let refreshing = $state(false);
  let search: HTMLInputElement | undefined = $state();
  let menu = $state<{ entry: GameEntry; x: number; y: number } | null>(null);

  async function load(refresh: boolean) {
    refreshing = refresh;
    if (refresh) loadCollections();
    const view = await attempt(() => ipc.library(refresh));
    refreshing = false;
    if (view) {
      games = view.games;
      offline = view.offline;
    }
  }

  // First load asks the server; later state changes re-read the local cache.
  let first = true;
  $effect(() => {
    app.libraryTick;
    load(first);
    first = false;
  });

  const onDisk = (g: GameEntry) => g.status !== 'not_installed' && g.status !== 'unavailable';

  const visible = $derived(
    sorted(
      games.filter((g) => {
        if (!matches(g, filterBy)) return false;
        if (picked && !picked.game_ids.includes(g.game.id)) return false;
        const q = query.trim().toLowerCase();
        return !q || titleOf(g).toLowerCase().includes(q);
      }),
      sortBy,
    ),
  );

  $effect(() => saveSort(sortBy));
  $effect(() => saveFilter(filterBy));

  // Ctrl/Cmd+F (handled in App) lands here.
  $effect(() => {
    if (app.focusSearch && search) {
      app.focusSearch = false;
      search.focus();
      search.select();
    }
  });

  // Esc on a game page goes back to the library home, unless a menu, dialog
  // or text field has it.
  function onWindowKey(e: KeyboardEvent) {
    if (e.key !== 'Escape' || e.defaultPrevented || menu || app.view !== 'game') return;
    const t = e.target as HTMLElement | null;
    if (t?.closest('input, textarea, select, [contenteditable="true"]')) return;
    if (document.querySelector('[role="dialog"]')) return;
    e.preventDefault();
    app.view = 'library';
  }

  // Right click, the menu key or Shift+F10. Keyboard-opened menus have no
  // pointer position, so they open at the element.
  function openMenu(e: MouseEvent, entry: GameEntry) {
    e.preventDefault();
    let { clientX: x, clientY: y } = e;
    if (x === 0 && y === 0) {
      const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
      x = r.left + 16;
      y = r.top + r.height / 2;
    }
    menu = { entry, x, y };
  }

  function closeMenu() {
    const id = menu?.entry.game.id;
    menu = null;
    // Give focus back to the tile the menu was opened from.
    if (id) (document.getElementById(`row-${id}`) ?? document.getElementById(`card-${id}`))?.focus();
  }

  // Sidebar groups: favourites pinned on top, then what's on this computer,
  // then everything else.
  const isFavourite = (g: GameEntry) => favourites.has(g.game.id);
  const others = $derived(visible.filter((g) => !isFavourite(g)));
  const groups = $derived(
    [
      { label: 'Favourites', items: visible.filter(isFavourite) },
      { label: 'Installed', items: others.filter(onDisk) },
      { label: 'Not installed', items: others.filter((g) => !onDisk(g)) },
    ].filter((grp) => grp.items.length),
  );
  const ordered = $derived(groups.flatMap((grp) => grp.items));

  // Home shelf: most recently played first.
  const recent = $derived(
    games
      .filter((g) => g.game.playtime?.last_played_at)
      .sort((a, b) => (b.game.playtime!.last_played_at! > a.game.playtime!.last_played_at! ? 1 : -1))
      .slice(0, 6),
  );

  const selectedId = $derived(app.view === 'game' ? app.gameId : null);

  const hints: Partial<Record<GameStatus, string>> = {
    update_available: 'Update',
    interrupted: 'Paused',
    queued: 'Queued',
    downloading: 'Downloading',
    running: 'Playing',
  };

  // Up/Down move through the list like a launcher sidebar.
  function onListKey(e: KeyboardEvent) {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    if (!ordered.length) return;
    const i = ordered.findIndex((g) => g.game.id === selectedId);
    const next = e.key === 'ArrowDown' ? Math.min(ordered.length - 1, i + 1) : Math.max(0, i - 1);
    const g = ordered[i < 0 ? 0 : next];
    openGame(g.game.id);
    document.getElementById(`row-${g.game.id}`)?.focus();
  }
</script>

<svelte:window onkeydown={onWindowKey} />

<div class="library">
  <aside class="sidebar">
    <div class="tools">
      <input type="search" placeholder="Search games" aria-label="Search games" title="Search (Ctrl+F)" bind:value={query} bind:this={search} />
      <button class="icon" title="Refresh from the server" aria-label="Refresh" onclick={() => load(true)} disabled={refreshing}>
        <span class:spin={refreshing}>⟳</span>
      </button>
    </div>
    <div class="filters">
      <button class="home" class:active={!selectedId} onclick={() => (app.view = 'library')}>Home</button>
      <select aria-label="Show" title="Show" bind:value={filterBy}>
        {#each filterOptions as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
      </select>
      <select aria-label="Sort by" title="Sort by" bind:value={sortBy}>
        {#each sortOptions as o (o.value)}<option value={o.value}>{o.label}</option>{/each}
      </select>
    </div>

    {#if lists().length}
      <div class="filters">
        <select aria-label="Collection" title="Collection" value={picked ? listId : ''} onchange={(e) => (listId = e.currentTarget.value)}>
          <option value="">All collections</option>
          {#each lists() as c (c.id)}<option value={c.id}>{listName(c)}</option>{/each}
        </select>
        <button class="home" onclick={() => (editing = true)}>Edit</button>
      </div>
      {#if offline && collections.view?.pending}
        <p class="notice">Collection changes will sync when the server is reachable.</p>
      {/if}
    {/if}

    {#if offline}
      <p class="notice">Offline: showing your cached library. Installed games still play.</p>
    {/if}

    <div class="list" role="listbox" aria-label="Games" tabindex="-1" onkeydown={onListKey}>
      {#each groups as grp (grp.label)}
        <div class="group">{grp.label} <span>({grp.items.length})</span></div>
        {#each grp.items as g (g.game.id)}
          {@const title = titleOf(g)}
          <button
            id="row-{g.game.id}"
            class="row"
            class:selected={g.game.id === selectedId}
            class:dim={!onDisk(g)}
            role="option"
            aria-selected={g.game.id === selectedId}
            onclick={() => openGame(g.game.id)}
            oncontextmenu={(e) => openMenu(e, g)}
            title={title}
          >
            <span class="thumb"><Cover url={g.game.cover_url} title="" /></span>
            <span class="name">{title}</span>
            {#if g.status === 'downloading' && app.download?.game_id === g.game.id}
              <span class="hint dl">{Math.floor(percent(app.download.done_bytes, app.download.total_bytes))}%</span>
            {:else if hints[g.status]}
              <span class="hint {g.status}">{hints[g.status]}</span>
            {/if}
          </button>
        {/each}
      {:else}
        <p class="muted empty">
          {games.length === 0 ? 'No games yet. Ask your server admin to add some.' : 'No games match.'}
        </p>
      {/each}
    </div>
  </aside>

  <section class="pane">
    {#if selectedId}
      {#key selectedId}<GameDetail gameId={selectedId} />{/key}
    {:else}
      <div class="page home">
        {#if recent.length}
          <h2>Recently played</h2>
          <div class="shelf recent">
            {#each recent as g (g.game.id)}
              <button class="card wide" onclick={() => openGame(g.game.id)} oncontextmenu={(e) => openMenu(e, g)} title={titleOf(g)}>
                <Cover url={g.game.banner_url ?? g.game.cover_url} title={titleOf(g)} wide />
                <span class="overlay">
                  <span class="otitle">{titleOf(g)}</span>
                  {#if g.game.playtime?.last_played_at}
                    <span class="when">
                      {ago(g.game.playtime.last_played_at)}
                      {#if g.game.playtime.total_seconds > 0} · {duration(g.game.playtime.total_seconds)}{/if}
                    </span>
                  {/if}
                </span>
              </button>
            {/each}
          </div>
        {/if}
        <div class="heading">
          <h2>All games <span class="muted">({visible.length})</span></h2>
          <UpdateAllButton {games} />
        </div>
        {#if visible.length === 0}
          <p class="muted">{games.length === 0 ? 'No games yet. Ask your server admin to add some.' : 'No games match.'}</p>
        {:else}
          <div class="shelf">
            {#each visible as g (g.game.id)}
              {@const title = titleOf(g)}
              <button id="card-{g.game.id}" class="card" onclick={() => openGame(g.game.id)} oncontextmenu={(e) => openMenu(e, g)} {title}>
                <Cover url={g.game.cover_url} {title} />
                {#if g.status === 'downloading' && app.download?.game_id === g.game.id}
                  <div class="progress" style="width: {percent(app.download.done_bytes, app.download.total_bytes)}%"></div>
                {/if}
                {#if hints[g.status]}<span class="badge {g.status}">{hints[g.status]}</span>{/if}
                {#if g.compat}<span class="tag" title="Windows version, runs with Proton">Proton</span>{/if}
                <span class="title">{title}</span>
              </button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  </section>
</div>

{#if editing}
  <CollectionsDialog onclose={() => (editing = false)} />
{/if}

{#if menu}
  {#key menu}<GameMenu entry={menu.entry} x={menu.x} y={menu.y} onclose={closeMenu} />{/key}
{/if}

<style>
  .library {
    display: grid;
    grid-template-columns: 280px minmax(0, 1fr);
    height: 100%;
    min-height: 0;
  }
  @media (max-width: 1000px) {
    .library {
      grid-template-columns: 230px minmax(0, 1fr);
    }
  }
  .sidebar {
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: linear-gradient(180deg, var(--surface), var(--bg-2));
    border-right: 1px solid var(--border);
  }
  .tools {
    display: flex;
    gap: 6px;
    padding: 12px 12px 8px;
  }
  .tools input {
    flex: 1;
    min-width: 0;
    background: var(--bg);
  }
  .icon {
    padding: 6px 10px;
    font-size: 16px;
    line-height: 1;
  }
  .spin {
    display: inline-block;
    animation: spin 1s linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  .filters {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 0 12px 10px;
    border-bottom: 1px solid var(--border);
  }
  .home {
    padding: 4px 10px;
    font-size: 12px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
  .home.active {
    background: var(--surface-3);
  }
  .filters select {
    flex: 1;
    min-width: 0;
    padding: 4px 6px;
    font-size: 12px;
    background: var(--bg);
  }
  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin-top: 28px;
  }
  .heading:first-child {
    margin-top: 0;
  }
  .heading h2 {
    margin: 4px 0 14px;
  }
  .heading :global(button) {
    margin-bottom: 10px;
  }
  .notice {
    margin: 10px 12px 0;
    padding: 8px 10px;
    border-radius: var(--radius);
    background: var(--surface-2);
    color: var(--muted);
    font-size: 12px;
  }
  .list {
    flex: 1;
    overflow-y: auto;
    padding: 6px 6px 16px;
    outline: none;
  }
  .group {
    padding: 12px 8px 6px;
    font-size: 11px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
  }
  .group span {
    font-weight: 400;
  }
  .row {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 4px 8px;
    border: none;
    border-radius: 4px;
    background: none;
    text-align: left;
  }
  .row:hover:not(:disabled) {
    background: var(--surface-2);
  }
  .row.selected,
  .row.selected:hover:not(:disabled) {
    background: linear-gradient(90deg, var(--primary), #2d5f93);
    color: #fff;
  }
  .row.dim .name {
    color: var(--muted);
  }
  .row.selected .name {
    color: #fff;
  }
  .thumb {
    width: 22px;
    flex-shrink: 0;
  }
  .thumb :global(.cover) {
    border-radius: 3px;
  }
  .name {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .hint {
    flex-shrink: 0;
    font-size: 11px;
    font-weight: 600;
    color: var(--primary-hover);
  }
  .hint.running {
    color: var(--play-hover);
  }
  .row.selected .hint {
    color: #fff;
  }
  .empty {
    padding: 24px 12px;
    text-align: center;
  }
  .pane {
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }
  .home h2 {
    font-size: 13px;
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--muted);
    margin: 4px 0 14px;
  }
  .shelf {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
    gap: 18px;
  }
  /* One row of landscape cards; extra ones are hidden rather than wrapping. */
  .shelf.recent {
    grid-template-columns: repeat(auto-fill, minmax(240px, 1fr));
    grid-template-rows: auto;
    grid-auto-rows: 0;
    row-gap: 0;
    overflow: hidden;
  }
  .card.wide {
    gap: 0;
    overflow: hidden; /* cards pushed into the hidden second row stay invisible */
    border-radius: var(--radius);
  }
  .overlay {
    position: absolute;
    inset: auto 0 0 0;
    padding: 28px 12px 10px;
    display: grid;
    gap: 2px;
    border-radius: 0 0 var(--radius) var(--radius);
    background: linear-gradient(transparent, rgb(0 0 0 / 0.85));
  }
  .otitle {
    font-weight: 700;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .when {
    font-size: 12px;
    color: var(--muted);
  }
  .card {
    position: relative;
    background: none;
    border: none;
    padding: 0;
    display: grid;
    gap: 8px;
    text-align: left;
  }
  .card :global(.cover) {
    box-shadow: 0 6px 16px rgb(0 0 0 / 0.45);
    transition: transform 0.12s ease;
  }
  .card:hover :global(.cover) {
    transform: translateY(-2px);
    outline: 2px solid var(--primary-hover);
  }
  .title {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--muted);
  }
  .card:hover .title {
    color: var(--text);
  }
  .badge {
    position: absolute;
    top: 8px;
    left: 8px;
    font-size: 11px;
    font-weight: 600;
    padding: 3px 7px;
    border-radius: 3px;
    background: rgb(0 0 0 / 0.75);
  }
  .badge.update_available {
    background: var(--primary);
  }
  .badge.running {
    background: var(--play);
  }
  .tag {
    position: absolute;
    top: 8px;
    right: 8px;
    font-size: 10px;
    font-weight: 600;
    padding: 2px 6px;
    border-radius: 3px;
    background: rgb(0 0 0 / 0.75);
    color: var(--muted);
  }
  .progress {
    position: absolute;
    top: 0;
    left: 0;
    height: 4px;
    background: var(--primary-hover);
    border-radius: var(--radius) 0 0 0;
  }
</style>
