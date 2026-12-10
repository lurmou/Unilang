<script lang="ts">
  import { api } from '../lib/api';
  import { app, toast, workspaceMods } from '../lib/app.svelte';
  import { t, tr } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import type { Term } from '../lib/types';

  const scopes = $derived([
    { value: 'global', label: t('terms.scopeGlobal') },
    ...(app.overview?.games ?? [])
      .filter((g) => app.activeGame === 'all' || g.id.toLowerCase() === app.activeGame)
      .map((g) => ({ value: 'game:' + g.id, label: t('terms.scopeGame', { name: g.name }) })),
    ...workspaceMods().map((m) => ({ value: 'mod:' + m.id, label: t('terms.scopeMod', { name: m.name }) })),
  ]);
  let scope = $state(app.activeGame !== 'all' ? 'game:' + app.activeGame : 'global');
  let lastSyncedGame = app.activeGame;
  $effect(() => {
    const g = app.activeGame;
    if (g !== lastSyncedGame) {
      lastSyncedGame = g;
      scope = g !== 'all' ? 'game:' + g : 'global';
    }
  });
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
  async function approve(tItem: Term) {
    if (!tItem.target.trim()) {
      edit(tItem);
      toast(t('terms.fillTargetFirst'));
      return;
    }
    await api.post(`/api/terms/${tItem.id}/approve`).catch((e) => toast((e as Error).message));
    load();
  }
  async function del(tItem: Term) {
    if (!confirm(t('terms.delConfirm', { src: tItem.source }))) return;
    await api.del(`/api/terms/${tItem.id}`).catch((e) => toast((e as Error).message));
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
      toast(t('terms.gbkDetected'));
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
      toast(t('terms.importDone', { imported: r.imported }) + (r.skipped ? t('terms.importSkipped', { skipped: r.skipped }) : ''));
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
      toast(t('terms.exportDone', { n: r.count }));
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
      toast(t('terms.needModFirst'));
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
      aiInfo = tr(
        `纯本地统计到 ${r.terms.length} 条高频重复短语（零 Token；已有译文的已自动勾选，其余填上译文后勾选入库）`,
        `Found ${r.terms.length} frequent repeated phrases locally (zero tokens; pre-checked those with translations)`,
      );
      if (!r.terms.length) toast(tr('未发现重复出现 2 次以上的新短语', 'No new phrases repeated 2+ times found'));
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
      aiInfo = tr(
        `由 ${r.engine_id}${r.model ? ` · ${r.model}` : ''} 提取 ${r.terms.length} 条${r.prompt_tokens + r.completion_tokens > 0 ? `（消耗 ${r.prompt_tokens + r.completion_tokens} tokens）` : ''}`,
        `Extracted ${r.terms.length} terms via ${r.engine_id}${r.model ? ` · ${r.model}` : ''}${r.prompt_tokens + r.completion_tokens > 0 ? ` (${r.prompt_tokens + r.completion_tokens} tokens)` : ''}`,
      );
      if (!r.terms.length) toast(tr('未发现新的候选术语（可能均已入库）', 'No new candidate terms found'));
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
      toast(t('terms.batchSaved', { n: picked.length }));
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
  <h2>{t('terms.title')}<span class="q" title={t('terms.help')}>?</span></h2>
  <div class="row bar">
    <select class="input" style="max-width:320px" bind:value={scope} aria-label={t('terms.scopeLabel')}>
      {#each scopes as s}<option value={s.value}>{s.label}</option>{/each}
    </select>
    <input class="input" style="max-width:240px" bind:value={filter} placeholder={t('common.filter')} aria-label={t('terms.filterLabel')} />
    <label class="row small"><input type="checkbox" bind:checked={onlyCandidates} /> {t('terms.onlyCandidates')}</label>
    <span class="grow"></span>
    <button class="ib box" onclick={openAiExtract} title={t('terms.extractTitle')} aria-label={t('terms.extractLabel')}><Icon name="sparkles" size={14} /></button>
    <button class="ib box" onclick={() => (importDlg = true)} title={t('terms.importTitle')} aria-label={t('terms.importLabel')}><Icon name="download" size={14} /></button>
    <button class="ib box" onclick={exportCsv} title={t('terms.exportTitle')} aria-label={t('terms.exportLabel')}><Icon name="upload" size={14} /></button>
  </div>

  <form class="box row add" onsubmit={(e) => { e.preventDefault(); add(); }}>
    <input class="input" bind:value={src} placeholder={t('terms.srcPlaceholder')} aria-label={t('common.source')} />
    <input class="input" bind:value={tgt} placeholder={t('terms.tgtPlaceholder')} aria-label={t('common.target')} />
    <input class="input" bind:value={forbid} placeholder={t('terms.forbidPlaceholder')} aria-label={t('terms.forbidLabel')} />
    <input class="input" bind:value={note} placeholder={t('terms.notePlaceholder')} aria-label={t('common.note')} />
    <button class="ib pri" type="submit" disabled={!src.trim() || !tgt.trim()} title={t('terms.saveTitle')} aria-label={t('common.save')}><Icon name="plus" size={15} /></button>
  </form>

  <table class="grid">
    <thead><tr><th>{t('common.source')}</th><th>{t('common.target')}</th><th>{t('terms.colForbidden')}</th><th>{t('common.note')}</th><th></th></tr></thead>
    <tbody>
      {#each visibleTerms as item (item.id)}
        <tr class:cand={!item.approved}>
          <td><b>{item.source}</b>{#if !item.approved}<span class="pill">{t('terms.candidate')}</span>{/if}</td>
          <td>{item.target || '—'}</td>
          <td class="muted">{item.forbidden.join(', ')}</td>
          <td class="muted small">{item.note ?? ''}</td>
          <td class="row acts">
            {#if !item.approved}<button class="ib sm pri" onclick={() => approve(item)} title={t('terms.approveTitle')} aria-label={t('common.confirm')}><Icon name="check" size={13} /></button>{/if}
            <button class="ib sm" onclick={() => edit(item)} title={t('terms.editTitle')} aria-label={t('common.edit')}><Icon name="pencil" size={13} /></button>
            <button class="ib sm danger" onclick={() => del(item)} title={t('terms.delTitle')} aria-label={t('common.delete')}><Icon name="trash" size={13} /></button>
          </td>
        </tr>
      {:else}
        <tr><td colspan="5" class="empty">{t('terms.empty')}</td></tr>
      {/each}
    </tbody>
  </table>
  {#if shown.length > visibleTerms.length}
    <div class="row" style="justify-content:center;gap:8px;margin-top:10px">
      <span class="muted small">{t('terms.shownCount', { shown: visibleTerms.length, total: shown.length })}</span>
      <button class="btn sm" onclick={() => (renderLimit += 300)}>{t('terms.loadMore')}</button>
      <button class="btn sm" onclick={() => (renderLimit = shown.length)}>{t('terms.showAll')}</button>
    </div>
  {/if}
</div>

{#if importDlg}
  <div class="dlg-wrap" role="presentation" onclick={() => (importDlg = false)}>
    <div class="dlg" role="dialog" aria-label={t('terms.importLabel')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">{t('terms.importDlgTitle', { scope: scopes.find((x) => x.value === scope)?.label ?? scope })}</b>
        <button class="btn sm" onclick={() => (importDlg = false)}>{t('common.close')}</button>
      </div>
      <div class="row" style="margin-bottom:8px;gap:8px">
        <input type="file" accept=".csv,.tsv,.json,.txt" onchange={onImportFile} />
        <label class="row small"><input type="checkbox" bind:checked={importOverwrite} /> {t('terms.overwriteSame')}</label>
      </div>
      <textarea class="input mono small" rows="8" bind:value={importText} placeholder={t('terms.importPlaceholder')}></textarea>
      <div class="row" style="justify-content:flex-end;gap:8px;margin-top:10px">
        <button class="btn sm" onclick={() => (importDlg = false)}>{t('common.cancel')}</button>
        <button class="btn sm pri" disabled={!importText.trim() || importing} onclick={runImport}>{importing ? t('terms.importing') : t('terms.startImport')}</button>
      </div>
    </div>
  </div>
{/if}

{#if aiDlg}
  <div class="dlg-wrap" role="presentation" onclick={() => (aiDlg = false)}>
    <div class="dlg" role="dialog" aria-label={t('terms.aiDlgTitle')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">{t('terms.aiDlgTitle')}</b>
        <button class="btn sm" onclick={() => (aiDlg = false)}>{t('common.close')}</button>
      </div>
      <div class="row" style="gap:8px;margin-bottom:10px;flex-wrap:wrap">
        <select class="input grow" bind:value={aiModId}>
          {#each app.overview?.mods ?? [] as m}
            <option value={m.id}>{m.game_id} / {m.name}</option>
          {/each}
        </select>
        <button class="btn sm" disabled={aiLoading} onclick={runFreqExtract} title={t('terms.freqTitle')}>{aiLoading ? t('terms.freqBusy') : t('terms.freqBtn')}</button>
        <button class="btn sm pri" disabled={aiLoading} onclick={runAiExtract}>{aiLoading ? t('terms.aiBusy') : t('terms.aiBtn')}</button>
      </div>
      {#if aiInfo}<div class="muted small" style="margin-bottom:8px">{aiInfo}</div>{/if}
      {#if aiCands.length > 0}
        <div class="col" style="gap:6px;max-height:46vh;overflow:auto;margin-bottom:10px">
          {#each aiCands as c}
            <div class="row" style="gap:6px;align-items:center">
              <input type="checkbox" bind:checked={c.checked} />
              <input class="input small" style="width:32%" bind:value={c.source} placeholder={t('common.source')} />
              <span class="muted">→</span>
              <input class="input small" style="width:30%" bind:value={c.target} placeholder={t('common.target')} />
              <input class="input small grow" bind:value={c.note} placeholder={t('common.note')} />
            </div>
          {/each}
        </div>
        <div class="row" style="justify-content:space-between;align-items:center">
          <span class="muted small">{t('terms.saveToScope', { scope: scopes.find((x) => x.value === scope)?.label ?? scope })}</span>
          <button class="btn sm pri" disabled={aiSaving || !aiCands.some((c) => c.checked)} onclick={saveAiCands}>
            {aiSaving ? t('common.saving') : t('terms.batchSave', { n: aiCands.filter((c) => c.checked).length })}
          </button>
        </div>
      {:else if !aiLoading}
        <div class="muted small">{t('terms.noCands')}</div>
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
