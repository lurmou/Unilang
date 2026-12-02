<script lang="ts">
  import { api } from '../lib/api';
  import { app, toast } from '../lib/app.svelte';
  import type { Term } from '../lib/types';

  const scopes = $derived([
    { value: 'global', label: '全局（所有游戏）' },
    ...(app.overview?.games ?? []).map((g) => ({ value: 'game:' + g.id, label: '游戏：' + g.name })),
    ...(app.overview?.mods ?? []).map((m) => ({ value: 'mod:' + m.id, label: 'mod：' + m.name })),
  ]);
  let scope = $state('global');
  let items = $state<Term[]>([]);
  let filter = $state('');
  let onlyCandidates = $state(false);

  async function load() {
    try {
      items = (await api.get<{ items: Term[] }>('/api/terms?scope=' + encodeURIComponent(scope))).items;
    } catch (e) {
      toast((e as Error).message);
    }
  }
  $effect(() => {
    void scope;
    void app.version;
    load();
  });

  const shown = $derived(
    items.filter(
      (t) =>
        (!onlyCandidates || !t.approved) &&
        (!filter.trim() || (t.source + ' ' + t.target).toLowerCase().includes(filter.trim().toLowerCase())),
    ),
  );

  let src = $state('');
  let tgt = $state('');
  let forbid = $state('');
  let note = $state('');
  async function add() {
    if (!src.trim() || !tgt.trim()) return;
    try {
      await api.post('/api/terms', {
        scope,
        source: src,
        target: tgt,
        forbidden: forbid.split(/[,，、]/).map((s) => s.trim()).filter(Boolean),
        note: note || null,
      });
      src = tgt = forbid = note = '';
      load();
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function approve(t: Term) {
    if (!t.target.trim()) {
      edit(t);
      toast('先填译文再确认');
      return;
    }
    await api.post(`/api/terms/${t.id}/approve`).catch((e) => toast((e as Error).message));
    load();
  }
  async function del(t: Term) {
    if (!confirm(`删除术语「${t.source}」？`)) return;
    await api.del(`/api/terms/${t.id}`).catch((e) => toast((e as Error).message));
    load();
  }
  function edit(t: Term) {
    src = t.source;
    tgt = t.target;
    forbid = t.forbidden.join('、');
    note = t.note ?? '';
  }
</script>

<div class="page">
  <h2>术语库</h2>
  <p class="muted">术语分层生效：全局 → 游戏 → mod，越具体的层优先。翻译时自动提示，检查时会标出没按术语翻译的条目。</p>
  <div class="row bar">
    <select class="input" style="max-width:320px" bind:value={scope} aria-label="作用域">
      {#each scopes as s}<option value={s.value}>{s.label}</option>{/each}
    </select>
    <input class="input" style="max-width:240px" bind:value={filter} placeholder="筛选" aria-label="筛选术语" />
    <label class="row small"><input type="checkbox" bind:checked={onlyCandidates} /> 只看待确认的候选</label>
  </div>

  <form class="box row add" onsubmit={(e) => { e.preventDefault(); add(); }}>
    <input class="input" bind:value={src} placeholder="原文，如 Storage Bus" aria-label="原文" />
    <input class="input" bind:value={tgt} placeholder="译文，如 存储总线" aria-label="译文" />
    <input class="input" bind:value={forbid} placeholder="不要译成（可选，多个用顿号分隔）" aria-label="禁用译法" />
    <input class="input" bind:value={note} placeholder="备注（可选）" aria-label="备注" />
    <button class="btn pri" type="submit" disabled={!src.trim() || !tgt.trim()}>保存</button>
  </form>

  <table class="grid">
    <thead><tr><th>原文</th><th>译文</th><th>不要译成</th><th>备注</th><th></th></tr></thead>
    <tbody>
      {#each shown as t (t.id)}
        <tr class:cand={!t.approved}>
          <td><b>{t.source}</b>{#if !t.approved}<span class="pill">候选</span>{/if}</td>
          <td>{t.target || '—'}</td>
          <td class="muted">{t.forbidden.join('、')}</td>
          <td class="muted small">{t.note ?? ''}</td>
          <td class="row acts">
            {#if !t.approved}<button class="btn sm pri" onclick={() => approve(t)}>确认</button>{/if}
            <button class="btn sm" onclick={() => edit(t)}>编辑</button>
            <button class="btn sm danger" onclick={() => del(t)}>删除</button>
          </td>
        </tr>
      {:else}
        <tr><td colspan="5" class="empty">这个作用域里还没有术语。</td></tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  .bar { margin-bottom: 10px; flex-wrap: wrap; }
  .add { margin-bottom: 12px; flex-wrap: wrap; }
  .add .input { flex: 1; min-width: 160px; }
  .cand td { background: var(--warn-bg); }
  .pill { background: var(--panel2); color: var(--muted); margin-left: 6px; }
  .acts { justify-content: flex-end; gap: 4px; }
  .small { font-size: 12px; }
</style>
