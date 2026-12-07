<script lang="ts">
  let { value }: { value: number } = $props();
</script>

<div class="bar" role="progressbar" aria-valuenow={Math.round(value)} aria-valuemin={0} aria-valuemax={100}>
  <div class="fill" style="width: {value}%"></div>
</div>

<style>
  .bar {
    height: 6px;
    background: var(--surface-2);
    border-radius: 3px;
    overflow: hidden;
  }
  .fill {
    height: 100%;
    background: var(--primary);
    transition: width 0.4s ease;
  }
</style>
