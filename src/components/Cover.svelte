<script lang="ts">
  import { assetUrl } from '../lib/state.svelte';

  let { url, title }: { url: string | null; title: string } = $props();
  let failed = $state(false);
  const src = $derived(assetUrl(url));
</script>

<div class="cover">
  {#if src && !failed}
    <img {src} alt={title} loading="lazy" onerror={() => (failed = true)} />
  {:else}
    <span>{title}</span>
  {/if}
</div>

<style>
  .cover {
    aspect-ratio: 2 / 3;
    border-radius: var(--radius);
    overflow: hidden;
    background: linear-gradient(160deg, var(--surface-2), var(--surface));
    display: grid;
    place-items: center;
    text-align: center;
    padding: 0;
  }
  img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
  span {
    padding: 12px;
    font-weight: 600;
    color: var(--muted);
  }
</style>
