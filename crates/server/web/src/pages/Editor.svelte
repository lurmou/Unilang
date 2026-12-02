<script lang="ts">
  import { untrack } from 'svelte';
  import { api } from '../lib/api';
  import { app, go, submit, toast } from '../lib/app.svelte';
  import StatusPill from '../lib/StatusPill.svelte';
  import WordDiff from '../lib/WordDiff.svelte';
  import SourceText from '../lib/SourceText.svelte';
  import TranslateButton from '../lib/TranslateButton.svelte';
  import VersionsPanel from '../lib/VersionsPanel.svelte';
  import { ORIGIN, UNIT_STATE, when, type Compare, type Diff, type Finding, type Unit, type UnitDetail, type UnitState, type Versions } from '../lib/types';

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
  let panel = $state<null | 'working' | 'deliver' | 'changelog' | 'replace'>(null);
  // 从看板的建议跳过来时带着筛选。
  $effect(() => {
    const f = app.route.filter;
    if (f && (f === 'doubt' || f === 'all' || f in UNIT_STATE)) filter = f as FilterKey;
  });
  // ── 多版本：对照哪个版本、列表多显示哪些版本（按 mod 记在浏览器里）──
  let versions = $state<Versions | null>(null);
  let versionsMod: number | undefined;
  let cmpPick = $state<Record<number, string>>(JSON.parse(localStorage.getItem('unilang.cmp') || '{}'));
  let verColsBy = $state<Record<number, string[]>>(JSON.parse(localStorage.getItem('unilang.vcols') || '{}'));
  $effect(() => localStorage.setItem('unilang.cmp', JSON.stringify(cmpPick)));
  $effect(() => localStorage.setItem('unilang.vcols', JSON.stringify(verColsBy)));
  $effect(() => {
    const id = modId;
    void app.version;
    if (versionsMod !== id) versions = null;
    versionsMod = id;
    if (!id) return;
    api.get<Versions>(`/api/mods/${id}/versions?strict=${untrack(() => strict)}`).then((v) => { if (modId === id) versions = v; }).catch(() => {});
  });
  const verList = $derived(versions?.items ?? []);
  /** 当前对照的版本：记住的那个还在就用它，否则 mod 自带，再否则第一个。 */
  const cmpRef = $derived.by(() => {
    const want = modId ? cmpPick[modId] : undefined;
    if (want && (!versions || verList.some((v) => v.ref === want))) return want;
    return verList.find((v) => v.ref === 'base')?.ref ?? verList[0]?.ref ?? 'base';
  });
  const cmpVer = $derived(verList.find((v) => v.ref === cmpRef));
  const cmpName = $derived(cmpVer?.name ?? 'mod 自带');
  const verCols = $derived(((modId && verColsBy[modId]) || []).filter((r) => r !== cmpRef && verList.some((v) => v.ref === r)));
  function setCmp(r: string) {
    if (modId) cmpPick = { ...cmpPick, [modId]: r };
    diffFilter = null;
  }
  function toggleVerCol(r: string) {
    if (!modId) return;
    const cur = verColsBy[modId] ?? [];
    verColsBy = { ...verColsBy, [modId]: cur.includes(r) ? cur.filter((x) => x !== r) : [...cur, r] };
  }
  // 字符串比较相等时不触发依赖它的重新加载（数组每次都是新的）。
  const verColsKey = $derived(verCols.join(','));
  const verName = (r: string) => verList.find((v) => v.ref === r)?.name ?? r;

  // 换 mod 时才清空；数据刷新时保留旧值直到新值回来，否则对照栏和「自带译文」列会消失再出现，整页闪一下。
  let compareMod: number | undefined;
  $effect(() => {
    const id = modId;
    void app.version;
    const s = strict;
    const c = cmpRef;
    if (compareMod !== id) compare = null;
    compareMod = id;
    if (!id) return;
    api.get<Compare>(`/api/mods/${id}/compare?strict=${s}&cmp=${encodeURIComponent(c)}`).then((r) => { if (modId === id) compare = r; }).catch(() => {});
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
    if (cmpRef !== 'base') p.set('cmp', cmpRef);
    if (verColsKey) p.set('cols', verColsKey);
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
    void cmpRef;
    void verColsKey;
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
    const count = Math.max(items.length, PAGE);
    const my = gen;
    api
      .get<{ total: number; items: Unit[] }>(`/api/mods/${modId}/units?${params(0)}`.replace(`limit=${PAGE}`, `limit=${Math.min(count, 500)}`))
      .then((r) => {
        if (my !== gen) return;
        // 选中项在结果回来时再取：服务端的「已变更」通知常比按钮请求的响应先到，
        // 早取的话会把「已经跳到下一条」又拉回上一条。
        const keep = items[selected]?.id;
        total = r.total;
        // 同一条目保留原对象，只更新内容，避免详情面板重新加载闪一下。
        const old = new Map(items.map((u) => [u.id, u]));
        items = r.items.map((u) => {
          const o = old.get(u.id);
          return o ? Object.assign(o, u) : u;
        });
        const i = items.findIndex((u) => u.id === keep);
        if (i >= 0) selected = i;
        else selected = Math.min(selected, Math.max(items.length - 1, 0));
        // 详情（历史、检查）静默更新，不清空。
        const cur = items[selected];
        if (cur && cur.id === keep)
          api.get<UnitDetail>(`/api/units/${cur.id}`).then((d) => {
            if (unit?.id === cur.id) detail = d;
          }).catch(() => {});
      })
      .catch(() => {});
  });

  // 紧凑模式下选中的那一行展开，就地编辑；后面的行整体下移 EXTRA。
  const EXTRA = 128;
  const extra = () => (compact && items.length ? EXTRA : 0);
  const topOf = (i: number) => i * ROW + (compact && i > selected ? EXTRA : 0);
  const first = $derived(Math.max(0, Math.floor(scrollTop / ROW) - 8));
  const last = $derived(Math.min(items.length, Math.ceil((scrollTop + viewH) / ROW) + 8));
  const visible = $derived(items.slice(first, last));

  function onScroll() {
    if (!listEl) return;
    scrollTop = listEl.scrollTop;
    if (scrollTop + viewH > items.length * ROW + extra() - ROW * 20) load(false);
  }

  function ensureVisible(i: number) {
    if (!listEl) return;
    const top = topOf(i);
    const h = ROW + (compact && i === selected ? EXTRA : 0);
    if (top < listEl.scrollTop) listEl.scrollTop = top;
    else if (top + h > listEl.scrollTop + viewH) listEl.scrollTop = top + h - viewH;
  }

  function select(i: number) {
    if (i < 0 || i >= items.length) return;
    selected = i;
    queueMicrotask(() => ensureVisible(i));
    if (i > items.length - 20) load(false);
  }

  // ── 详情 ──
  const unit = $derived(items[selected]);
  let detail = $state<UnitDetail | null>(null);
  let draft = $state('');
  let qa = $state<Finding[]>([]);
  let saving = $state(false);
  let textEl = $state<HTMLTextAreaElement | null>(null);

  // 同一条目的译文被别处改了（比如机翻任务）：没在编辑就跟着更新输入框。
  let baseText = '';
  $effect(() => {
    const t = unit?.text ?? '';
    untrack(() => {
      if (draft === baseText) draft = t;
      baseText = t;
    });
  });
  // 只在换了条目时重新加载详情；同一条目内容刷新不清空，免得闪。
  const unitId = $derived(unit?.id);
  $effect(() => {
    const id = unitId;
    const u = untrack(() => unit);
    detail = null;
    qa = [];
    draft = u?.text ?? '';
    baseText = draft;
    if (!u || id === undefined) return;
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
  // 最近一次机器生成这条译文的引擎（历史按时间倒序）。
  const filledBy = $derived(detail?.history.find((h) => h.kind === 'llm_fill' || h.kind === 'mt_fill') ?? null);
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
      select(selected + 1);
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
  function setWorking(resource: number, path: string | null) {
    submit({ kind: 'set_working', mod_id: modId, resource_id: resource, path });
  }
  let dInPlace = $state(false);
  let dKeepNl = $state(false);
  let dRecord = $state(true);
  let dNote = $state('');
  let ptPath = $state('');
  // 第三列：mod 自带译文。有自带译文的 mod 默认显示；紧凑模式里不显示（编辑框占地方）。
  let listInnerW = $state(0);
  let listOuterW = $state(0);
  // 列表显示哪些列（记在浏览器里）。紧凑模式下原文总是显示、自带译文不显示。
  // 固定列 key/src/base/tgt；版本列用版本的 ref（如 v:3）当列名。base 列显示「当前对照的版本」。
  type FixedCol = 'key' | 'src' | 'base' | 'tgt';
  type ColKey = string;
  const COL_LABEL: Record<FixedCol, string> = { key: 'key', src: '原文', base: '对照', tgt: '我的译文' };
  const colLabel = (k: ColKey) => (k === 'base' ? cmpName : k === 'tgt' ? (baseCol ? '我的 · 当前' : '译文') : k in COL_LABEL ? COL_LABEL[k as FixedCol] : verName(k));
  let cols = $state<Record<FixedCol, boolean>>({ key: true, src: true, base: true, tgt: true, ...JSON.parse(localStorage.getItem('unilang.cols') || '{}') });
  $effect(() => localStorage.setItem('unilang.cols', JSON.stringify(cols)));
  let colMenu = $state<{ x: number; y: number } | null>(null);
  function openColMenu(x: number, y: number) {
    // 菜单约 170×150，别超出窗口。
    colMenu = { x: Math.min(x, innerWidth - 180), y: Math.min(y, innerHeight - 160) };
  }

  // 列宽：每列一个权重（flex-grow），拖动时只在相邻两列之间挪。
  const DEFAULT_W: Record<ColKey, number> = { key: 0.8, src: 1, base: 1, tgt: 1 };
  let widths = $state<Record<ColKey, number>>({ ...DEFAULT_W, ...JSON.parse(localStorage.getItem('unilang.colw') || '{}') });
  $effect(() => localStorage.setItem('unilang.colw', JSON.stringify(widths)));
  const fx = (k: ColKey) => `flex:${widths[k] ?? 1} 1 0;width:auto;min-width:0`;
  let headLine = $state<HTMLDivElement | null>(null);
  function startResize(e: PointerEvent, n: number) {
    e.preventDefault();
    e.stopPropagation();
    const a = shown[n], b = shown[n + 1];
    const el = (k: ColKey) => headLine?.querySelector<HTMLElement>(`[data-col="${k}"]`);
    const pa = el(a)?.offsetWidth ?? 0, pb = el(b)?.offsetWidth ?? 0;
    if (!pa || !pb) return;
    const sum = (widths[a] ?? 1) + (widths[b] ?? 1), x0 = e.clientX, MIN = 48;
    const move = (ev: PointerEvent) => {
      const na = Math.min(Math.max(pa + ev.clientX - x0, MIN), pa + pb - MIN);
      widths = { ...widths, [a]: (sum * na) / (pa + pb), [b]: (sum * (pa + pb - na)) / (pa + pb) };
    };
    const up = () => {
      removeEventListener('pointermove', move);
      removeEventListener('pointerup', up);
      document.body.style.cursor = '';
    };
    document.body.style.cursor = 'col-resize';
    addEventListener('pointermove', move);
    addEventListener('pointerup', up);
  }
  function resetWidths() {
    widths = { ...DEFAULT_W };
  }
  function toggleCol(k: FixedCol) {
    const next = { ...cols, [k]: !cols[k] };
    // 至少留一列文字。
    if (!next.src && !next.tgt && !(next.base && hasBase)) return;
    cols = next;
  }
  const hasBase = $derived(verList.length > 0 || (!!compare && compare.with_baseline > 0));
  async function ptImport() {
    busy = true;
    try {
      const r = await api.post<{ files: number; updated: number; reviewed: number; unchanged: number; stale: number; unknown: number; failed: unknown[]; batch: number | null }>(
        `/api/mods/${modId}/paratranz/import`, { path: ptPath },
      );
      const extra = [r.stale && `原文已变跳过 ${r.stale}`, r.unknown && `没有的 key ${r.unknown}`, r.failed.length && `失败 ${r.failed.length}`].filter(Boolean).join('，');
      toast(`ParaTranz：${r.files} 个文件，更新 ${r.updated}，校对通过 ${r.reviewed}${extra ? '；' + extra : ''}`);
      if (r.batch) lastUndo = { batch: r.batch, label: `ParaTranz 导入 ${r.updated + r.reviewed} 条` };
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }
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

  // ── 候选：自带译文 + 翻译记忆（含本体官译），按编号 Ctrl+1~9 采用 ──
  type Cand = { label: string; cls: string; text: string; note?: string };
  const candidates = $derived.by(() => {
    const out: Cand[] = [];
    if (unit?.baseline && unit.baseline !== draft) out.push({ label: cmpName, cls: 'c-base', text: unit.baseline });
    // 其他版本（导入的、快照、上次交稿）。和我的一样、或和已列出的一样的不列。
    for (const v of detail?.versions ?? []) {
      if (v.ref === cmpRef || v.text === draft || out.some((c) => c.text === v.text)) continue;
      out.push({ label: v.name, cls: 'c-ver', text: v.text });
    }
    for (const t of detail?.tm ?? []) {
      if (t.target === draft || out.some((c) => c.text === t.target)) continue;
      const vanilla = t.mod === 'Vanilla';
      out.push({ label: (vanilla ? '本体官译 ' : '记忆 ') + t.score + '%', cls: vanilla ? 'c-van' : 'c-tm', text: t.target, note: vanilla ? undefined : (t.mod ?? t.game) });
    }
    return out.slice(0, 9);
  });

  /** 在光标处插入文字（没有光标就加在末尾）。 */
  function insert(s: string) {
    const el = textEl;
    if (!el) {
      draft += s;
      return;
    }
    const a = el.selectionStart ?? draft.length;
    const b = el.selectionEnd ?? draft.length;
    draft = draft.slice(0, a) + s + draft.slice(b);
    queueMicrotask(() => {
      el.focus();
      el.setSelectionRange(a + s.length, a + s.length);
    });
  }

  async function ignoreCheck(kind: string) {
    if (!unit) return;
    try {
      qa = (await api.post<{ qa: Finding[] }>(`/api/units/${unit.id}/ignore`, { kind, on: true })).qa;
      replace({ ...unit, lint: Math.max(0, unit.lint - 1) });
    } catch (e) {
      toast((e as Error).message);
    }
  }
  let qaOpen = $state(false);
  $effect(() => {
    void unit?.id;
    qaOpen = false;
  });

  /** 有问题：有告警、有疑问、或英文变了待复核。 */
  const problem = (u: Unit) => u.lint > 0 || u.doubt || u.state === 'needs_review';
  function nextProblem(dir: 1 | -1) {
    for (let i = selected + dir; i >= 0 && i < items.length; i += dir) {
      if (problem(items[i])) return select(i);
    }
    toast(dir > 0 ? '后面已加载的条目里没有问题条目了' : '前面没有问题条目了');
  }

  // ── 多选与批量操作 ──
  let sel = $state(new Set<number>());
  let anchor = -1;
  $effect(() => {
    void modId;
    void filter;
    void debounced;
    void diffFilter;
    void lintOnly;
    sel = new Set();
  });
  function toggleSel(i: number, shift: boolean) {
    const next = new Set(sel);
    if (shift && anchor >= 0) {
      const [a, b] = anchor < i ? [anchor, i] : [i, anchor];
      for (let k = a; k <= b; k++) if (items[k]) next.add(items[k].id);
    } else {
      const id = items[i].id;
      if (next.has(id)) next.delete(id);
      else next.add(id);
      anchor = i;
    }
    sel = next;
  }
  /** 当前筛选条件（批量操作和替换用，和列表同一套语义）。 */
  function queryObj() {
    return {
      state: filter === 'all' || filter === 'doubt' ? ACTIVE.join(',') : filter,
      doubt: filter === 'doubt',
      q: debounced.trim() || null,
      diff: diffFilter,
      lint: lintOnly,
      strict,
      cmp: cmpRef === 'base' ? null : cmpRef,
    };
  }
  async function selectAll() {
    try {
      const r = await api.get<{ ids: number[] }>(`/api/mods/${modId}/unit-ids?${params(0)}`);
      sel = new Set(r.ids);
    } catch (e) {
      toast((e as Error).message);
    }
  }
  let lastUndo = $state<{ batch: number; label: string } | null>(null);
  let busy = $state(false);
  async function bulk(action: string, label: string) {
    if (!sel.size || busy) return;
    busy = true;
    try {
      const r = await api.post<{ done: number; skipped: number; batch: number | null }>(`/api/mods/${modId}/bulk`, { action, ids: [...sel] });
      toast(`${label}：${r.done} 条${r.skipped ? `，跳过 ${r.skipped} 条` : ''}`);
      if (r.batch) lastUndo = { batch: r.batch, label: `${label} ${r.done} 条` };
      sel = new Set();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }
  async function undoLast() {
    if (!lastUndo) return;
    try {
      const r = await api.post<{ restored: number }>(`/api/undo/${lastUndo.batch}`);
      toast(`已撤销 ${r.restored} 条`);
      lastUndo = null;
    } catch (e) {
      toast((e as Error).message);
    }
  }

  // ── 查找替换 ──
  let rFind = $state('');
  let rWith = $state('');
  let rRegex = $state(false);
  let rCase = $state(false);
  let rScope = $state(true);
  type Hit = { id: number; key: string; old: string; new: string; locked: boolean };
  let rHits = $state<Hit[]>([]);
  let rTotal = $state(0);
  let rPick = $state(new Set<number>());
  let rErr = $state('');
  async function replacePreview() {
    rErr = '';
    try {
      const body = { find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase, query: rScope ? queryObj() : { state: ACTIVE.join(',') } };
      const r = await api.post<{ total: number; items: Hit[] }>(`/api/mods/${modId}/replace/preview`, body);
      rHits = r.items;
      rTotal = r.total;
      rPick = new Set(r.items.filter((h) => !h.locked).map((h) => h.id));
    } catch (e) {
      rErr = (e as Error).message;
      rHits = [];
    }
  }
  async function replaceApply() {
    if (!rPick.size) return;
    try {
      const r = await api.post<{ done: number; batch: number | null }>(`/api/mods/${modId}/replace/apply`, { find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase, ids: [...rPick] });
      toast(`已替换 ${r.done} 条`);
      if (r.batch) lastUndo = { batch: r.batch, label: `替换 ${r.done} 条` };
      rHits = [];
      panel = null;
    } catch (e) {
      rErr = (e as Error).message;
    }
  }

  // ── 保存的筛选（视图），存在本机 ──
  type View = { name: string; filter: FilterKey; diff: Diff | null; lint: boolean; q: string };
  let views = $state<View[]>(JSON.parse(localStorage.getItem('unilang.views') || '[]'));
  $effect(() => localStorage.setItem('unilang.views', JSON.stringify(views)));
  function saveView() {
    const name = prompt('给这个筛选起个名字', '');
    if (!name?.trim()) return;
    views = [...views.filter((v) => v.name !== name.trim()), { name: name.trim(), filter, diff: diffFilter, lint: lintOnly, q: query }];
  }
  function useView(v: View) {
    filter = v.filter;
    diffFilter = v.diff;
    lintOnly = v.lint;
    query = v.q;
  }

  // ── 紧凑模式、快捷键面板 ──
  let compact = $state(localStorage.getItem('unilang.compact') === '1');
  const baseCol = $derived(hasBase && cols.base);
  const srcCol = $derived(cols.src || compact);
  const tgtCol = $derived(cols.tgt || compact || (!srcCol && !baseCol));
  /** 当前显示的列，从左到右。 */
  const shown = $derived([
    ...([['key', cols.key], ['src', srcCol], ['base', baseCol]] as [ColKey, boolean][]).filter(([, on]) => on).map(([k]) => k),
    ...verCols,
    ...(tgtCol ? ['tgt'] : []),
  ]);
  // 版本列的颜色，和版本面板一致。
  const VER_COLORS = ['var(--info)', 'var(--warn)', 'var(--ok)', 'var(--danger)', 'var(--accent)'];
  const verColor = (r: string) => (r === 'base' ? 'var(--teal, #4fc1c9)' : VER_COLORS[Math.max(0, verList.findIndex((v) => v.ref === r)) % VER_COLORS.length]);

  $effect(() => localStorage.setItem('unilang.compact', compact ? '1' : '0'));
  let showHelp = $state(false);
  let searchEl = $state<HTMLInputElement | null>(null);

  function onKey(e: KeyboardEvent) {
    if (app.route.page !== 'mod') return;
    const tag = (e.target as HTMLElement)?.tagName;
    const inText = tag === 'TEXTAREA' || tag === 'INPUT';
    const ctrl = e.ctrlKey || e.metaKey;
    const digit = /^Digit([1-9])$/.exec(e.code)?.[1];
    if (e.key === 'Escape' && showHelp) {
      showHelp = false;
      return;
    }
    if (e.key === '?' && !inText) {
      e.preventDefault();
      showHelp = !showHelp;
      return;
    }
    if (ctrl && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      compact = !compact;
      return;
    }
    if (ctrl && e.key.toLowerCase() === 'f') {
      e.preventDefault();
      searchEl?.focus();
      return;
    }
    if (ctrl && e.key.toLowerCase() === 'h') {
      e.preventDefault();
      panel = panel === 'replace' ? null : 'replace';
      return;
    }
    if (ctrl && e.key.toLowerCase() === 'a' && !inText) {
      e.preventDefault();
      selectAll();
      return;
    }
    if (e.key === 'Escape' && !inText && sel.size) {
      sel = new Set();
      return;
    }
    if (!unit) return;
    if (e.key === 'Enter' && ctrl && e.shiftKey) {
      e.preventDefault();
      review();
    } else if (e.key === 'Enter' && ctrl) {
      e.preventDefault();
      save(true);
    } else if (ctrl && digit && e.shiftKey) {
      e.preventDefault();
      const p = detail?.placeholders[Number(digit) - 1];
      if (p) insert(p);
    } else if (ctrl && digit) {
      e.preventDefault();
      const c = candidates[Number(digit) - 1];
      if (c) useTm(c.text);
    } else if (ctrl && e.key.toLowerCase() === 'o') {
      e.preventDefault();
      draft = unit.source;
      textEl?.focus();
    } else if (ctrl && e.key.toLowerCase() === 'd') {
      e.preventDefault();
      toggleDoubt();
    } else if (e.key === 'Escape' && inText && dirty) {
      e.preventDefault();
      draft = unit.text ?? '';
    } else if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && e.altKey && e.shiftKey) {
      e.preventDefault();
      nextProblem(e.key === 'ArrowDown' ? 1 : -1);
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

<div class="ed" class:compact>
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
        <input class="input search" bind:this={searchEl} bind:value={query} placeholder="搜原文 / 译文 / key" aria-label="搜索条目" />
        {#each views as v}
          <span class="chip view"><button class="link plain" onclick={() => useView(v)} title="套用这个筛选">★ {v.name}</button><button class="link plain x" onclick={() => (views = views.filter((x) => x !== v))} title="删除" aria-label="删除视图">×</button></span>
        {/each}
        <button class="link small" onclick={saveView} title="把当前筛选存成视图">＋视图</button>
        {#if lastUndo}<button class="link small" onclick={undoLast} title="撤销上一次批量修改">撤销：{lastUndo.label}</button>{/if}
        <span class="grow"></span>
        {#if mod.counts.untranslated + mod.counts.needs_review > 0}
          <TranslateButton modId={mod.id} label="机翻剩余" />
        {/if}
        <button class="btn sm" aria-pressed={panel === 'working'} onclick={() => (panel = panel === 'working' ? null : 'working')} title="我的译文从哪个文件读写；导入别的版本来对照">版本{verList.length ? ' ' + (verList.length + 1) : ''}</button>
        <button class="btn sm" aria-pressed={panel === 'deliver'} onclick={() => (panel = panel === 'deliver' ? null : 'deliver')} title="按英文文件的结构导出，交给原作者">导出给作者</button>
        <button class="btn sm" aria-pressed={panel === 'changelog'} onclick={() => (panel = panel === 'changelog' ? null : 'changelog')}>改动说明</button>
        <button class="btn sm" aria-pressed={panel === 'replace'} onclick={() => (panel = panel === 'replace' ? null : 'replace')} title="查找替换（Ctrl+H）">替换</button>
        <button class="btn sm" aria-pressed={compact} onclick={() => (compact = !compact)} title="一行一条、就地编辑（Ctrl+K）">紧凑</button>
        <button class="btn sm" onclick={() => (showHelp = true)} title="快捷键（?）" aria-label="快捷键">?</button>
      </div>
      {#if compare && (verList.length > 0 || compare.with_baseline > 0 || compare.lint > 0)}
        <div class="filters cmp">
          <span class="muted small">对照</span>
          {#if verList.length > 1}
            <select class="cmpsel" value={cmpRef} onchange={(e) => setCmp((e.currentTarget as HTMLSelectElement).value)} aria-label="和哪个版本对照" title="「不同」「我新增」「我缺」都是相对这个版本">
              {#each verList as v}<option value={v.ref}>{v.name}（{v.count}）</option>{/each}
            </select>
          {:else}<span class="small"><i class="vdot" style="background:{verColor(cmpRef)}"></i>{cmpName}</span>{/if}
          {#each [{ k: 'modified', l: '不同', n: compare.modified }, { k: 'no_baseline', l: '我新增', n: compare.no_baseline }, { k: 'baseline_only', l: '我缺', n: compare.baseline_only }] as d}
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
      {#if panel === 'working' && modId}
        <VersionsPanel
          {modId} {versions} {cmpRef} cols={verCols} colorOf={verColor}
          onCompare={setCmp} onToggleCol={toggleVerCol}
          onWorking={setWorking}
          onUndo={(batch, label) => (lastUndo = { batch, label })}
          onClose={() => (panel = null)}
        />
      {:else if panel === 'deliver'}
        <div class="panel">
          <p class="muted small">以 mod 的英文文件为底稿逐条换成译文：注释、&lt;Override&gt;、顺序都和英文一致；英文里删掉的条目不会出现；没译的保留英文。</p>
          <label class="row small"><input type="checkbox" bind:checked={dInPlace} /> 直接覆盖工作副本（先备份）；不勾则写到数据目录的 exports 文件夹</label>
          <label class="row small"><input type="checkbox" checked={!dKeepNl} onchange={(e) => (dKeepNl = !(e.currentTarget as HTMLInputElement).checked)} /> 真换行写成 \n</label>
          <label class="row small"><input type="checkbox" bind:checked={dRecord} /> 记一次交稿（以后可以对照这一次生成改动说明）</label>
          <div class="row"><input class="input grow" bind:value={dNote} placeholder="备注（可选），例如 v1.4.27 校对" aria-label="交稿备注" /><button class="btn sm pri" onclick={deliver}>导出</button></div>
          <details class="small pt">
            <summary class="muted">ParaTranz 协作</summary>
            <div class="row">
              <button class="btn sm" onclick={() => submit({ kind: 'paratranz_export', mod_id: modId })} title="每个原文文件一份 JSON，写到 exports/paratranz，直接上传">导出 JSON</button>
              <input class="input grow" bind:value={ptPath} placeholder="ParaTranz 下载的 JSON 文件或文件夹路径" aria-label="ParaTranz 文件路径" />
              <button class="btn sm" disabled={!ptPath.trim() || busy} onclick={ptImport} title="按 key 对回；原文对不上的跳过；整次可撤销">导入</button>
            </div>
          </details>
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
      {:else if panel === 'replace'}
        <div class="panel">
          <form class="row wrap" onsubmit={(e) => { e.preventDefault(); replacePreview(); }}>
            <input class="input" style="width:180px" bind:value={rFind} placeholder="查找（只找译文）" aria-label="查找" />
            <span class="muted">→</span>
            <input class="input" style="width:180px" bind:value={rWith} placeholder="替换为" aria-label="替换为" />
            <label class="row small"><input type="checkbox" bind:checked={rRegex} /> 正则</label>
            <label class="row small"><input type="checkbox" bind:checked={rCase} /> 不分大小写</label>
            <label class="row small"><input type="checkbox" bind:checked={rScope} /> 只在当前筛选里</label>
            <button class="btn sm" type="submit" disabled={!rFind}>预览</button>
            {#if rHits.length}<span class="muted small">命中 {rTotal} 条{rTotal > rHits.length ? `（显示前 ${rHits.length}）` : ''}</span><button class="btn sm pri" type="button" disabled={!rPick.size} onclick={replaceApply}>替换 {rPick.size} 条</button>{/if}
          </form>
          {#if rErr}<div class="error small">{rErr}</div>{/if}
          {#if rHits.length}
            <div class="hits">
              {#each rHits as h (h.id)}
                <label class="hit small"><input type="checkbox" checked={rPick.has(h.id)} onchange={(e) => { const s = new Set(rPick); if ((e.currentTarget as HTMLInputElement).checked) s.add(h.id); else s.delete(h.id); rPick = s; }} /><span class="mono muted k">{h.key}</span><span class="grow"><WordDiff old={h.old} now={h.new} /></span>{#if h.locked}<span class="muted" title="人工改过，默认不勾">已锁定</span>{/if}</label>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
      <!-- 表头和行用同一套 .line 结构，列才能对齐；右边留出滚动条的宽度。 -->
      <!-- 拖分隔线改列宽，双击恢复；右键列名或点 ⋯ 选列。 -->
      <div class="head muted small" style="padding-right:{listOuterW - listInnerW}px" role="row" tabindex="-1" oncontextmenu={(e) => { e.preventDefault(); openColMenu(e.clientX, e.clientY); }}>
        <div class="line" bind:this={headLine}>
          <input class="pick" type="checkbox" tabindex="-1" aria-hidden="true" style="visibility:hidden" />
          <i class="st"></i>
          {#each shown as k, n (k)}
            <span class={k === 'key' ? 'k hc' : 'cell hc'} style={fx(k)} data-col={k} title="右键选择显示哪些列">
              {#if k === 'base' || k.includes(':')}<i class="vdot" style="background:{verColor(k === 'base' ? cmpRef : k)}"></i>{/if}{colLabel(k)}
              {#if n < shown.length - 1}
                <span class="rz" role="separator" aria-orientation="vertical" aria-label="拖动调整列宽" title="拖动调整列宽，双击恢复等宽" onpointerdown={(e) => startResize(e, n)} ondblclick={resetWidths}></span>
              {/if}
            </span>
          {/each}
          <span class="flags">{total} 条<button class="link more" title="选择显示哪些列" aria-label="选择显示哪些列" onclick={(e) => { const b = (e.currentTarget as HTMLElement).getBoundingClientRect(); openColMenu(b.right, b.bottom); }}>⋯</button></span>
        </div>
      </div>
      {#if colMenu}
        <button class="scrim" aria-label="关闭" onclick={() => (colMenu = null)}></button>
        <div class="colmenu" role="menu" style="left:{colMenu.x}px;top:{colMenu.y}px">
          {#each (['key', 'src', 'base', 'tgt'] as FixedCol[]) as k}
            {#if k !== 'base' || hasBase}
              {@const fixed = compact && (k === 'src' || k === 'tgt')}
              <label class="row small" title={fixed ? '紧凑模式下这一列固定' : k === 'base' ? '当前对照的版本' : undefined}>
                <input type="checkbox" checked={fixed || cols[k]} disabled={fixed} onchange={() => toggleCol(k)} />{k === 'base' ? cmpName + '（对照）' : k === 'tgt' ? '我的译文' : COL_LABEL[k]}
              </label>
            {/if}
          {/each}
          {#if verList.length > 1}
            <hr />
            {#each verList.filter((v) => v.ref !== cmpRef) as v (v.ref)}
              <label class="row small"><input type="checkbox" checked={verCols.includes(v.ref)} onchange={() => toggleVerCol(v.ref)} /><i class="vdot" style="background:{verColor(v.ref)}"></i>{v.name}</label>
            {/each}
          {/if}
          <button class="link small" onclick={() => { resetWidths(); colMenu = null; }}>列宽恢复等宽</button>
        </div>
      {/if}
      <div class="rows" bind:this={listEl} bind:clientHeight={viewH} bind:clientWidth={listInnerW} bind:offsetWidth={listOuterW} onscroll={onScroll} role="listbox" aria-label="条目" tabindex="-1">
        <div style="height:{items.length * ROW + extra()}px; position:relative">
          {#each visible as u, j (u.id)}
            {@const i = first + j}
            {@const open = compact && i === selected}
            <div
              class="r"
              class:open
              role="option"
              aria-selected={i === selected}
              tabindex="-1"
              style="top:{topOf(i)}px"
              onclick={() => select(i)}
              onkeydown={() => {}}
              title={open ? undefined : u.source}
            >
              <div class="line" class:big={open}>
                <input class="pick" type="checkbox" checked={sel.has(u.id)} aria-label="选中" onclick={(e) => { e.stopPropagation(); toggleSel(i, e.shiftKey); }} />
                <i class="st" style="background:{COLOR[u.state]}" title={UNIT_STATE[u.state]}></i>
                {#if cols.key}<span class="k mono" style={fx('key')} title={u.key}>{u.key}</span>{/if}
                {#if srcCol}<span class="cell" style={fx('src')}>{#if open}<SourceText text={u.source} placeholders={detail?.placeholders ?? []} terms={detail?.terms ?? []} onInsert={insert} />{:else}{u.source}{/if}</span>{/if}
                {#if baseCol}
                  <span class="cell base" style={fx('base')} class:none={!u.baseline} title={open ? undefined : (u.baseline ?? undefined)}>{#if open && u.baseline}{u.baseline}{#if u.baseline !== draft}<button class="link tiny adopt" title="Ctrl+1" onclick={(e) => { e.stopPropagation(); useTm(u.baseline ?? ''); }}>采用</button>{/if}{:else}{u.diff === 'same' ? '＝ 和我的一致' : (u.baseline ?? '（没有）')}{/if}</span>
                {/if}
                {#each verCols as vc (vc)}
                  {@const vt = u.extra?.[vc] ?? null}
                  <span class="cell base" style={fx(vc)} class:none={!vt} title={vt ?? undefined}>{#if !vt}（没有）{:else if vt === u.text && !open}＝{:else}{vt}{#if open && vt !== draft}<button class="link tiny adopt" onclick={(e) => { e.stopPropagation(); useTm(vt); }}>采用</button>{/if}{/if}</span>
                {/each}
                {#if tgtCol}
                  {#if open}
                    <!-- 紧凑模式：编辑框就在「我的译文」这一列里，和原文左右对照。 -->
                    <div class="edit" style={fx('tgt')}>
                      <textarea class="input" bind:this={textEl} bind:value={draft} placeholder="输入我的译文" aria-label="我的译文" disabled={u.state === 'obsolete'}></textarea>
                      <div class="strip small">
                        {#each candidates.slice(0, 3) as c, n}
                          <button class="cand-chip" title="Ctrl+{n + 1} 采用：{c.text}" onclick={(e) => { e.stopPropagation(); useTm(c.text); }}><span class="num">{n + 1}</span><span class="tag {c.cls}">{c.label}</span>{c.text}</button>
                        {/each}
                        {#if qa.length}<span class="qa-one {qa[0].severity}" title={qa.map((f) => f.detail || f.kind).join('\n')}>● {qa[0].detail || qa[0].kind}{qa.length > 1 ? ` 等 ${qa.length} 项` : ''}</span>{/if}
                        <span class="grow"></span>
                        <button class="btn sm pri" disabled={saving} onclick={(e) => { e.stopPropagation(); save(true); }} title="Ctrl+Enter">保存并下一条</button>
                        <button class="btn sm" disabled={!canReview} onclick={(e) => { e.stopPropagation(); review(); }} title="确认这条没问题，跳到下一条">校对通过</button>
                      </div>
                    </div>
                  {:else}
                    <span class="cell" style={fx('tgt')} class:none={!u.text} title={u.text ?? undefined}>{u.text ?? '（未翻译）'}</span>
                  {/if}
                {/if}
                <span class="flags">
                  {#if u.diff === 'modified'}<span class="flag mod" title="和自带译文不同">改</span>{:else if u.diff === 'no_baseline'}<span class="flag new" title="自带译文里没有">新</span>{:else if u.diff === 'baseline_only'}<span class="flag" title="自带译文有，我这边没有">缺</span>{/if}
                  {#if u.lint}<span class="flag" title="有告警">!</span>{/if}
                  {#if u.doubt}<span class="flag" title="有疑问">?</span>{/if}
                  {#if u.locked}<span class="flag lock" title="人工改过，机器不会覆盖">人</span>{/if}
                </span>
              </div>
            </div>
          {/each}
        </div>
        {#if !loading && items.length === 0}<div class="empty">没有符合条件的条目。</div>{/if}
      </div>
      {#if sel.size}
        <div class="float" role="toolbar" aria-label="批量操作">
          <b>已选 {sel.size} 条</b>
          {#if sel.size < total}<button class="link small" onclick={selectAll} title="Ctrl+A">全选当前筛选 {total}</button>{/if}
          <button class="btn sm" disabled={busy} onclick={() => bulk('review', '校对通过')}>校对通过</button>
          {#if compare && compare.with_baseline > 0}<button class="btn sm" disabled={busy} onclick={() => bulk('adopt_baseline', '采用自带版')}>采用自带版</button>{/if}
          {#if modId}<TranslateButton modId={modId} only={[...sel]} up done={() => (sel = new Set())} />{/if}
          <button class="btn sm" disabled={busy} onclick={() => bulk('doubt', '标疑问')}>标疑问</button>
          <button class="btn sm" disabled={busy} onclick={() => bulk('undoubt', '取消疑问')}>取消疑问</button>
          <button class="link small" onclick={() => (sel = new Set())} title="Esc">取消选择</button>
        </div>
      {/if}
    </section>

    {#if !compact}
    <section class="detail">
      {#if unit}
        <div class="box">
          <h4>原文 <span class="mono">{unit.key}</span></h4>
          <div class="src"><SourceText text={unit.source} placeholders={detail?.placeholders ?? []} terms={detail?.terms ?? []} onInsert={insert} /></div>
          {#if detail?.source_change}
            <div class="chg small"><span class="warn">英文改过：</span><WordDiff old={detail.source_change.old} now={detail.source_change.new} /></div>
          {/if}
          <div class="muted small">{unit.resource}</div>
        </div>
        <div class="box">
          <h4>
            我的译文
            <span class="pill st-{unit.state}">{UNIT_STATE[unit.state]}</span>
            {#if unit.diff === 'modified'}<span class="pill c-base">已修订</span>{/if}
            {#if unit.origin}<span class="muted">· {ORIGIN[unit.origin] ?? unit.origin}</span>{/if}
            {#if filledBy}<span class="muted" title="{when(filledBy.at)} 由 {filledBy.actor} 生成{filledBy.new !== unit.text ? '，之后改过' : ''}">· {filledBy.actor}{filledBy.new !== unit.text ? '（已改）' : ''}</span>{/if}
            {#if unit.locked}<span class="muted" title="人工改过，机器不会覆盖">· 已锁定</span>{/if}
          </h4>
          <textarea class="input" bind:this={textEl} bind:value={draft} placeholder="输入译文" aria-label="译文" disabled={unit.state === 'obsolete'}></textarea>
          {#if unit.baseline && unit.baseline !== draft && draft}
            <div class="chg small muted" title="和自带译文相比">改动：<WordDiff old={unit.baseline} now={draft} /></div>
          {/if}
          {#if qa.length}
            <div class="qa">
              {#each qaOpen ? qa : qa.slice(0, 1) as f}
                <div class="qa-line {f.severity}"><span>● {f.detail || f.kind}</span><button class="link" onclick={() => ignoreCheck(f.kind)} title="误报：这条以后不再提示（英文变了会重新检查）">忽略</button></div>
              {/each}
              {#if qa.length > 1}<button class="link small" onclick={() => (qaOpen = !qaOpen)}>{qaOpen ? '收起' : `还有 ${qa.length - 1} 项`}</button>{/if}
            </div>
          {:else if draft.trim()}
            <div class="muted small ok">✓ 检查通过</div>
          {/if}
          <div class="row acts">
            <button class="btn pri" onclick={() => save(true)} disabled={saving || !dirty} title="Ctrl+Enter">保存并下一条</button>
            <button class="btn" onclick={review} disabled={!canReview} title="Ctrl+Shift+Enter">校对通过</button>
            {#if unit.state === 'reviewed'}<button class="btn" onclick={finalize}>定稿</button>{/if}
            <button class="btn" onclick={toggleDoubt} aria-pressed={unit.doubt} title="Ctrl+D">{unit.doubt ? '取消疑问' : '标疑问'}</button>
          </div>
        </div>
        {#if detail}
          <div class="box">
            <h4>候选 <span class="muted" title="按 Ctrl+数字 采用">· Ctrl+数字</span></h4>
            {#each candidates as c, n}
              <button class="tm" onclick={() => useTm(c.text)} title="Ctrl+{n + 1} 采用">
                <span class="num">{n + 1}</span>
                <span class="grow"><span class="tag {c.cls}">{c.label}</span>{#if c.note}<span class="muted small"> {c.note}</span>{/if}<br /><b>{c.text}</b></span>
              </button>
            {:else}<div class="muted small">没有可用的候选</div>{/each}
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
              <div class="small"><span class="muted">{when(h.at)}</span> {HIST[h.kind] ?? h.kind} <span class="muted">· {h.actor}</span>{#if h.new && !['unit_added', 'source_changed', 'source_removed', 'source_restored'].includes(h.kind)}<div class="muted hist">{h.new}{#if h.new !== draft} <button class="link" onclick={() => { draft = h.new ?? ''; textEl?.focus(); }} title="把这一版放进输入框，确认后再保存">用这版</button>{/if}</div>{/if}</div>
            {/each}
          </div>
        {/if}
      {:else}
        <div class="empty">选择一条</div>
      {/if}
    </section>
    {/if}
  {/if}
</div>

{#if showHelp}
  <div class="help-wrap" role="presentation" onclick={() => (showHelp = false)}>
    <div class="help" role="dialog" aria-label="快捷键" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <table>
        <tbody>
          <tr><td><span class="kbd">Ctrl+↵</span></td><td>保存并下一条</td><td><span class="kbd">Ctrl+Shift+↵</span></td><td>校对通过并下一条</td></tr>
          <tr><td><span class="kbd">Ctrl+1~9</span></td><td>采用第 n 个候选</td><td><span class="kbd">Ctrl+Shift+1~9</span></td><td>插入第 n 个占位符</td></tr>
          <tr><td><span class="kbd">Ctrl+O</span></td><td>复制原文</td><td><span class="kbd">Ctrl+D</span></td><td>标 / 取消疑问</td></tr>
          <tr><td><span class="kbd">↑ ↓</span></td><td>上 / 下一条（输入框里加 Alt）</td><td><span class="kbd">Alt+Shift+↓</span></td><td>下一个有问题的</td></tr>
          <tr><td><span class="kbd">Ctrl+F</span></td><td>搜索条目</td><td><span class="kbd">Ctrl+K</span></td><td>紧凑模式</td></tr>
          <tr><td><span class="kbd">Esc</span></td><td>撤销未保存的修改</td><td><span class="kbd">?</span></td><td>显示 / 关闭本面板</td></tr>
        </tbody>
      </table>
    </div>
  </div>
{/if}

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
  .head { border-bottom: 1px solid var(--border); flex: none; }
  .head .line { height: 26px; }
  .flags { flex: none; width: 76px; display: flex; gap: 3px; justify-content: flex-end; }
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
  .ed.compact { grid-template-columns: 240px minmax(0, 1fr); }
  .list { position: relative; }
  .pick { margin: 0 0 0 6px; flex: none; opacity: 0.35; }
  .r:hover .pick, .pick:checked { opacity: 1; }
  .pt { margin-top: 6px; }
  .cell.base { color: var(--muted); }
  .pt summary { cursor: pointer; margin-bottom: 6px; }
  .float { position: absolute; left: 50%; bottom: 12px; transform: translateX(-50%); display: flex; gap: 6px; align-items: center; padding: 5px 10px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel2); box-shadow: 0 6px 24px rgba(0, 0, 0, 0.3); font-size: 12px; z-index: 5; white-space: nowrap; }
  .chip.view { border-style: dashed; display: inline-flex; gap: 4px; align-items: center; }
  .link.plain { text-decoration: none; color: inherit; }
  .link.x { opacity: 0.5; }
  .hits { max-height: 240px; overflow: auto; border: 1px solid var(--border); border-radius: 6px; background: var(--panel); }
  .hit { display: flex; gap: 8px; align-items: center; padding: 4px 8px; border-bottom: 1px solid var(--border); }
  .hit .k { width: 30%; }
  .r { flex-direction: column; align-items: stretch; padding: 0; }
  .line { height: var(--row-h); display: flex; gap: 10px; align-items: center; padding-right: 10px; flex: none; }
  .r.open { height: calc(var(--row-h) + 128px); cursor: default; background: var(--accent-bg); }
  .line.big { height: calc(var(--row-h) + 128px); align-items: flex-start; padding-top: 8px; padding-bottom: 8px; }
  .line.big .cell { white-space: normal; max-height: 100%; overflow: auto; }
  .line.big .st { align-self: stretch; }
  .edit { display: flex; flex-direction: column; gap: 4px; height: 100%; }
  .edit textarea { flex: 1; min-height: 0; resize: none; }
  .edit .strip { flex-wrap: wrap; max-height: 44px; }
  .hc { position: relative; overflow: visible; white-space: nowrap; cursor: context-menu; }
  .rz { position: absolute; top: -4px; bottom: -4px; right: -8px; width: 7px; cursor: col-resize; z-index: 2; border-right: 1px solid var(--border); touch-action: none; }
  .rz:hover { border-right: 2px solid var(--accent); }
  .more { margin-left: 6px; padding: 0 2px; font-size: 13px; line-height: 1; }
  .colmenu { position: fixed; z-index: 20; display: flex; flex-direction: column; gap: 4px; padding: 8px 10px; min-width: 150px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); color: var(--text); box-shadow: 0 8px 24px rgba(0, 0, 0, .25); }
  .colmenu label { cursor: pointer; white-space: nowrap; }
  .scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 19; cursor: default; }
  .strip { display: flex; gap: 6px; align-items: center; overflow: hidden; white-space: nowrap; }
  .adopt { margin-left: 6px; font-size: 11px; }
  .edit .cand-chip { max-width: 100%; }
  .cand-chip { display: inline-flex; gap: 4px; align-items: center; max-width: 34%; overflow: hidden; text-overflow: ellipsis; border: 1px solid var(--border); background: var(--panel); border-radius: 6px; padding: 0 6px; cursor: pointer; font-size: 12px; color: var(--text); }
  .num { min-width: 18px; height: 18px; border-radius: 4px; background: var(--panel2); display: inline-grid; place-items: center; font: 11px ui-monospace, Consolas, monospace; color: var(--muted); flex: none; }
  .tag { font-size: 11px; padding: 0 6px; border-radius: 99px; margin-right: 4px; }
  .c-base { background: var(--info-bg); color: var(--info); }
  .c-tm { background: var(--ok-bg); color: var(--ok); }
  .c-van { background: var(--warn-bg); color: var(--warn); }
  .c-ver { background: var(--ok-bg); color: var(--ok); }
  .vdot { display: inline-block; width: 7px; height: 7px; border-radius: 2px; margin-right: 5px; vertical-align: 1px; }
  .cmpsel { font-size: 12px; padding: 1px 6px; border: 1px solid var(--border); border-radius: 6px; background: var(--panel); max-width: 200px; }
  .colmenu hr { border: 0; border-top: 1px solid var(--border); margin: 4px 0; width: 100%; }
  .qa { margin-top: 4px; font-size: 12px; }
  .qa-line { display: flex; gap: 8px; align-items: center; }
  .qa-line.error, .qa-one.error { color: var(--danger); }
  .qa-line.warning, .qa-one.warning { color: var(--warn); }
  .qa-one { overflow: hidden; text-overflow: ellipsis; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .help td { padding: 3px 8px; font-size: 12px; }
</style>
