<script lang="ts">
  import { api } from '../lib/api';
  import { toast } from '../lib/app.svelte';
  import type { Settings } from '../lib/types';

  let s = $state<Settings | null>(null);
  let games = $state<string[]>([]);
  let saving = $state(false);

  $effect(() => {
    api.get<Settings>('/api/settings').then((v) => (s = v));
    api.get<{ items: { id: string }[] }>('/api/games').then((r) => (games = r.items.map((g) => g.id)));
  });

  function toggleGame(id: string, on: boolean) {
    if (!s) return;
    s.auto_play = on ? [...new Set([...s.auto_play, id])] : s.auto_play.filter((g) => g !== id);
  }

  async function save() {
    if (!s) return;
    saving = true;
    try {
      s = await api.put<Settings>('/api/settings', s);
      toast('设置已保存');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      saving = false;
    }
  }
</script>

<div class="page">
  <h2>设置</h2>
  {#if s}
    <form class="box form" onsubmit={(e) => { e.preventDefault(); save(); }}>
      <label class="field">
        <span>自动维护间隔</span>
        <span class="row"><input class="input num" type="number" min="0" max="1440" bind:value={s.maintain_every_min} /> 分钟</span>
        <span class="muted small">每隔这么久检查一次所有 mod 的原文和创意工坊更新；填 0 关闭。只在后台服务运行时生效。</span>
      </label>
      <label class="row field-inline">
        <input type="checkbox" bind:checked={s.remote} />
        <span>查询 Steam 创意工坊（不需要账号或密钥）</span>
      </label>
      <div class="field">
        <span>每次维护后自动更新个人汉化包</span>
        {#each games as g}
          <label class="row field-inline"><input type="checkbox" checked={s.auto_play.includes(g)} onchange={(e) => toggleGame(g, (e.currentTarget as HTMLInputElement).checked)} /> {g}</label>
        {/each}
        <span class="muted small">游戏开着时会自动跳过，下一轮再试。</span>
      </div>
      <div><button class="btn pri" type="submit" disabled={saving}>保存</button></div>
    </form>
  {:else}
    <div class="muted">读取中…</div>
  {/if}
</div>

<style>
  .form { max-width: 620px; display: flex; flex-direction: column; gap: 16px; }
  .field { display: flex; flex-direction: column; gap: 4px; }
  .field > span:first-child { font-weight: 600; }
  .field-inline { gap: 6px; }
  .num { width: 100px; }
  .small { font-size: 12px; }
</style>
