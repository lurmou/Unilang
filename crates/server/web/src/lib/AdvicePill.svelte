<script lang="ts">
  // 看板右上角的小标签「N 项建议」：点开才显示列表，每条可「不再提示」。
  import { api } from './api';
  import { app, go, submit } from './app.svelte';
  import type { Advice } from './types';

  const KEY = 'unilang.dismissed';
  let all = $state<Advice[]>([]);
  let dismissed = $state<Record<string, string>>(JSON.parse(localStorage.getItem(KEY) || '{}'));
  let open = $state(false);

  $effect(() => {
    void app.version;
    void app.overview;
    api.get<{ items: Advice[] }>('/api/advice').then((r) => (all = r.items)).catch(() => {});
  });

  // 记住的是 id 和当时的数字；数字变了就重新出现。
  const items = $derived(all.filter((a) => dismissed[a.id] !== a.sig));

  function dismiss(a: Advice) {
    dismissed = { ...dismissed, [a.id]: a.sig };
    localStorage.setItem(KEY, JSON.stringify(dismissed));
  }

  function act(a: Advice) {
    open = false;
    if (a.job) submit(a.job);
    else if (a.href) go(a.href);
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') open = false;
  }
</script>

<svelte:window onkeydown={onKey} />

{#if items.length}
  <div class="wrap">
    <button class="pill adv" aria-expanded={open} onclick={() => (open = !open)}>● {items.length} 项建议</button>
    {#if open}
      <button class="scrim" aria-label="关闭" onclick={() => (open = false)}></button>
      <div class="pop" role="dialog" aria-label="建议">
        {#each items as a (a.id)}
          <div class="it">
            <span class="dot" class:warn={a.level === 'warn'}>●</span>
            <span class="grow">{a.text}</span>
            <button class="link" onclick={() => act(a)}>{a.job ? '导入' : '去处理'}</button>
            <button class="link muted" title="数字变化前不再提示" onclick={() => dismiss(a)}>不再提示</button>
          </div>
        {/each}
      </div>
    {/if}
  </div>
{/if}

<style>
  .wrap { position: relative; }
  .adv { border: 0; background: var(--warn-bg); color: var(--warn); cursor: pointer; }
  .scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 9; cursor: default; }
  .pop { position: absolute; right: 0; top: calc(100% + 6px); width: 380px; z-index: 10; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); box-shadow: 0 8px 28px rgba(0, 0, 0, .25); padding: 4px 0; }
  .it { display: flex; gap: 8px; align-items: center; padding: 6px 12px; font-size: 12px; }
  .dot { color: var(--muted); }
  .dot.warn { color: var(--warn); }
  .link { border: 0; background: none; color: var(--accent); cursor: pointer; padding: 0; white-space: nowrap; font-size: 12px; }
  .link.muted { color: var(--muted); }
</style>
