<script lang="ts">
  import { api } from '../lib/api';
  import { app, toast } from '../lib/app.svelte';
  import Icon from '../lib/Icon.svelte';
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
  // 大术语表渐进渲染：默认先渲染 200 条，避免数千条术语一次撑爆 DOM。
  let renderLimit = $state(200);
  $effect(() => {
    void scope;
    void filter;
    void onlyCandidates;
    renderLimit = 200;
  });
  const visibleTerms = $derived(shown.slice(0, renderLimit));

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

  // ── 4.1 健壮导入/导出（CSV / TSV / JSON） ──
  let importDlg = $state(false);
  let importText = $state('');
  let importOverwrite = $state(false);
  let importing = $state(false);

  async function onImportFile(e: Event) {
    const file = (e.currentTarget as HTMLInputElement).files?.[0];
    if (!file) return;
    const buf = await file.arrayBuffer();
    try {
      importText = new TextDecoder('utf-8', { fatal: true }).decode(buf);
    } catch {
      importText = new TextDecoder('gb18030').decode(buf);
      toast('检测到 GBK/GB18030 编码，已自动转换');
    }
  }

  async function runImport() {
    if (!importText.trim() || importing) return;
    importing = true;
    try {
      const r = await api.post<{ imported: number; skipped: number; total: number }>('/api/terms/import', {
        scope,
        text: importText,
        overwrite: importOverwrite,
      });
      toast(`导入完成：新增/更新 ${r.imported} 条${r.skipped ? `，跳过已存在 ${r.skipped} 条` : ''}`);
      importDlg = false;
      importText = '';
      load();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      importing = false;
    }
  }

  async function exportCsv() {
    try {
      const r = await api.get<{ csv: string; count: number }>('/api/terms/export?scope=' + encodeURIComponent(scope));
      const blob = new Blob(['\uFEFF' + r.csv], { type: 'text/csv;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `unilang-terms-${scope.replace(/[^a-zA-Z0-9_-]/g, '_')}.csv`;
      a.click();
      URL.revokeObjectURL(url);
      toast(`已导出 ${r.count} 条术语`);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  // ── 4.2 AI 辅助术语预提取 ──
  type AiCand = { source: string; target: string; note: string; checked: boolean };
  let aiDlg = $state(false);
  let aiModId = $state<number>(0);
  let aiLoading = $state(false);
  let aiSaving = $state(false);
  let aiCands = $state<AiCand[]>([]);
  let aiInfo = $state('');

  function openAiExtract() {
    const mods = app.overview?.mods ?? [];
    if (!mods.length) {
      toast('请先导入至少一个 Mod');
      return;
    }
    const m = scope.startsWith('mod:') ? Number(scope.slice(4)) : mods[0].id;
    aiModId = mods.some((x) => x.id === m) ? m : mods[0].id;
    aiCands = [];
    aiInfo = '';
    aiDlg = true;
  }

  async function runFreqExtract() {
    if (!aiModId || aiLoading) return;
    aiLoading = true;
    aiInfo = '';
    try {
      const r = await api.get<{
        terms: { source: string; target: string; count: number; note: string }[];
      }>(`/api/mods/${aiModId}/terms/frequent`);
      aiCands = r.terms.map((t) => ({ source: t.source, target: t.target, note: t.note, checked: !!t.target.trim() }));
      aiInfo = `纯本地统计到 ${r.terms.length} 条高频重复短语（零 Token；已有译文的已自动勾选，其余填上译文后勾选入库）`;
      if (!r.terms.length) toast('未发现重复出现 2 次以上的新短语');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      aiLoading = false;
    }
  }

  async function runAiExtract() {
    if (!aiModId || aiLoading) return;
    aiLoading = true;
    aiInfo = '';
    try {
      const r = await api.post<{
        engine_id: string;
        model: string;
        terms: { source: string; target: string; note: string }[];
        prompt_tokens: number;
        completion_tokens: number;
      }>(`/api/mods/${aiModId}/terms/ai-extract`, {});
      aiCands = r.terms.map((t) => ({ ...t, checked: true }));
      aiInfo = `由 ${r.engine_id}${r.model ? ` · ${r.model}` : ''} 提取 ${r.terms.length} 条${
        r.prompt_tokens + r.completion_tokens > 0 ? `（消耗 ${r.prompt_tokens + r.completion_tokens} tokens）` : ''
      }`;
      if (!r.terms.length) toast('未发现新的候选术语（可能均已入库）');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      aiLoading = false;
    }
  }

  async function saveAiCands() {
    const picked = aiCands.filter((c) => c.checked && c.source.trim() && c.target.trim());
    if (!picked.length || aiSaving) return;
    aiSaving = true;
    try {
      for (const c of picked) {
        await api.post('/api/terms', {
          scope,
          source: c.source.trim(),
          target: c.target.trim(),
          forbidden: [],
          note: c.note.trim() || null,
        });
      }
      toast(`已批量入库 ${picked.length} 条术语`);
      aiDlg = false;
      load();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      aiSaving = false;
    }
  }
</script>

<div class="page">
  <h2>术语库<span class="q" title="分层生效：全局 → 游戏 → Mod，越具体的层优先。翻译与 AI 巡检时自动注入，质检时标出未遵守术语的条目">?</span></h2>
  <div class="row bar">
    <select class="input" style="max-width:320px" bind:value={scope} aria-label="作用域">
      {#each scopes as s}<option value={s.value}>{s.label}</option>{/each}
    </select>
    <input class="input" style="max-width:240px" bind:value={filter} placeholder="筛选" aria-label="筛选术语" />
    <label class="row small"><input type="checkbox" bind:checked={onlyCandidates} /> 只看待确认的候选</label>
    <span class="grow"></span>
    <button class="ib box" onclick={openAiExtract} title="提取术语：从 Mod 原文统计高频短语（免费）或用大模型预提取" aria-label="提取术语"><Icon name="sparkles" size={14} /></button>
    <button class="ib box" onclick={() => (importDlg = true)} title="导入术语表（支持 CSV / TSV / JSON）" aria-label="导入术语"><Icon name="download" size={14} /></button>
    <button class="ib box" onclick={exportCsv} title="导出当前作用域术语表为 CSV" aria-label="导出 CSV"><Icon name="upload" size={14} /></button>
  </div>

  <form class="box row add" onsubmit={(e) => { e.preventDefault(); add(); }}>
    <input class="input" bind:value={src} placeholder="原文，如 Storage Bus" aria-label="原文" />
    <input class="input" bind:value={tgt} placeholder="译文，如 存储总线" aria-label="译文" />
    <input class="input" bind:value={forbid} placeholder="不要译成（可选，顿号分隔）" aria-label="禁用译法" />
    <input class="input" bind:value={note} placeholder="备注（可选）" aria-label="备注" />
    <button class="ib pri" type="submit" disabled={!src.trim() || !tgt.trim()} title="保存术语" aria-label="保存"><Icon name="plus" size={15} /></button>
  </form>

  <table class="grid">
    <thead><tr><th>原文</th><th>译文</th><th>不要译成</th><th>备注</th><th></th></tr></thead>
    <tbody>
      {#each visibleTerms as t (t.id)}
        <tr class:cand={!t.approved}>
          <td><b>{t.source}</b>{#if !t.approved}<span class="pill">候选</span>{/if}</td>
          <td>{t.target || '—'}</td>
          <td class="muted">{t.forbidden.join('、')}</td>
          <td class="muted small">{t.note ?? ''}</td>
          <td class="row acts">
            {#if !t.approved}<button class="ib sm pri" onclick={() => approve(t)} title="确认候选术语" aria-label="确认"><Icon name="check" size={13} /></button>{/if}
            <button class="ib sm" onclick={() => edit(t)} title="编辑术语" aria-label="编辑"><Icon name="pencil" size={13} /></button>
            <button class="ib sm danger" onclick={() => del(t)} title="删除术语" aria-label="删除"><Icon name="trash" size={13} /></button>
          </td>
        </tr>
      {:else}
        <tr><td colspan="5" class="empty">这个作用域里还没有术语。</td></tr>
      {/each}
    </tbody>
  </table>
  {#if shown.length > visibleTerms.length}
    <div class="row" style="justify-content:center;gap:8px;margin-top:10px">
      <span class="muted small">已显示 {visibleTerms.length} / {shown.length} 条</span>
      <button class="btn sm" onclick={() => (renderLimit += 300)}>加载更多</button>
      <button class="btn sm" onclick={() => (renderLimit = shown.length)}>显示全部</button>
    </div>
  {/if}
</div>

{#if importDlg}
  <div class="dlg-wrap" role="presentation" onclick={() => (importDlg = false)}>
    <div class="dlg" role="dialog" aria-label="导入术语表" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">导入术语到「{scopes.find((x) => x.value === scope)?.label ?? scope}」</b>
        <button class="btn sm" onclick={() => (importDlg = false)}>关闭</button>
      </div>
      <div class="row" style="margin-bottom:8px;gap:8px">
        <input type="file" accept=".csv,.tsv,.json,.txt" onchange={onImportFile} />
        <label class="row small"><input type="checkbox" bind:checked={importOverwrite} /> 覆盖同名</label>
      </div>
      <textarea class="input mono small" rows="8" bind:value={importText} placeholder="粘贴 CSV / TSV / JSON，或选择文件…"></textarea>
      <div class="row" style="justify-content:flex-end;gap:8px;margin-top:10px">
        <button class="btn sm" onclick={() => (importDlg = false)}>取消</button>
        <button class="btn sm pri" disabled={!importText.trim() || importing} onclick={runImport}>{importing ? '导入中…' : '开始导入'}</button>
      </div>
    </div>
  </div>
{/if}

{#if aiDlg}
  <div class="dlg-wrap" role="presentation" onclick={() => (aiDlg = false)}>
    <div class="dlg" role="dialog" aria-label="AI 术语预提取" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">提取术语（高频重复 / AI 抽词）</b>
        <button class="btn sm" onclick={() => (aiDlg = false)}>关闭</button>
      </div>
      <div class="row" style="gap:8px;margin-bottom:10px;flex-wrap:wrap">
        <select class="input grow" bind:value={aiModId}>
          {#each app.overview?.mods ?? [] as m}
            <option value={m.id}>{m.game_id} / {m.name}</option>
          {/each}
        </select>
        <button class="btn sm" disabled={aiLoading} onclick={runFreqExtract} title="纯本地统计出现 2 次以上的重复短语，不消耗 Token">{aiLoading ? '统计中…' : '高频重复（免费）'}</button>
        <button class="btn sm pri" disabled={aiLoading} onclick={runAiExtract}>{aiLoading ? '提取中…' : 'AI 抽词'}</button>
      </div>
      {#if aiInfo}<div class="muted small" style="margin-bottom:8px">{aiInfo}</div>{/if}
      {#if aiCands.length > 0}
        <div class="col" style="gap:6px;max-height:46vh;overflow:auto;margin-bottom:10px">
          {#each aiCands as c}
            <div class="row" style="gap:6px;align-items:center">
              <input type="checkbox" bind:checked={c.checked} />
              <input class="input small" style="width:32%" bind:value={c.source} placeholder="原文" />
              <span class="muted">→</span>
              <input class="input small" style="width:30%" bind:value={c.target} placeholder="译文" />
              <input class="input small grow" bind:value={c.note} placeholder="备注" />
            </div>
          {/each}
        </div>
        <div class="row" style="justify-content:space-between;align-items:center">
          <span class="muted small">将入库到当前作用域：{scopes.find((x) => x.value === scope)?.label ?? scope}</span>
          <button class="btn sm pri" disabled={aiSaving || !aiCands.some((c) => c.checked)} onclick={saveAiCands}>
            {aiSaving ? '保存中…' : `批量入库（${aiCands.filter((c) => c.checked).length} 条）`}
          </button>
        </div>
      {:else if !aiLoading}
        <div class="muted small">暂无候选</div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .bar { margin-bottom: 10px; flex-wrap: wrap; }
  .add { margin-bottom: 12px; flex-wrap: wrap; }
  .add .input { flex: 1; min-width: 160px; }
  .cand td { background: var(--warn-bg); }
  .pill { background: var(--panel2); color: var(--muted); margin-left: 6px; }
  .acts { justify-content: flex-end; gap: 4px; }
  .small { font-size: 12px; }
  .dlg-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.45); display: grid; place-items: center; z-index: 50; }
  .dlg { width: min(680px, 92vw); background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 16px; box-shadow: 0 12px 36px rgba(0, 0, 0, 0.35); display: flex; flex-direction: column; }
</style>
