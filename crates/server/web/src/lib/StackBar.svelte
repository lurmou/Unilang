<script lang="ts" module>
  import type { Counts } from './types';

  /** 进度条各段：顺序 = 从「做完」到「没做」。 */
  export const SEGMENTS: { key: keyof Counts; label: string; color: string }[] = [
    { key: 'final_', label: '定稿', color: 'var(--ok)' },
    { key: 'reviewed', label: '已校对', color: 'color-mix(in srgb, var(--ok) 60%, var(--panel2))' },
    { key: 'translated', label: '已翻译', color: 'var(--accent)' },
    { key: 'draft', label: '草稿', color: 'var(--info)' },
    { key: 'needs_review', label: '需复核', color: 'var(--warn)' },
    { key: 'untranslated', label: '未翻译', color: 'var(--panel2)' },
  ];
</script>

<script lang="ts">
  let { counts }: { counts: Counts } = $props();
  const total = $derived(SEGMENTS.reduce((a, s) => a + counts[s.key], 0));
</script>

<div class="stack" role="img" aria-label={SEGMENTS.map((s) => `${s.label} ${counts[s.key]}`).join('，')}>
  {#each SEGMENTS as s}
    {#if counts[s.key] > 0}
      <i style="width:{(counts[s.key] * 100) / Math.max(total, 1)}%;background:{s.color}" title="{s.label} {counts[s.key]} 条（{Math.round((counts[s.key] * 100) / Math.max(total, 1))}%）"></i>
    {/if}
  {/each}
</div>

<style>
  .stack { display: flex; height: 8px; border-radius: 99px; overflow: hidden; background: var(--panel2); }
  .stack i { display: block; height: 100%; min-width: 2px; }
</style>
