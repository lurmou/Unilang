<script lang="ts">
  import { api } from '../lib/api';
  import { app, go, submit, toast } from '../lib/app.svelte';
  import StatusPill from '../lib/StatusPill.svelte';
  import WordDiff from '../lib/WordDiff.svelte';
  import { ORIGIN, UNIT_STATE, when, type Compare, type Diff, type Finding, type Unit, type UnitDetail, type UnitState } from '../lib/types';

  let { modId }: { modId?: number } = $props();

  // ── mod 列表 ──
  let modQuery = $state('');
  const mods = $derived(
    (app.overview?.mods ?? []).filter((m) => !modQuery.trim() || m.name.toLowerCase().includes(modQuery.trim().toLowerCase())),
  );
  const mod = $derived(app.overview?.mods.find((m) => m.id === modId));

  // ── 筛选 ──
  const ACTIVE: UnitState[] = ['untranslated', 'draft', 'translated', 'reviewed', 'final', 'needs_review'];
  type FilterKey = 'all' | UnitState | 'doubt';
  let filter = $state<FilterKey>('all');
  let query = $state('');
  let debounced = $state('');
  // 三路对照：和 mod 自带译文（基线）比。
  let diffFilter = $state<Diff | null>(null);
  let lintOnly = $state(false);
  let strict = $state(false);
  let compare = $state<Compare | null>(null);
  let panel = $state<null | 'working' | 'deliver' | 'changelog'>(null);
  $effect(() => {
    const id = modId;
    void app.version;
    const s = strict;
    compare = null;
    if (!id) return;
    api.get<Compare>(`/api/mods/${id}/compare?strict=${s}`).then((c) => { if (modId === id) compare = c; }).catch(() => {});
  });
  let qTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const q = query;
    clearTimeout(qTimer);
    qTimer = setTimeout(() => (debounced = q), 250);
  });

  const filters = $derived.by(() => {
    const c = mod?.counts;
    const n = (s: UnitState) => (c ? (c as unknown as Record<string, number>)[s === 'final' ? 'final_' : s] : 0);
    const all = c ? ACTIVE.reduce((a, s) => a + n(s), 0) : 0;
    const list: { key: FilterKey; label: string; count: number }[] = [
      { key: 'all', label: '全部', count: all },
      { key: 'needs_review', label: '需复核', count: n('needs_review') },
      { key: 'untranslated', label: '未翻译', count: n('untranslated') },
      { key: 'draft', label: '草稿', count: n('draft') },
      { key: 'doubt', label: '有疑问', count: mod?.doubt ?? 0 },
      { key: 'translated', label: '已翻译', count: n('translated') },
      { key: 'reviewed', label: '已校对', count: n('reviewed') },
      { key: 'final', label: '定稿', count: n('final') },
    ];
    if (c?.obsolete) list.push({ key: 'obsolete', label: '已废弃', count: c.obsolete });
    return list;
  });

  // ── 条目列表（分批加载 + 只渲染可见行）──
  const PAGE = 200;
  const ROW = 36;
  let items = $state<Unit[]>([]);
  let total = $state(0);
  let loading = $state(false);
  let selected = $state(0);
  let listEl = $state<HTMLDivElement | null>(null);
  let scrollTop = $state(0);
  let viewH = $state(600);
  let gen = 0;

  function params(offset: number) {
    const p = new URLSearchParams({ offset: String(offset), limit: String(PAGE) });
    if (filter === 'doubt') {
      p.set('doubt', 'true');
      p.set('state', ACTIVE.join(','));
    } else p.set('state', filter === 'all' ? ACTIVE.join(',') : filter);
    if (debounced.trim()) p.set('q', debounced.trim());
    if (diffFilter) p.set('diff', diffFilter);
    if (lintOnly) p.set('lint', 'true');
    if (strict) p.set('strict', 'true');
    return p;
  }

  async function load(reset: boolean) {
    if (!modId) return;
    const my = reset ? ++gen : gen;
    if (!reset && (loading || items.length >= total)) return;
    loading = true;
    try {
      const r = await api.get<{ total: number; items: Unit[] }>(`/api/mods/${modId}/units?${params(reset ? 0 : items.length)}`);
      if (my !== gen) return;
      total = r.total;
      items = reset ? r.items : [...items, ...r.items];
    } catch (e) {
      toast((e as Error).message);
    } finally {
      if (my === gen) loading = false;
    }
  }

  // 切换 mod / 筛选 / 搜索：从头加载。
  $effect(() => {
    void modId;
    void filter;
    void debounced;
    void diffFilter;
    void lintOnly;
    void strict;
    selected = 0;
    if (listEl) listEl.scrollTop = 0;
    load(true);
  });

  // 服务端数据变了（任务完成或别处编辑）：保留当前选中，静默刷新已加载部分。
  let seenVersion = app.version;
  $effect(() => {
    const v = app.version;
    if (v === seenVersion) return;
    seenVersion = v;
    if (app.changedMod !== null && app.changedMod !== modId) return;
    const keep = items[selected]?.id;
    const count = Math.max(items.length, PAGE);
    api
      .get<{ total: number; items: Unit[] }>(`/api/mods/${modId}/units?${params(0)}`.replace(`limit=${PAGE}`, `limit=${Math.min(count, 500)}`))
      .then((r) => {
        total = r.total;
        items = r.items;
        const i = items.findIndex((u) => u.id === keep);
        if (i >= 0) selected = i;
      })
      .catch(() => {});
  });

  const first = $derived(Math.max(0, Math.floor(scrollTop / ROW) - 8));
  const last = $derived(Math.min(items.length, Math.ceil((scrollTop + viewH) / ROW) + 8));
  const visible = $derived(items.slice(first, last));

  function onScroll() {
    if (!listEl) return;
    scrollTop = listEl.scrollTop;
    if (scrollTop + viewH > items.length * ROW - ROW * 20) load(false);
  }

  function ensureVisible(i: number) {
    if (!listEl) return;
    const top = i * ROW;
    if (top < listEl.scrollTop) listEl.scrollTop = top;
    else if (top + ROW > listEl.scrollTop + viewH) listEl.scrollTop = top + ROW - viewH;
  }

  function select(i: number) {
    if (i < 0 || i >= items.length) return;
    selected = i;
    ensureVisible(i);
    if (i > items.length - 20) load(false);
  }

  // ── 详情 ──
  const unit = $derived(items[selected]);
  let detail = $state<UnitDetail | null>(null);
  let draft = $state('');
  let qa = $state<Finding[]>([]);
  let saving = $state(false);
  let textEl = $state<HTMLTextAreaElement | null>(null);

  $effect(() => {
    const u = unit;
    detail = null;
    qa = [];
    draft = u?.text ?? '';
    if (!u) return;
    const id = u.id;
    api
      .get<UnitDetail>(`/api/units/${id}`)
      .then((d) => {
        if (unit?.id !== id) return;
        detail = d;
        qa = d.qa;
      })
      .catch((e) => toast((e as Error).message));
  });

  // 边打字边检查（不保存）。
  let cTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const text = draft;
    const u = unit;
    clearTimeout(cTimer);
    if (!u || !text.trim() || text === u.text) return;
    cTimer = setTimeout(() => {
      api.post<{ qa: Finding[] }>(`/api/units/${u.id}/check`, { text }).then((r) => {
        if (unit?.id === u.id && draft === text) qa = r.qa;
      });
    }, 400);
  });

  const dirty = $derived(!!unit && draft !== (unit.text ?? ''));
  const canReview = $derived(!!unit && (unit.state === 'draft' || unit.state === 'translated' || dirty));

  function replace(u: Unit) {
    const i = items.findIndex((x) => x.id === u.id);
    if (i >= 0) items[i] = u;
  }

  async function save(next: boolean): Promise<boolean> {
    if (!unit || saving) return false;
    if (!draft.trim()) {
      toast('译文不能为空');
      return false;
    }
    saving = true;
    try {
      if (dirty) {
        const r = await api.put<{ unit: Unit; qa: Finding[] }>(`/api/units/${unit.id}`, { text: draft });
        replace(r.unit);
        if (r.qa.some((f) => f.severity === 'error')) {
          qa = r.qa;
          toast('已保存，但还有问题：' + r.qa[0].detail);
          return true;
        }
      }
      if (next) select(selected + 1);
      return true;
    } catch (e) {
      toast((e as Error).message);
      return false;
    } finally {
      saving = false;
    }
  }

  async function review() {
    if (!unit) return;
    if (dirty && !(await save(false))) return;
    try {
      const r = await api.post<{ unit: Unit }>(`/api/units/${unit.id}/review`);
      replace(r.unit);
      select(selected + 1);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function finalize() {
    if (!unit) return;
    try {
      replace((await api.post<{ unit: Unit }>(`/api/units/${unit.id}/finalize`)).unit);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function toggleDoubt() {
    if (!unit) return;
    try {
      replace((await api.post<{ unit: Unit }>(`/api/units/${unit.id}/doubt`, { on: !unit.doubt })).unit);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function adoptBaseline() {
    if (!unit?.baseline) return;
    try {
      const r = await api.post<{ unit: Unit; qa: Finding[] }>(`/api/units/${unit.id}/adopt-baseline`);
      replace(r.unit);
      draft = r.unit.text ?? '';
      qa = r.qa;
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function syncSiblings() {
    if (!unit || !detail || !draft.trim()) return;
    const n = detail.siblings.filter((s) => s.text !== draft).length;
    if (!n || !confirm(`把这条译文同步到另外 ${n} 条英文相同的条目？`)) return;
    if (dirty && !(await save(false))) return;
    try {
      const r = await api.post<{ updated: number }>(`/api/units/${unit.id}/sync-siblings`, { text: draft });
      toast(`已同步 ${r.updated} 条`);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  // ── 工作副本、交稿、改动说明 ──
  let workPath = $state<Record<number, string>>({});
  function setWorking(resource: number, path: string | null) {
    submit({ kind: 'set_working', mod_id: modId, resource_id: resource, path });
    panel = null;
  }
  let dInPlace = $state(false);
  let dKeepNl = $state(false);
  let dRecord = $state(true);
  let dNote = $state('');
  function deliver() {
    if (dInPlace && !confirm('直接覆盖工作副本？原文件会先备份。')) return;
    submit({ kind: 'deliver', mod_id: modId, in_place: dInPlace, keep_newlines: dKeepNl, record: dRecord, note: dNote || null });
    panel = null;
  }
  let clSince = $state(false);
  let clText = $state('');
  let clErr = $state('');
  async function loadChangelog() {
    clErr = '';
    clText = '';
    try {
      clText = (await api.get<{ markdown: string }>(`/api/mods/${modId}/changelog?since_delivery=${clSince}&strict=${strict}`)).markdown;
    } catch (e) {
      clErr = (e as Error).message;
    }
  }
  $effect(() => {
    if (panel === 'changelog') {
      void clSince;
      loadChangelog();
    }
  });
  async function copyChangelog() {
    await navigator.clipboard.writeText(clText).then(() => toast('已复制'), () => toast('复制失败，请手动选中复制'));
  }

  function useTm(t: string) {
    draft = t;
    textEl?.focus();
  }

  function onKey(e: KeyboardEvent) {
    if (app.route.page !== 'mod' || !unit) return;
    const inText = (e.target as HTMLElement)?.tagName === 'TEXTAREA' || (e.target as HTMLElement)?.tagName === 'INPUT';
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && e.shiftKey) {
      e.preventDefault();
      review();
    } else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      save(true);
    } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && (!inText || e.altKey)) {
      e.preventDefault();
      select(selected + (e.key === 'ArrowDown' ? 1 : -1));
    } else if (e.key === 'Enter' && !inText) {
      e.preventDefault();
      textEl?.focus();
    }
  }

  const COLOR: Record<UnitState, string> = {
    untranslated: 'var(--border)', draft: 'var(--info)', translated: 'var(--accent)', reviewed: 'var(--ok)',
    final: 'var(--ok)', needs_review: 'var(--warn)', obsolete: 'var(--muted)',
  };
  const HIST: Record<string, string> = {
    unit_added: '新增条目', source_changed: '原文变化', source_removed: '原文删除', source_restored: '原文恢复',
    import: '导入译文', import_external: '采用其他包的译文', tm_fill: '翻译记忆填充', mt_fill: '机翻',
    llm_fill: '大模型', human_edit: '人工修改', review: '校对通过', finalize: '定稿', mark_doubt: '标疑问', clear_doubt: '取消疑问',
  };
</script>

<svelte:window onkeydown={onKey} />

<div class="ed">
  <aside class="mods">
    <div class="pad"><input class="input" bind:value={modQuery} placeholder="搜索 mod…" aria-label="搜索 mod" /></div>
    {#each mods as m (m.id)}
      <a class="m" href={'#/mod/' + m.id} aria-current={m.id === modId ? 'true' : undefined}>
        <div class="row"><span class="grow name">{m.name}</span><StatusPill status={m.status} /></div>
        <div class="bar"><i style="width:{m.percent}%"></i></div>
        <div class="muted small">
          {m.game_id}{m.counts.needs_review ? ` · 需复核 ${m.counts.needs_review}` : ''}{m.counts.draft ? ` · 草稿 ${m.counts.draft}` : ''}{m.doubt ? ` · 有疑问 ${m.doubt}` : ''}
        </div>
      </a>
    {:else}
      <div class="empty small">没有 mod</div>
    {/each}
  </aside>

  {#if !modId || !mod}
    <div class="empty grow">{app.overview ? '在左边选一个 mod 开始审校。' : '加载中…'}</div>
  {:else}
    <section class="list">
      <div class="filters">
        {#each filters as f}
          {#if f.key === 'all' || f.count > 0}
            <button class="chip" aria-pressed={filter === f.key} onclick={() => (filter = f.key)}>{f.label} {f.count}</button>
          {/if}
        {/each}
        <input class="input search" bind:value={query} placeholder="搜原文 / 译文 / key" aria-label="搜索条目" />
        <span class="grow"></span>
        {#if mod.counts.untranslated + mod.counts.needs_review > 0}
          <button class="btn sm" onclick={() => submit({ kind: 'translate', mod_id: mod.id })}>机翻剩余</button>
        {/if}
        <button class="btn sm" aria-pressed={panel === 'working'} onclick={() => (panel = panel === 'working' ? null : 'working')} title="译文从哪个文件读写">工作副本</button>
        <button class="btn sm" aria-pressed={panel === 'deliver'} onclick={() => (panel = panel === 'deliver' ? null : 'deliver')} title="按英文文件的结构导出，交给原作者">导出给作者</button>
        <button class="btn sm" aria-pressed={panel === 'changelog'} onclick={() => (panel = panel === 'changelog' ? null : 'changelog')}>改动说明</button>
      </div>
      {#if compare && (compare.with_baseline > 0 || compare.lint > 0)}
        <div class="filters cmp">
          <span class="muted small">对照自带译文：</span>
          {#each [{ k: 'modified', l: '已修订', n: compare.modified }, { k: 'no_baseline', l: '新增', n: compare.no_baseline }, { k: 'baseline_only', l: '我这边缺', n: compare.baseline_only }] as d}
            {#if d.n > 0}
              <button class="chip" aria-pressed={diffFilter === d.k} onclick={() => (diffFilter = diffFilter === d.k ? null : (d.k as Diff))}>{d.l} {d.n}</button>
            {/if}
          {/each}
          <span class="muted small">一致 {compare.same}</span>
          {#if compare.lint > 0}<button class="chip warn" aria-pressed={lintOnly} onclick={() => (lintOnly = !lintOnly)}>有告警 {compare.lint}</button>{/if}
          <label class="row small"><input type="checkbox" checked={!strict} onchange={(e) => (strict = !(e.currentTarget as HTMLInputElement).checked)} /> 忽略标点和空白差异</label>
          {#if compare.last_delivery}<span class="muted small grow right">上次交稿 {when(compare.last_delivery.at)}</span>{/if}
        </div>
      {/if}
      {#if panel === 'working' && compare}
        <div class="panel">
          <p class="muted small">设置后，译文从工作副本读写；mod 目录里自带的译文只作对照。文件不存在时会从自带译文复制一份。</p>
          {#each compare.resources as r}
            <div class="row wrap">
              <span class="mono grow">{r.source}</span>
              <span class="muted small">{r.working_path ?? '未设置（用 ' + r.target + '）'}</span>
            </div>
            <div class="row">
              <input class="input grow" placeholder="工作副本完整路径，例如 D:\汉化\Baroverhaul\SimplifiedChinese.xml" bind:value={workPath[r.id]} aria-label="工作副本路径" />
              <button class="btn sm pri" disabled={!workPath[r.id]?.trim()} onclick={() => setWorking(r.id, workPath[r.id].trim().replace(/^"+|"+$/g, ''))}>设置</button>
              {#if r.working_path}<button class="btn sm" onclick={() => setWorking(r.id, null)}>取消</button>{/if}
            </div>
          {/each}
        </div>
      {:else if panel === 'deliver'}
        <div class="panel">
          <p class="muted small">以 mod 的英文文件为底稿逐条换成译文：注释、&lt;Override&gt;、顺序都和英文一致；英文里删掉的条目不会出现；没译的保留英文。</p>
          <label class="row small"><input type="checkbox" bind:checked={dInPlace} /> 直接覆盖工作副本（先备份）；不勾则写到数据目录的 exports 文件夹</label>
          <label class="row small"><input type="checkbox" checked={!dKeepNl} onchange={(e) => (dKeepNl = !(e.currentTarget as HTMLInputElement).checked)} /> 真换行写成 \n</label>
          <label class="row small"><input type="checkbox" bind:checked={dRecord} /> 记一次交稿（以后可以对照这一次生成改动说明）</label>
          <div class="row"><input class="input grow" bind:value={dNote} placeholder="备注（可选），例如 v1.4.27 校对" aria-label="交稿备注" /><button class="btn sm pri" onclick={deliver}>导出</button></div>
        </div>
      {:else if panel === 'changelog'}
        <div class="panel">
          <div class="row">
            <label class="row small"><input type="radio" name="cl" checked={!clSince} onchange={() => (clSince = false)} /> 对照自带译文</label>
            <label class="row small"><input type="radio" name="cl" checked={clSince} onchange={() => (clSince = true)} /> 对照上次交稿</label>
            <span class="grow"></span>
            <button class="btn sm pri" disabled={!clText} onclick={copyChangelog}>复制 Markdown</button>
          </div>
          {#if clErr}<div class="error small">{clErr}</div>{:else}<textarea class="input cl" readonly value={clText || '生成中…'}></textarea>{/if}
        </div>
      {/if}
      <div class="head row muted small"><span class="k">key</span><span class="grow">原文</span><span class="grow">译文</span><span>{total} 条</span></div>
      <div class="rows" bind:this={listEl} bind:clientHeight={viewH} onscroll={onScroll} role="listbox" aria-label="条目" tabindex="-1">
        <div style="height:{items.length * ROW}px; position:relative">
          {#each visible as u, j (u.id)}
            {@const i = first + j}
            <div
              class="r"
              role="option"
              aria-selected={i === selected}
              tabindex="-1"
              style="top:{i * ROW}px"
              onclick={() => select(i)}
              onkeydown={() => {}}
              title={u.source}
            >
              <i class="st" style="background:{COLOR[u.state]}" title={UNIT_STATE[u.state]}></i>
              <span class="k mono">{u.key}</span>
              <span class="grow cell">{u.source}</span>
              <span class="grow cell" class:none={!u.text}>{u.text ?? '（未翻译）'}</span>
              {#if u.diff === 'modified'}<span class="flag mod" title="和自带译文不同">改</span>{:else if u.diff === 'no_baseline'}<span class="flag new" title="自带译文里没有">新</span>{:else if u.diff === 'baseline_only'}<span class="flag" title="自带译文有，我这边没有">缺</span>{/if}
              {#if u.lint}<span class="flag" title="有告警">!</span>{/if}
              {#if u.doubt}<span class="flag" title="有疑问">?</span>{/if}
              {#if u.locked}<span class="flag lock" title="人工改过，机器不会覆盖">人</span>{/if}
            </div>
          {/each}
        </div>
        {#if !loading && items.length === 0}<div class="empty">没有符合条件的条目。</div>{/if}
      </div>
    </section>

    <section class="detail">
      {#if unit}
        <div class="box">
          <h4>原文 <span class="mono">{unit.key}</span></h4>
          <div class="src">{unit.source}</div>
          {#if detail?.source_change}
            <div class="chg small"><span class="warn">英文改过：</span><WordDiff old={detail.source_change.old} now={detail.source_change.new} /></div>
          {/if}
          <div class="muted small">{unit.resource}</div>
        </div>
        {#if unit.baseline !== null}
          <div class="box">
            <h4>自带译文（只读）{#if unit.diff === 'same'}<span class="muted">· 和我的一致</span>{/if}</h4>
            <div class="src">{unit.baseline}</div>
            {#if unit.text !== unit.baseline}
              {#if unit.text}<div class="chg small muted">我的改动：<WordDiff old={unit.baseline} now={draft} /></div>{/if}
              <div class="row acts"><button class="btn sm" onclick={adoptBaseline}>采用自带版</button></div>
            {/if}
          </div>
        {/if}
        <div class="box">
          <h4>
            译文
            <span class="pill st-{unit.state}">{UNIT_STATE[unit.state]}</span>
            {#if unit.origin}<span class="muted">· {ORIGIN[unit.origin] ?? unit.origin}</span>{/if}
            {#if unit.locked}<span class="muted">· 人工锁定</span>{/if}
          </h4>
          <textarea class="input" bind:this={textEl} bind:value={draft} placeholder="输入译文" aria-label="译文" disabled={unit.state === 'obsolete'}></textarea>
          {#if qa.length}
            <ul class="qa">
              {#each qa as f}<li class={f.severity}>{f.detail || f.kind}</li>{/each}
            </ul>
          {:else if draft.trim()}
            <div class="muted small ok">✓ 占位符与术语检查通过</div>
          {/if}
          <div class="row acts">
            <button class="btn pri" onclick={() => save(true)} disabled={saving || !dirty}>保存并下一条 <span class="kbd">Ctrl+↵</span></button>
            <button class="btn" onclick={review} disabled={!canReview}>校对通过 <span class="kbd">Ctrl+Shift+↵</span></button>
            {#if unit.state === 'reviewed'}<button class="btn" onclick={finalize}>定稿</button>{/if}
            <button class="btn" onclick={toggleDoubt} aria-pressed={unit.doubt}>{unit.doubt ? '取消疑问' : '标疑问'}</button>
          </div>
          <div class="muted small">↑↓ 换条（在输入框里用 Alt+↑↓）· Enter 开始编辑</div>
        </div>
        {#if detail}
          <div class="box">
            <h4>翻译记忆</h4>
            {#each detail.tm as t}
              <button class="tm" onclick={() => useTm(t.target)} title="点击采用">
                <span class="score" class:low={t.score < 85}>{t.score}%</span>
                <span class="grow"><span class="muted">{t.source}</span><br /><b>{t.target}</b> <span class="muted small">· {t.quality} · {t.mod ?? t.game}</span></span>
              </button>
            {:else}<div class="muted small">没有相近的已有译文</div>{/each}
          </div>
          {#if detail.siblings.length}
            <div class="box">
              <h4>英文相同的其他条目 <span class="grow"></span><button class="btn sm" onclick={syncSiblings} disabled={!draft.trim()}>同步到全部</button></h4>
              {#each detail.siblings as s}
                <div class="small"><span class="mono muted">{s.key}</span>{#if s.mod_id !== detail.mod_id}<span class="muted"> · {s.mod}</span>{/if}<br /><span class:none={!s.text} class:diffx={s.text !== draft}>{s.text ?? '（未翻译）'}</span></div>
              {/each}
            </div>
          {/if}
          <div class="box">
            <h4>术语</h4>
            {#each detail.terms as t}
              <div><b>{t.source}</b> → {t.target}{#if t.forbidden.length}<span class="muted">（不要译成：{t.forbidden.join('、')}）</span>{/if}</div>
            {:else}<div class="muted small">这条原文里没有术语。<a href="#/terms">添加术语</a></div>{/each}
          </div>
          <div class="box">
            <h4>历史</h4>
            {#each detail.history as h}
              <div class="small"><span class="muted">{when(h.at)}</span> {HIST[h.kind] ?? h.kind} <span class="muted">· {h.actor}</span>{#if h.new && h.kind !== 'unit_added'}<div class="muted hist">{h.new}</div>{/if}</div>
            {/each}
          </div>
        {/if}
      {:else}
        <div class="empty">选择一条</div>
      {/if}
    </section>
  {/if}
</div>

<style>
  .ed { height: 100%; display: grid; grid-template-columns: 240px minmax(0, 1fr) 380px; min-height: 0; }
  .mods { border-right: 1px solid var(--border); overflow: auto; background: var(--panel); }
  .pad { padding: 8px; }
  .m { display: block; padding: 9px 12px; border-bottom: 1px solid var(--border); color: inherit; text-decoration: none; }
  .m:hover { background: var(--panel2); }
  .m[aria-current='true'] { background: var(--accent-bg); }
  .name { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .m .bar { margin: 5px 0 3px; }
  .small { font-size: 12px; }
  .list { display: flex; flex-direction: column; min-width: 0; min-height: 0; border-right: 1px solid var(--border); background: var(--panel); }
  .filters { padding: 8px 10px; border-bottom: 1px solid var(--border); display: flex; gap: 6px; flex-wrap: wrap; align-items: center; }
  .search { width: 200px; }
  .head { padding: 4px 10px 4px 18px; border-bottom: 1px solid var(--border); gap: 10px; }
  .k { width: 24%; flex: none; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--muted); }
  .rows { flex: 1; overflow: auto; position: relative; outline: none; }
  .r { position: absolute; left: 0; right: 0; height: var(--row-h); display: flex; gap: 10px; align-items: center; padding: 0 10px 0 0; border-bottom: 1px solid var(--border); cursor: pointer; }
  .r:hover { background: var(--panel2); }
  .r[aria-selected='true'] { background: var(--accent-bg); }
  .st { width: 4px; align-self: stretch; flex: none; }
  .cell { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .none { color: var(--muted); font-style: italic; }
  .flag { flex: none; font-size: 11px; padding: 0 5px; border-radius: 4px; background: var(--danger-bg); color: var(--danger); }
  .flag.lock { background: var(--panel2); color: var(--muted); }
  .flag.mod { background: var(--info-bg); color: var(--info); }
  .flag.new { background: var(--ok-bg); color: var(--ok); }
  .cmp { padding-top: 4px; }
  .chip.warn[aria-pressed='true'] { border-color: var(--warn); color: var(--warn); background: var(--warn-bg); }
  .right { text-align: right; }
  .wrap { flex-wrap: wrap; }
  .panel { padding: 10px; border-bottom: 1px solid var(--border); background: var(--panel2); display: flex; flex-direction: column; gap: 6px; }
  .panel p { margin: 0; }
  .cl { min-height: 220px; font-family: ui-monospace, Consolas, monospace; font-size: 12px; }
  .chg { margin-top: 6px; }
  .warn { color: var(--warn); }
  .diffx { color: var(--warn); }
  .btn[aria-pressed='true'] { border-color: var(--accent); color: var(--accent); }
  .detail { overflow: auto; padding: 12px; display: flex; flex-direction: column; gap: 10px; background: var(--bg); }
  .src { white-space: pre-wrap; word-break: break-word; font-size: 14px; }
  .acts { flex-wrap: wrap; margin: 8px 0 4px; }
  .qa { margin: 6px 0 0; padding-left: 18px; }
  .qa .error { color: var(--danger); }
  .qa .warning { color: var(--warn); }
  .qa .info { color: var(--muted); }
  .ok { color: var(--ok); margin-top: 4px; }
  .tm { display: flex; gap: 8px; width: 100%; text-align: left; background: none; border: 0; border-top: 1px dashed var(--border); padding: 6px 0; cursor: pointer; }
  .tm:first-of-type { border-top: 0; }
  .tm:hover b { color: var(--accent); }
  .score { min-width: 40px; text-align: right; font-weight: 700; color: var(--ok); }
  .score.low { color: var(--warn); }
  .hist { margin-left: 4px; white-space: pre-wrap; word-break: break-word; }
  .st-untranslated { background: var(--panel2); color: var(--muted); }
  .st-draft { background: var(--info-bg); color: var(--info); }
  .st-translated { background: var(--accent-bg); color: var(--accent); }
  .st-reviewed, .st-final { background: var(--ok-bg); color: var(--ok); }
  .st-needs_review { background: var(--warn-bg); color: var(--warn); }
  .st-obsolete { background: var(--panel2); color: var(--muted); }
  a { color: var(--accent); }
</style>
