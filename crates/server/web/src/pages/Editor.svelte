<script lang="ts">
  import { untrack } from 'svelte';
  import { api, downloadModZip, pickPath } from '../lib/api';
  import { activeGameLabel, app, go, setActiveGame, submit, toast, workspaceMods } from '../lib/app.svelte';
  import { originLabel, t, tr, unitStateLabel } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import StatusPill from '../lib/StatusPill.svelte';
  import WordDiff from '../lib/WordDiff.svelte';
  import SourceText from '../lib/SourceText.svelte';
  import TranslateButton from '../lib/TranslateButton.svelte';
  import VersionsPanel from '../lib/VersionsPanel.svelte';
  import QuickTermModal from '../lib/editor/QuickTermModal.svelte';
  import ConcordanceModal from '../lib/editor/ConcordanceModal.svelte';
  import AssistModal from '../lib/editor/AssistModal.svelte';
  import LintRetryModal from '../lib/editor/LintRetryModal.svelte';
  import PromptModal from '../lib/editor/PromptModal.svelte';
  import ShortcutsModal from '../lib/editor/ShortcutsModal.svelte';
  import ModBriefModal from '../lib/editor/ModBriefModal.svelte';
  import { ORIGIN, UNIT_STATE, when, type Compare, type Diff, type EngineRow, type Finding, type PromptPreview, type Unit, type UnitDetail, type UnitState, type Versions } from '../lib/types';

  let { modId }: { modId?: number } = $props();

  // ── mod 列表（按当前激活的游戏工作台筛选）──
  let modQuery = $state('');
  const wsMods = $derived(workspaceMods());
  const wsLabel = $derived(activeGameLabel());
  const mods = $derived(
    wsMods.filter((m) => !modQuery.trim() || m.name.toLowerCase().includes(modQuery.trim().toLowerCase())),
  );
  const mod = $derived(app.overview?.mods.find((m) => m.id === modId));
  const selectMods = $derived(
    mod && !wsMods.some((m) => m.id === mod.id) ? [mod, ...wsMods] : wsMods,
  );

  // ── 筛选与按 Mod 记忆进度 ──
  const ACTIVE: UnitState[] = ['untranslated', 'draft', 'translated', 'reviewed', 'final', 'needs_review'];
  const UNREVIEWED: UnitState[] = ['untranslated', 'draft', 'translated', 'needs_review'];
  type FilterKey = 'all' | 'unreviewed' | UnitState | 'doubt';
  type EdSaved = {
    filter?: FilterKey;
    hideReviewed?: boolean;
    hideFinal?: boolean;
    diffFilter?: Diff | null;
    lintOnly?: boolean;
    lastKey?: string;
  };
  let savedByMod = $state<Record<number, EdSaved>>(JSON.parse(localStorage.getItem('unilang.edstate') || '{}'));
  let filter = $state<FilterKey>('all');
  let hideReviewed = $state(false);
  let hideFinal = $state(false);
  let query = $state('');
  let debounced = $state('');
  // 三路对照：和 mod 自带译文（基线）比。
  let diffFilter = $state<Diff | null>(null);
  let lintOnly = $state(false);
  let strict = $state(false);
  let compare = $state<Compare | null>(null);
  let panel = $state<null | 'working' | 'deliver' | 'changelog' | 'replace'>(null);
  let pendingRestoreKey = '';
  let restoredMod: number | undefined;

  function effectiveStates(): UnitState[] {
    if (filter === 'unreviewed') return UNREVIEWED;
    if (filter === 'all' || filter === 'doubt') {
      return ACTIVE.filter((s) => !(hideReviewed && s === 'reviewed') && !(hideFinal && s === 'final'));
    }
    return [filter];
  }

  function unitMatchesFilter(u: Unit): boolean {
    if (!effectiveStates().includes(u.state)) return false;
    if (filter === 'doubt' && !u.doubt) return false;
    return true;
  }

  function saveModState(id: number, patch: Partial<EdSaved>) {
    const next = { ...savedByMod, [id]: { ...(savedByMod[id] ?? {}), ...patch } };
    savedByMod = next;
    try { localStorage.setItem('unilang.edstate', JSON.stringify(next)); } catch {}
  }

  // 切换 Mod 时恢复该 Mod 上次的筛选条件与停留条目；如果从看板带了 filter 跳转，优先用路由 filter。
  $effect(() => {
    const id = modId;
    const routeFilter = app.route.filter;
    if (!id) return;
    if (restoredMod !== id) {
      restoredMod = id;
      const s = untrack(() => savedByMod[id]);
      if (routeFilter && (routeFilter === 'doubt' || routeFilter === 'all' || routeFilter === 'unreviewed' || routeFilter in UNIT_STATE)) {
        filter = routeFilter as FilterKey;
        hideReviewed = false;
        hideFinal = false;
        diffFilter = null;
        lintOnly = false;
      } else if (s) {
        filter = s.filter ?? 'all';
        hideReviewed = !!s.hideReviewed;
        hideFinal = !!s.hideFinal;
        diffFilter = s.diffFilter ?? null;
        lintOnly = !!s.lintOnly;
      } else {
        filter = 'all';
        hideReviewed = false;
        hideFinal = false;
        diffFilter = null;
        lintOnly = false;
      }
      pendingRestoreKey = s?.lastKey ?? '';
    } else if (routeFilter && (routeFilter === 'doubt' || routeFilter === 'all' || routeFilter === 'unreviewed' || routeFilter in UNIT_STATE)) {
      filter = routeFilter as FilterKey;
    }
  });

  // 持久化当前 Mod 的筛选条件。
  $effect(() => {
    const id = modId;
    if (!id || restoredMod !== id) return;
    const patch: EdSaved = { filter, hideReviewed, hideFinal, diffFilter, lintOnly };
    untrack(() => saveModState(id, patch));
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
    const unrev = c ? UNREVIEWED.reduce((a, s) => a + n(s), 0) : 0;
    const list: { key: FilterKey; label: string; count: number }[] = [
      { key: 'all', label: t('common.all'), count: all },
      { key: 'unreviewed', label: tr('未校对', 'Unreviewed'), count: unrev },
      { key: 'needs_review', label: unitStateLabel('needs_review'), count: n('needs_review') },
      { key: 'untranslated', label: unitStateLabel('untranslated'), count: n('untranslated') },
      { key: 'draft', label: unitStateLabel('draft'), count: n('draft') },
      { key: 'doubt', label: tr('有疑问', 'Doubt'), count: mod?.doubt ?? 0 },
      { key: 'translated', label: unitStateLabel('translated'), count: n('translated') },
      { key: 'reviewed', label: unitStateLabel('reviewed'), count: n('reviewed') },
      { key: 'final', label: unitStateLabel('final'), count: n('final') },
    ];
    if (c?.obsolete) list.push({ key: 'obsolete', label: unitStateLabel('obsolete'), count: c.obsolete });
    return list;
  });

  // ── 条目列表（分批加载 + 只渲染可见行）──
  const PAGE = 200;
  const ROW = 36;
  let items = $state<Unit[]>([]);
  let total = $state(0);
  let nextCursor = $state<string | null>(null);
  let loading = $state(false);
  let selected = $state(0);
  let listEl = $state<HTMLDivElement | null>(null);
  let scrollTop = $state(0);
  let viewH = $state(600);
  let gen = 0;

  function params(offset: number, cursor?: string | null) {
    const p = new URLSearchParams({ offset: String(offset), limit: String(PAGE) });
    if (cursor) p.set('cursor', cursor);
    if (filter === 'doubt') p.set('doubt', 'true');
    const st = effectiveStates();
    p.set('state', st.length ? st.join(',') : 'none');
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
      const r = await api.get<{ total: number; next_cursor?: string | null; items: Unit[] }>(
        `/api/mods/${modId}/units?${params(reset ? 0 : items.length, reset ? null : nextCursor)}`,
      );
      if (my !== gen) return;
      total = r.total;
      nextCursor = r.next_cursor ?? null;
      items = reset ? r.items : [...items, ...r.items];
      if (reset && pendingRestoreKey) {
        const idx = items.findIndex((u) => u.key === pendingRestoreKey);
        pendingRestoreKey = '';
        if (idx > 0) select(idx);
      }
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
    void hideReviewed;
    void hideFinal;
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

  let mobileEdit = $state(false);
  function select(i: number) {
    if (i < 0 || i >= items.length) return;
    selected = i;
    const k = items[i]?.key;
    if (modId && k) saveModState(modId, { lastKey: k });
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
    const t = u?.text ?? '';
    detail = null;
    qa = [];
    draft = t;
    baseText = t;
    if (!u || id === undefined) return;
    const ac = new AbortController();
    api
      .get<UnitDetail>(`/api/units/${id}`, ac.signal)
      .then((d) => {
        if (unit?.id !== id) return;
        detail = d;
        qa = d.qa;
      })
      .catch((e) => {
        if ((e as Error)?.name !== 'AbortError') toast((e as Error).message);
      });
    return () => ac.abort();
  });

  // 边打字边检查（不保存）。
  let cTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const text = draft;
    const u = unit;
    clearTimeout(cTimer);
    if (!u || !text.trim() || text === u.text) return;
    const ac = new AbortController();
    cTimer = setTimeout(() => {
      api
        .post<{ qa: Finding[] }>(`/api/units/${u.id}/check`, { text }, ac.signal)
        .then((r) => {
          if (unit?.id === u.id && draft === text) qa = r.qa;
        })
        .catch(() => {});
    }, 400);
    return () => {
      clearTimeout(cTimer);
      ac.abort();
    };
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

  function applyStateUpdate(u: Unit) {
    if (!unitMatchesFilter(u)) {
      const idx = items.findIndex((x) => x.id === u.id);
      if (idx >= 0) {
        items = items.filter((x) => x.id !== u.id);
        total = Math.max(0, total - 1);
        const nextIdx = Math.min(idx, Math.max(items.length - 1, 0));
        selected = nextIdx;
        const k = items[nextIdx]?.key;
        if (modId && k) saveModState(modId, { lastKey: k });
        queueMicrotask(() => ensureVisible(nextIdx));
        if (items.length - nextIdx < 20) load(false);
      }
      return;
    }
    replace(u);
    select(selected + 1);
  }

  async function review() {
    if (!unit) return;
    if (dirty && !(await save(false))) return;
    try {
      const r = await api.post<{ unit: Unit }>(`/api/units/${unit.id}/review`);
      bumpSession();
      applyStateUpdate(r.unit);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function finalize() {
    if (!unit) return;
    try {
      const r = await api.post<{ unit: Unit }>(`/api/units/${unit.id}/finalize`);
      applyStateUpdate(r.unit);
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

  function nextUnreviewed() {
    for (let i = selected + 1; i < items.length; i++) {
      if (UNREVIEWED.includes(items[i].state)) return select(i);
    }
    toast('后面已加载的条目里没有未校对条目了');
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
    const st = effectiveStates();
    return {
      state: st.length ? st.join(',') : 'none',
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
  let rGlobal = $state(false);
  type Hit = { id: number; mod_id?: number; mod_name?: string; key: string; old: string; new: string; locked: boolean };
  let rHits = $state<Hit[]>([]);
  let rTotal = $state(0);
  let rPick = $state(new Set<number>());
  let rErr = $state('');
  async function replacePreview() {
    rErr = '';
    try {
      if (rGlobal) {
        const r = await api.post<{ total: number; items: Hit[] }>('/api/global/replace/preview', {
          find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase,
        });
        rHits = r.items;
        rTotal = r.total;
        rPick = new Set(r.items.filter((h) => !h.locked).map((h) => h.id));
      } else {
        const body = { find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase, query: rScope ? queryObj() : { state: ACTIVE.join(',') } };
        const r = await api.post<{ total: number; items: Hit[] }>(`/api/mods/${modId}/replace/preview`, body);
        rHits = r.items;
        rTotal = r.total;
        rPick = new Set(r.items.filter((h) => !h.locked).map((h) => h.id));
      }
    } catch (e) {
      rErr = (e as Error).message;
      rHits = [];
    }
  }
  async function replaceApply() {
    if (!rPick.size) return;
    try {
      if (rGlobal) {
        const picked = rHits.filter((h) => rPick.has(h.id) && h.mod_id != null).map((h) => ({ mod_id: h.mod_id!, unit_id: h.id }));
        const r = await api.post<{ done: number; mods: number; batches: number[] }>('/api/global/replace/apply', {
          find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase, items: picked,
        });
        toast(`跨 ${r.mods} 个 Mod 替换了 ${r.done} 条`);
        if (r.batches.length === 1) lastUndo = { batch: r.batches[0], label: `全局替换 ${r.done} 条` };
      } else {
        const r = await api.post<{ done: number; batch: number | null }>(`/api/mods/${modId}/replace/apply`, { find: rFind, replace: rWith, regex: rRegex, ignore_case: rCase, ids: [...rPick] });
        toast(`已替换 ${r.done} 条`);
        if (r.batch) lastUndo = { batch: r.batch, label: `替换 ${r.done} 条` };
      }
      rHits = [];
      panel = null;
    } catch (e) {
      rErr = (e as Error).message;
    }
  }

  // ── 5.4 中英排版一键规范 ──
  async function formatCjkMod() {
    if (!modId || busy) return;
    busy = true;
    try {
      const r = await api.post<{ done: number; skipped: number; batch: number | null }>(`/api/mods/${modId}/bulk`, {
        action: 'format_cjk',
        query: { state: ACTIVE.join(',') },
      });
      if (r.batch) lastUndo = { batch: r.batch, label: `中英排版 ${r.done} 条` };
      toast(r.done > 0 ? `已规范 ${r.done} 条中英文空格排版（可撤销）` : '当前 Mod 中英文排版均已规范');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  async function convertZhMod(traditional: boolean) {
    if (!modId || busy) return;
    busy = true;
    try {
      const label = traditional ? '简转繁' : '繁转简';
      const r = await api.post<{ done: number; skipped: number; batch: number | null }>(`/api/mods/${modId}/bulk`, {
        action: traditional ? 'to_hant' : 'to_hans',
        query: { state: ACTIVE.join(',') },
      });
      if (r.batch) lastUndo = { batch: r.batch, label: `${label} ${r.done} 条` };
      toast(r.done > 0 ? `已${label} ${r.done} 条（可撤销）` : `没有需要${label}的条目`);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  async function runAiAudit() {
    if (!modId) return;
    const only = sel.size > 0 ? [...sel] : undefined;
    await submit({ kind: 'ai_audit', mod_id: modId, only });
  }

  // ── 5.6 条目级校对备注（空备注默认折叠，减少界面噪点）──
  let noteDraft = $state('');
  let noteSaving = $state(false);
  let noteOpen = $state(false);
  let noteEl = $state<HTMLInputElement | null>(null);
  let moreOpen = $state(false);
  $effect(() => {
    noteDraft = detail?.note ?? '';
    noteOpen = false;
  });
  async function saveUnitNote() {
    if (!unit || noteSaving) return;
    const trimmed = noteDraft.trim();
    if (trimmed === (detail?.note ?? '').trim()) return;
    noteSaving = true;
    try {
      await api.put(`/api/units/${unit.id}/note`, { note: trimmed });
      if (detail) detail = { ...detail, note: trimmed || null };
      toast(trimmed ? '校对备注已保存' : '校对备注已清空');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      noteSaving = false;
    }
  }

  // ── 保存的筛选（视图），存在本机 ──
  type View = { name: string; filter: FilterKey; hideReviewed?: boolean; hideFinal?: boolean; diff: Diff | null; lint: boolean; q: string };
  let views = $state<View[]>(JSON.parse(localStorage.getItem('unilang.views') || '[]'));
  $effect(() => localStorage.setItem('unilang.views', JSON.stringify(views)));
  function saveView() {
    const name = prompt('给这个筛选起个名字', '');
    if (!name?.trim()) return;
    views = [...views.filter((v) => v.name !== name.trim()), { name: name.trim(), filter, hideReviewed, hideFinal, diff: diffFilter, lint: lintOnly, q: query }];
  }
  function useView(v: View) {
    filter = v.filter;
    hideReviewed = !!v.hideReviewed;
    hideFinal = !!v.hideFinal;
    diffFilter = v.diff;
    lintOnly = v.lint;
    query = v.q;
  }

  // ── 布局模式（底栏居中 / 右栏 / 紧凑）、Mod 侧栏折叠、底栏高度拖拽 ──
  type LayoutMode = 'bottom' | 'right' | 'compact';
  function initLayout(): LayoutMode {
    const saved = localStorage.getItem('unilang.layout');
    if (saved === 'bottom' || saved === 'right' || saved === 'compact') return saved;
    return localStorage.getItem('unilang.compact') === '1' ? 'compact' : 'bottom';
  }
  const initLay = initLayout();
  let layout = $state<LayoutMode>(initLay);
  let lastRichLayout = $state<'bottom' | 'right'>(initLay === 'right' ? 'right' : 'bottom');
  const compact = $derived(layout === 'compact');
  let modsOpen = $state(localStorage.getItem('unilang.modsOpen') !== '0');
  let bottomH = $state(Math.max(200, Math.min(600, Number(localStorage.getItem('unilang.bottomH')) || 310)));
  type AuxKey = 'src' | 'rel' | 'nbr' | 'cand' | 'terms' | 'hist' | 'sib';
  const ALL_AUX: AuxKey[] = ['src', 'rel', 'nbr', 'cand', 'terms', 'hist', 'sib'];
  const AUX_LABEL: Record<AuxKey, string> = { src: '原文', rel: '同实体', nbr: '前后行', cand: '候选', terms: '术语', hist: '历史', sib: '同原文' };
  function loadAuxOrder(): AuxKey[] {
    try {
      const a = JSON.parse(localStorage.getItem('unilang.refOrder') || '[]');
      if (Array.isArray(a)) {
        const valid = a.filter((x): x is AuxKey => ALL_AUX.includes(x));
        for (const k of ALL_AUX) if (!valid.includes(k)) valid.push(k);
        return valid;
      }
    } catch {}
    return [...ALL_AUX];
  }
  function loadAuxShown(): AuxKey[] {
    try {
      const a = JSON.parse(localStorage.getItem('unilang.refShown') || 'null');
      if (Array.isArray(a)) {
        const valid = a.filter((x): x is AuxKey => ALL_AUX.includes(x));
        // 对老配置自动补上 'rel'（无同实体条目时自动隐藏，零干扰）。
        if (valid.length) {
          if (!valid.includes('rel') && !localStorage.getItem('unilang.refRelInit')) {
            localStorage.setItem('unilang.refRelInit', '1');
            valid.push('rel');
          }
          return valid;
        }
      }
    } catch {}
    localStorage.setItem('unilang.refRelInit', '1');
    return ['src', 'rel', 'cand', 'terms'];
  }
  let auxOrder = $state<AuxKey[]>(loadAuxOrder());
  let auxShown = $state<AuxKey[]>(loadAuxShown());
  let auxDir = $state<'col' | 'row'>(localStorage.getItem('unilang.refDir') === 'row' ? 'row' : 'col');
  let wbSwap = $state(localStorage.getItem('unilang.wbSwap') === '1');
  let wbSplit = $state(Math.max(28, Math.min(72, Number(localStorage.getItem('unilang.wbSplit')) || 52)));
  let wbEl = $state<HTMLElement | null>(null);
  let auxDrag = $state<AuxKey | null>(null);
  let auxOver = $state<AuxKey | null>(null);
  let auxJustDragged = false;

  function startAuxDrag(k: AuxKey, ev: PointerEvent, fromChip = false) {
    if (ev.button !== 0) return;
    if (!fromChip && (ev.target as HTMLElement | null)?.closest('button, a, input, select')) return;
    const sx = ev.clientX;
    const sy = ev.clientY;
    let moved = false;

    const onMove = (me: PointerEvent) => {
      if (!moved) {
        if (Math.hypot(me.clientX - sx, me.clientY - sy) < 4) return;
        moved = true;
        auxDrag = k;
        document.body.style.cursor = 'grabbing';
        document.body.style.userSelect = 'none';
      }
      const el = document.elementFromPoint(me.clientX, me.clientY)?.closest('[data-aux-key]') as HTMLElement | null;
      const target = el?.dataset.auxKey as AuxKey | undefined;
      auxOver = target && ALL_AUX.includes(target) && target !== k ? target : null;
    };

    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
      document.body.style.cursor = '';
      document.body.style.userSelect = '';
      if (moved) {
        auxJustDragged = true;
        setTimeout(() => { auxJustDragged = false; }, 50);
        if (auxOver) dropAux(auxOver);
        else { auxDrag = null; auxOver = null; }
      }
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
  }

  $effect(() => localStorage.setItem('unilang.refOrder', JSON.stringify(auxOrder)));
  $effect(() => localStorage.setItem('unilang.refShown', JSON.stringify(auxShown)));
  $effect(() => localStorage.setItem('unilang.refDir', auxDir));
  $effect(() => localStorage.setItem('unilang.wbSwap', wbSwap ? '1' : '0'));
  $effect(() => localStorage.setItem('unilang.wbSplit', String(Math.round(wbSplit))));

  function startWbSplit(e: PointerEvent) {
    e.preventDefault();
    const box = wbEl?.getBoundingClientRect();
    if (!box || box.width < 100) return;
    const onMove = (ev: PointerEvent) => {
      const pct = ((ev.clientX - box.left) / box.width) * 100;
      wbSplit = Math.max(28, Math.min(72, pct));
    };
    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
  }

  function toggleAux(k: AuxKey) {
    if (auxShown.includes(k)) {
      if (auxShown.length === 1) return; // 至少保留一个面板
      auxShown = auxShown.filter((x) => x !== k);
    } else {
      auxShown = [...auxShown, k];
    }
  }
  function dropAux(target: AuxKey) {
    const from = auxDrag;
    auxDrag = auxOver = null;
    if (!from || from === target) return;
    const next = [...auxOrder];
    const a = next.indexOf(from), b = next.indexOf(target);
    if (a < 0 || b < 0) return;
    next.splice(a, 1);
    next.splice(b, 0, from);
    auxOrder = next;
  }
  function auxCount(k: AuxKey): number | null {
    if (k === 'src') return null;
    if (k === 'rel') return detail?.related?.length ?? 0;
    if (k === 'nbr') return detail?.neighbors?.length ?? 0;
    if (k === 'cand') return candidates.length;
    if (k === 'terms') return detail?.terms.length ?? 0;
    if (k === 'hist') return detail?.history.length ?? 0;
    return detail?.siblings.length ?? 0;
  }
  const activeAux = $derived(
    auxOrder.filter(
      (k) =>
        auxShown.includes(k) &&
        (k !== 'sib' || (detail?.siblings.length ?? 0) > 0) &&
        (k !== 'rel' || (detail?.related?.length ?? 0) > 0) &&
        (k !== 'nbr' || (detail?.neighbors?.length ?? 0) > 0),
    ),
  );
  async function jumpToRelated(rel: { id: number; key: string }) {
    const idx = items.findIndex((x) => x.id === rel.id);
    if (idx >= 0) {
      select(idx);
      return;
    }
    filter = 'all';
    query = rel.key;
    await load(true);
    const idx2 = items.findIndex((x) => x.id === rel.id);
    if (idx2 >= 0) select(idx2);
  }

  // ── 可自定义快捷键（单手友好：校对通过默认 Shift+Space）──
  type KeyAction = 'review' | 'save' | 'finalize' | 'doubt' | 'copySrc' | 'nextUnrev' | 'nextProb' | 'compact';
  const DEFAULT_KEYS: Record<KeyAction, string> = {
    review: 'Shift+Space',
    save: 'Ctrl+Enter',
    finalize: 'Alt+Shift+Space',
    doubt: 'Ctrl+D',
    copySrc: 'Ctrl+O',
    nextUnrev: 'Alt+N',
    nextProb: 'Alt+Shift+ArrowDown',
    compact: 'Ctrl+K',
  };
  const KEY_META: { id: KeyAction; label: string }[] = [
    { id: 'review', label: '校对通过并下一条' },
    { id: 'save', label: '保存并下一条' },
    { id: 'finalize', label: '定稿并下一条' },
    { id: 'doubt', label: '标 / 取消疑问' },
    { id: 'copySrc', label: '复制原文到译文' },
    { id: 'nextUnrev', label: '下一条未校对' },
    { id: 'nextProb', label: '下一个有问题的' },
    { id: 'compact', label: '切换紧凑模式' },
  ];
  function loadKeys(): Record<KeyAction, string> {
    try {
      const saved = JSON.parse(localStorage.getItem('unilang.keys') || '{}');
      if (saved && typeof saved === 'object') return { ...DEFAULT_KEYS, ...saved };
    } catch {}
    return { ...DEFAULT_KEYS };
  }
  let keys = $state<Record<KeyAction, string>>(loadKeys());
  let recordingKey = $state<KeyAction | null>(null);
  $effect(() => localStorage.setItem('unilang.keys', JSON.stringify(keys)));

  function eventToCombo(e: KeyboardEvent): string | null {
    if (['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) return null;
    const parts: string[] = [];
    if (e.ctrlKey || e.metaKey) parts.push('Ctrl');
    if (e.altKey) parts.push('Alt');
    if (e.shiftKey) parts.push('Shift');
    let k = '';
    if (e.code === 'Space') k = 'Space';
    else if (e.code.startsWith('Key')) k = e.code.slice(3);
    else if (e.code.startsWith('Digit')) k = e.code.slice(5);
    else if (e.key === 'Enter' || e.key.startsWith('Arrow') || /^F([1-9]|1[0-2])$/.test(e.key)) k = e.key;
    else if (e.key.length === 1) k = e.key.toUpperCase();
    else k = e.key;
    parts.push(k);
    return parts.join('+');
  }
  function formatCombo(combo: string): string {
    return combo
      .replace('Enter', '↵')
      .replace('ArrowDown', '↓')
      .replace('ArrowUp', '↑')
      .replace('ArrowLeft', '←')
      .replace('ArrowRight', '→');
  }
  function resetKeys() {
    keys = { ...DEFAULT_KEYS };
    recordingKey = null;
    toast('已恢复默认快捷键');
  }

  $effect(() => {
    localStorage.setItem('unilang.layout', layout);
    localStorage.setItem('unilang.compact', layout === 'compact' ? '1' : '0');
    if (layout !== 'compact') lastRichLayout = layout;
  });
  $effect(() => localStorage.setItem('unilang.modsOpen', modsOpen ? '1' : '0'));
  $effect(() => localStorage.setItem('unilang.bottomH', String(Math.round(bottomH))));

  function startBottomResize(e: PointerEvent) {
    e.preventDefault();
    const startY = e.clientY;
    const startH = bottomH;
    const maxH = Math.max(260, Math.floor(window.innerHeight * 0.68));
    const onMove = (ev: PointerEvent) => {
      bottomH = Math.max(200, Math.min(maxH, startH + (startY - ev.clientY)));
    };
    const onUp = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
  }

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

  let showHelp = $state(false);
  let promptDlg = $state<PromptPreview | null>(null);
  let promptLoading = $state(false);
  let selectedSrc = $state('');
  let termDlg = $state<{ source: string; target: string; forbidden: string; scope: string } | null>(null);
  let termSaving = $state(false);
  let searchEl = $state<HTMLInputElement | null>(null);

  type QtMode = 'inline' | 'popover' | 'corner' | 'off';
  type QtProvider = 'auto' | 'compare' | 'bing' | 'google' | 'mymemory';
  type QtRes = {
    text: string;
    provider: string;
    cached: boolean;
    alts?: { provider: string; text: string }[];
    dict?: { pos: string; meanings: string[] }[];
  };
  const QT_MODE_LABEL: Record<QtMode, string> = { inline: '内联', popover: '气泡', corner: '右下角', off: '关' };
  const QT_PROV_LABEL: Record<QtProvider, string> = { auto: '自动', compare: '对比', bing: 'Bing', google: 'Google', mymemory: 'MyMemory' };
  let qtMode = $state<QtMode>((['inline', 'popover', 'corner', 'off'].includes(localStorage.getItem('unilang.qtMode') || '') ? localStorage.getItem('unilang.qtMode') : 'inline') as QtMode);
  let qtProvider = $state<QtProvider>((['auto', 'compare', 'bing', 'google', 'mymemory'].includes(localStorage.getItem('unilang.qtProv') || '') ? localStorage.getItem('unilang.qtProv') : 'auto') as QtProvider);
  let qtAltOnly = $state(localStorage.getItem('unilang.qtAltOnly') === '1');
  let qtText = $state('');
  let qtLoading = $state(false);
  let qtRes = $state<QtRes | null>(null);
  let qtErr = $state('');
  let qtPos = $state<{ x: number; y: number; below: boolean } | null>(null);
  let qtTimer: ReturnType<typeof setTimeout> | null = null;
  let qtSeq = 0;

  $effect(() => localStorage.setItem('unilang.qtMode', qtMode));
  $effect(() => localStorage.setItem('unilang.qtProv', qtProvider));
  $effect(() => localStorage.setItem('unilang.qtAltOnly', qtAltOnly ? '1' : '0'));
  $effect(() => {
    void unit?.id;
    clearQuickTranslate();
  });

  // ── 5.3 游戏富文本实时预览（安全分词渲染，零 innerHTML）+ 译文过长预警 ──
  type RichSeg = { text: string; color?: string; bold?: boolean; italic?: boolean; br?: boolean };
  const richPreview = $derived.by(() => {
    if (!draft || !/(<color\b|\[color\b|\[b\]|\[i\]|\\n|\n)/i.test(draft)) return null as RichSeg[] | null;
    const normalized = draft.replace(/\\n/g, '\n');
    const re = /<color=([^>]+)>|<\/color>|\[color=([^\]]+)\]|\[\/color\]|\[b\]|\[\/b\]|\[i\]|\[\/i\]|\n/gi;
    const segs: RichSeg[] = [];
    let colorStack: string[] = [];
    let bold = false;
    let italic = false;
    let last = 0;
    for (const m of normalized.matchAll(re)) {
      const idx = m.index ?? 0;
      if (idx > last) {
        segs.push({ text: normalized.slice(last, idx), color: colorStack[colorStack.length - 1], bold, italic });
      }
      const tok = m[0];
      const low = tok.toLowerCase();
      if (tok === '\n') {
        segs.push({ text: '', br: true });
      } else if (low.startsWith('<color=') || low.startsWith('[color=')) {
        const raw = (m[1] || m[2] || '').trim().replace(/^["']|["']$/g, '');
        const safe = /^(#[0-9a-f]{3,8}|[a-z]{3,16})$/i.test(raw) ? raw : undefined;
        colorStack.push(safe ?? '');
      } else if (low === '</color>' || low === '[/color]') {
        colorStack.pop();
      } else if (low === '[b]') {
        bold = true;
      } else if (low === '[/b]') {
        bold = false;
      } else if (low === '[i]') {
        italic = true;
      } else if (low === '[/i]') {
        italic = false;
      }
      last = idx + tok.length;
    }
    if (last < normalized.length) {
      segs.push({ text: normalized.slice(last), color: colorStack[colorStack.length - 1], bold, italic });
    }
    return segs.length ? segs : null;
  });

  const lengthWarn = $derived.by(() => {
    if (!unit || !draft.trim()) return '';
    const srcLen = unit.source.replace(/<[^>]+>|\[[^\]]+\]|\{[^}]+\}/g, '').trim().length;
    const tgtLen = draft.replace(/<[^>]+>|\[[^\]]+\]|\{[^}]+\}/g, '').trim().length;
    if (srcLen === 0) return '';
    const k = unit.key.toLowerCase();
    const isStrictUi = /(^|[._-])(button|btn|label|title|tab|header|menu|entityname|itemname|jobname|skillname|talentname)([._-]|$)/.test(k);
    const isLongDesc = /(^|[._-])(description|desc|tooltip|dialogue|dialog|mission|log|tutorial|info|help)([._-]|$)/.test(k);
    if (isStrictUi) {
      if (srcLen <= 30 && tgtLen > Math.max(srcLen * 1.15, 12)) {
        return `UI 文本偏长（${tgtLen} 字 / 原文 ${srcLen} 字符，注意按钮/标题截断）`;
      }
    } else if (isLongDesc) {
      if (srcLen <= 80 && tgtLen > Math.max(srcLen * 2.2, 48)) {
        return `描述偏长（${tgtLen} 字 / 原文 ${srcLen} 字符）`;
      }
    } else if (srcLen <= 36 && tgtLen > Math.max(srcLen * 1.4, 18)) {
      return `译文偏长（${tgtLen} 字 / 原文 ${srcLen} 字符，注意 UI 溢出）`;
    }
    return '';
  });

  // ── 5.5 本次校对速度与剩余估算 ──
  let sessionDone = $state(0);
  let sessionStartAt = $state<number | null>(null);
  function bumpSession() {
    if (!sessionStartAt) sessionStartAt = Date.now();
    sessionDone += 1;
  }
  const sessionEta = $derived.by(() => {
    if (sessionDone < 2 || !sessionStartAt || !mod) return '';
    const mins = (Date.now() - sessionStartAt) / 60000;
    if (mins < 0.05) return '';
    const rate = sessionDone / mins;
    const remain = (mod.counts.untranslated + mod.counts.draft + mod.counts.translated + mod.counts.needs_review);
    if (remain <= 0 || rate <= 0) return '';
    const eta = Math.max(1, Math.round(remain / rate));
    return `约 ${eta} 分钟`;
  });

  function clearQuickTranslate() {
    if (qtTimer) { clearTimeout(qtTimer); qtTimer = null; }
    qtSeq += 1;
    qtText = '';
    qtRes = null;
    qtErr = '';
    qtLoading = false;
    qtPos = null;
  }

  function triggerQuickTranslate(text: string, prov: QtProvider = qtProvider) {
    if (qtMode === 'off') return;
    const trimmed = text.trim();
    if (!trimmed || trimmed.length > 500 || !/[A-Za-z\u4e00-\u9fff\u3040-\u30ff]/.test(trimmed)) return;
    if (qtTimer) clearTimeout(qtTimer);
    qtText = trimmed;
    qtErr = '';
    qtLoading = true;
    const seq = ++qtSeq;
    qtTimer = setTimeout(async () => {
      try {
        const r = await api.post<{ text: string; provider: string; cached: boolean }>('/api/quick-translate', {
          text: trimmed,
          from: 'auto',
          to: 'zh-Hans',
          provider: prov,
        });
        if (seq !== qtSeq) return;
        qtRes = r;
        qtErr = '';
      } catch (e) {
        if (seq !== qtSeq) return;
        qtRes = null;
        qtErr = (e as Error).message;
      } finally {
        if (seq === qtSeq) qtLoading = false;
      }
    }, 220);
  }

  function cycleQtMode() {
    const order: QtMode[] = ['inline', 'popover', 'corner', 'off'];
    const next = order[(order.indexOf(qtMode) + 1) % order.length];
    qtMode = next;
    if (next === 'off') clearQuickTranslate();
    toast(`划词即译：${QT_MODE_LABEL[next]}`);
  }

  function setQtProvider(p: QtProvider) {
    qtProvider = p;
    if (qtText) triggerQuickTranslate(qtText, p);
  }

  function captureSourceSelection(ev?: MouseEvent) {
    const selObj = window.getSelection();
    const s = selObj?.toString().trim() ?? '';
    selectedSrc = s.length > 0 && s.length <= 80 && !s.includes('\n') ? s : '';
    if (!s) {
      if (qtMode === 'popover') clearQuickTranslate();
      return;
    }
    const isDbl = ev?.detail === 2;
    if (qtMode !== 'off' && s.length <= 500 && (!qtAltOnly || ev?.altKey || isDbl)) {
      if (selObj && selObj.rangeCount > 0) {
        const rect = selObj.getRangeAt(0).getBoundingClientRect();
        if (rect.width > 0 || rect.height > 0) {
          const below = rect.top < 110;
          const x = Math.max(12, Math.min(window.innerWidth - 352, rect.left + rect.width / 2 - 170));
          const y = below ? Math.min(window.innerHeight - 110, rect.bottom + 8) : Math.max(12, rect.top - 8);
          qtPos = { x, y, below };
        }
      }
      triggerQuickTranslate(s);
    }
  }

  function openAddTerm(prefill = '', prefillTarget = '') {
    if (!mod) return;
    const src = (prefill || selectedSrc).trim();
    termDlg = {
      source: src,
      target: prefillTarget.trim(),
      forbidden: '',
      scope: 'game:' + mod.game_id,
    };
    selectedSrc = '';
  }

  async function saveQuickTerm() {
    if (!termDlg || !termDlg.source.trim() || !termDlg.target.trim() || termSaving) return;
    termSaving = true;
    try {
      await api.post('/api/terms', {
        scope: termDlg.scope,
        source: termDlg.source.trim(),
        target: termDlg.target.trim(),
        forbidden: termDlg.forbidden.split(/[,，、]/).map((s) => s.trim()).filter(Boolean),
        note: null,
      });
      toast(`已加入术语：${termDlg.source.trim()} → ${termDlg.target.trim()}`);
      termDlg = null;
      if (unit) {
        const id = unit.id;
        api.get<UnitDetail>(`/api/units/${id}`).then((d) => {
          if (unit?.id === id) {
            detail = d;
            qa = d.qa;
          }
        }).catch(() => {});
      }
    } catch (e) {
      toast((e as Error).message);
    } finally {
      termSaving = false;
    }
  }

  type LintKindGroup = { kind: string; label: string; count: number; ids: number[] };
  let lintRetryDlg = $state<{ total: number; kinds: LintKindGroup[] } | null>(null);
  let lintRetryPick = $state<Set<string>>(new Set());
  let lintRetryLlms = $state<EngineRow[]>([]);
  let lintRetryLlm = $state('');

  const lintRetryIds = $derived.by(() => {
    if (!lintRetryDlg) return [] as number[];
    const ids = new Set<number>();
    for (const g of lintRetryDlg.kinds) {
      if (lintRetryPick.has(g.kind)) {
        for (const id of g.ids) ids.add(id);
      }
    }
    return [...ids];
  });

  async function autofixLintUnits() {
    if (!modId || busy) return;
    busy = true;
    try {
      const r = await api.post<{ done: number; skipped: number; batch: number | null }>(`/api/mods/${modId}/bulk`, {
        action: 'autofix',
        query: { lint: true, state: ACTIVE.join(',') },
      });
      if (r.batch) lastUndo = { batch: r.batch, label: `自动修整 ${r.done} 条` };
      if (r.done > 0) {
        toast(`已自动修整 ${r.done} 条格式问题（可撤销）`);
      } else {
        toast('当前告警中没有可自动修整的格式问题（零宽符/误加真换行/首尾空格）');
      }
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  async function retryLintUnits() {
    if (!modId || busy) return;
    busy = true;
    try {
      const [sum, eng] = await Promise.all([
        api.get<{ total: number; kinds: LintKindGroup[] }>(`/api/mods/${modId}/lint-summary`),
        api.get<{ engines: EngineRow[] }>('/api/engines').catch(() => ({ engines: [] as EngineRow[] })),
      ]);
      if (!sum.kinds.length) {
        toast('当前没有可重翻的告警条目');
        return;
      }
      lintRetryLlms = eng.engines.filter((e) => e.llm);
      lintRetryLlm = '';
      lintRetryPick = new Set(sum.kinds.map((k) => k.kind));
      lintRetryDlg = sum;
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  function toggleLintKind(kind: string) {
    const next = new Set(lintRetryPick);
    if (next.has(kind)) next.delete(kind);
    else next.add(kind);
    lintRetryPick = next;
  }

  async function rescanCurrentMod() {
    if (!modId || busy) return;
    busy = true;
    try {
      const r = await api.post<{
        scannedUnits: number;
        flaggedUnits: number;
        tmPurged: number;
      }>('/api/qa/rescan', { mod_id: modId, purge_tm: true });
      if (r.flaggedUnits > 0) {
        toast(
          tr(
            `体检完成：标出 ${r.flaggedUnits} 条疑点，清理 ${r.tmPurged} 条毒 TM`,
            `Rescan done: flagged ${r.flaggedUnits} doubtful, purged ${r.tmPurged} TM`,
          ),
        );
      } else {
        toast(
          tr(
            `体检完成：已扫 ${r.scannedUnits} 条，未发现违规（清理 ${r.tmPurged} 条毒 TM）`,
            `Rescan done: scanned ${r.scannedUnits} units, no issues (purged ${r.tmPurged} TM)`,
          ),
        );
      }
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  async function retranslateDoubtMod() {
    if (!modId || busy) return;
    busy = true;
    try {
      await api.post(`/api/mods/${modId}/translate`, { only_doubt: true });
      toast(tr('已提交仅重翻本 Mod 疑点条目任务', 'Queued doubt-only retranslation for this mod'));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }

  function confirmLintRetry() {
    if (!modId || !lintRetryIds.length) return;
    const ids = lintRetryIds;
    const llm = lintRetryLlm.trim();
    submit({ kind: 'translate', mod_id: modId, only: ids, ...(llm ? { llm } : {}) });
    toast(`已提交重翻 ${ids.length} 条告警条目${llm ? `（使用 ${llm}）` : ''}`);
    lintRetryDlg = null;
  }

  type ConcHit = { source: string; target: string; origin: string; mod_id: number | null; mod_name: string | null; key: string | null; state: string | null };
  let concDlg = $state(false);
  let concQuery = $state('');
  let concLoading = $state(false);
  let concItems = $state<ConcHit[]>([]);

  async function runConcordance(q = concQuery) {
    const trimmed = q.trim();
    concQuery = trimmed;
    concDlg = true;
    if (!trimmed) {
      concItems = [];
      return;
    }
    concLoading = true;
    try {
      const p = new URLSearchParams({ q: trimmed, limit: '30' });
      if (modId) p.set('mod_id', String(modId));
      const r = await api.get<{ items: ConcHit[] }>(`/api/concordance?${p}`);
      concItems = r.items;
    } catch (e) {
      toast((e as Error).message);
    } finally {
      concLoading = false;
    }
  }

  type AssistRes = {
    engine_id: string;
    model: string;
    explanation: string;
    suggestions: { style: string; text: string }[];
    prompt_tokens: number;
    completion_tokens: number;
  };
  let assistDlg = $state(false);
  let assistMode = $state<'polish' | 'alternatives' | 'explain'>('polish');
  let assistInst = $state('');
  let assistLoading = $state(false);
  let assistRes = $state<AssistRes | null>(null);
  let assistErr = $state('');

  type BriefState = { brief: string; workshop_id: number | null; game_id: string; game_brief: string; default_game_brief: string; steam_appid: number | null };
  let briefDlg = $state<BriefState | null>(null);
  let briefStatus = $state<'custom' | 'builtin' | 'none'>('none');
  let hasBuiltinBrief = $state(false);
  const hasBrief = $derived(briefStatus !== 'none');
  $effect(() => {
    const id = modId;
    briefStatus = 'none';
    hasBuiltinBrief = false;
    if (!id) return;
    api
      .get<BriefState>(`/api/mods/${id}/brief`)
      .then((r) => {
        if (modId !== id) return;
        const hasCustom = !!(r.brief.trim() || r.game_brief.trim());
        const hasDefault = !!(r.default_game_brief && r.default_game_brief.trim());
        hasBuiltinBrief = hasDefault;
        briefStatus = hasCustom ? 'custom' : hasDefault ? 'builtin' : 'none';
      })
      .catch(() => {});
  });
  async function openBriefModal() {
    if (!modId) return;
    try {
      briefDlg = await api.get<BriefState>(`/api/mods/${modId}/brief`);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  async function runAssist(mode: 'polish' | 'alternatives' | 'explain') {
    if (!unit || assistLoading) return;
    assistMode = mode;
    assistDlg = true;
    assistLoading = true;
    assistErr = '';
    try {
      assistRes = await api.post<AssistRes>(`/api/units/${unit.id}/assist`, { mode, draft, instruction: assistInst });
    } catch (e) {
      assistErr = (e as Error).message;
      assistRes = null;
    } finally {
      assistLoading = false;
    }
  }

  function openAssist() {
    if (!unit) return;
    void runAssist(draft.trim() ? 'polish' : 'alternatives');
  }

  async function openPromptPreview() {
    if (!unit || promptLoading) return;
    promptLoading = true;
    try {
      promptDlg = await api.get<PromptPreview>(`/api/units/${unit.id}/prompt`);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      promptLoading = false;
    }
  }
  function copyText(s: string, label: string) {
    navigator.clipboard.writeText(s).then(() => toast(`已复制${label}`), () => toast('复制失败'));
  }

  function onKey(e: KeyboardEvent) {
    if (app.route.page !== 'mod') return;
    if (e.isComposing || e.keyCode === 229) return;
    if (recordingKey) {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === 'Escape') {
        recordingKey = null;
        return;
      }
      const combo = eventToCombo(e);
      if (combo) {
        keys = { ...keys, [recordingKey]: combo };
        toast(`已绑定快捷键：${formatCombo(combo)}`);
        recordingKey = null;
      }
      return;
    }
    const tag = (e.target as HTMLElement)?.tagName;
    const inText = tag === 'TEXTAREA' || tag === 'INPUT';
    const ctrl = e.ctrlKey || e.metaKey;
    const digit = /^Digit([1-9])$/.exec(e.code)?.[1];
    const combo = eventToCombo(e);
    if (e.key === 'Escape') {
      if (moreOpen) { moreOpen = false; return; }
      if (briefDlg) { briefDlg = null; return; }
      if (concDlg) { concDlg = false; return; }
      if (assistDlg) { assistDlg = false; return; }
      if (lintRetryDlg) { lintRetryDlg = null; return; }
      if (termDlg) { termDlg = null; return; }
      if (promptDlg) { promptDlg = null; return; }
      if (showHelp) { showHelp = false; return; }
      if (qtText) { clearQuickTranslate(); return; }
    }
    if (briefDlg || concDlg || assistDlg || lintRetryDlg || termDlg || promptDlg || showHelp) {
      return;
    }
    if (e.key === '?' && !inText) {
      e.preventDefault();
      showHelp = !showHelp;
      return;
    }
    const hasMod = ctrl || e.altKey;
    const allowInText = (c: string) => hasMod || c === 'Shift+Space';
    if (combo && combo === keys.compact && (!inText || allowInText(combo))) {
      e.preventDefault();
      layout = layout === 'compact' ? lastRichLayout : 'compact';
      return;
    }
    if (combo && combo === keys.nextUnrev && (!inText || allowInText(combo))) {
      e.preventDefault();
      nextUnreviewed();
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
    if (combo && (combo === keys.review || combo === 'Ctrl+Shift+Enter') && (!inText || allowInText(combo))) {
      e.preventDefault();
      if (canReview) review();
    } else if (combo && combo === keys.finalize && (!inText || allowInText(combo))) {
      e.preventDefault();
      if (unit.state === 'reviewed') finalize();
    } else if (combo && combo === keys.save && (!inText || allowInText(combo))) {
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
    } else if (combo && combo === keys.copySrc && (!inText || allowInText(combo))) {
      e.preventDefault();
      draft = unit.source;
      textEl?.focus();
    } else if (combo && combo === keys.doubt && (!inText || allowInText(combo))) {
      e.preventDefault();
      toggleDoubt();
    } else if (e.key === 'Escape' && inText && dirty) {
      e.preventDefault();
      draft = unit.text ?? '';
    } else if (combo && combo === keys.nextProb && (!inText || allowInText(combo))) {
      e.preventDefault();
      nextProblem(1);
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
    final: 'var(--final)', needs_review: 'var(--warn)', obsolete: 'var(--muted)',
  };
  const HIST: Record<string, string> = {
    unit_added: '新增条目', source_changed: '原文变化', source_removed: '原文删除', source_restored: '原文恢复',
    import: '导入译文', import_external: '采用其他包的译文', tm_fill: '翻译记忆填充', glossary_fill: '术语直出', mt_fill: '机翻',
    llm_fill: '大模型', human_edit: '人工修改', review: '校对通过', finalize: '定稿', mark_doubt: '标疑问', clear_doubt: '取消疑问',
  };
</script>

<svelte:window onkeydown={onKey} />

<div class="ed" class:compact class:bottom={layout === 'bottom'} class:nomods={!modsOpen} class:mob-editing={mobileEdit}>
  {#if modsOpen}
    <aside class="mods">
      {#if app.activeGame !== 'all'}
        <div class="ws-bar row">
          <span class="ws-tag grow">{wsLabel} · {wsMods.length}</span>
          <button class="ws-clr" onclick={() => setActiveGame('all')} title={tr('切换到全部游戏工作台', 'Show all games')}>{t('common.all')}</button>
        </div>
      {/if}
      <div class="pad row">
        <input class="input grow" bind:value={modQuery} placeholder={wsLabel ? tr(`搜索 ${wsLabel} mod…`, `Search ${wsLabel} mods…`) : tr('搜索 mod…', 'Search mods…')} aria-label={tr('搜索 mod', 'Search mods')} />
        <button class="ib sm box" onclick={() => (modsOpen = false)} title={tr('收起左侧 Mod 列表', 'Collapse mod list')} aria-label={tr('收起 Mod 列表', 'Collapse mod list')}><Icon name="panel-close" size={14} /></button>
      </div>
      {#each mods as m (m.id)}
        <a class="m" href={'#/mod/' + m.id} aria-current={m.id === modId ? 'true' : undefined}>
          <div class="row"><span class="grow name">{m.name}</span><StatusPill status={m.status} /></div>
          <div class="bar"><i style="width:{m.percent}%"></i></div>
          <div class="muted small">
            {m.game_id}{m.counts.needs_review ? ` · ${t('board.needsReview', { n: m.counts.needs_review })}` : ''}{m.counts.draft ? ` · ${t('board.draft', { n: m.counts.draft })}` : ''}{m.doubt ? ` · ${t('board.doubt', { n: m.doubt })}` : ''}
          </div>
        </a>
      {:else}
        <div class="empty small">{tr('没有 mod', 'No mods')}</div>
      {/each}
    </aside>
  {/if}

  {#if !modId || !mod}
    <div class="empty grow">
      {#if !modsOpen}<button class="btn sm" style="margin-bottom:8px" onclick={() => (modsOpen = true)}>{tr('展开 Mod 列表', 'Show Mod List')}</button><br />{/if}
      {app.overview ? tr('在左边选一个 mod 开始审校。', 'Select a mod on the left to start reviewing.') : t('common.loading')}
    </div>
  {:else}
    <div class="main-wrap">
    <section class="list">
      <div class="filters">
        {#if !modsOpen}
          <button class="ib sm box" onclick={() => (modsOpen = true)} title="展开 Mod 列表" aria-label="展开 Mod 列表"><Icon name="panel-left" size={14} /></button>
          <select class="cmpsel" value={String(modId)} onchange={(e) => (location.hash = '#/mod/' + (e.currentTarget as HTMLSelectElement).value)} aria-label="切换 Mod">
            {#each selectMods as m (m.id)}<option value={String(m.id)}>{m.name}</option>{/each}
          </select>
        {/if}
        {#each filters as f}
          {#if f.key === 'all' || f.key === 'unreviewed' || f.count > 0}
            <button class="chip" aria-pressed={filter === f.key} onclick={() => (filter = f.key)}>{f.label} {f.count}</button>
          {/if}
        {/each}
        {#if (filter === 'all' || filter === 'doubt') && (mod.counts.reviewed > 0 || mod.counts.final_ > 0)}
          {#if mod.counts.reviewed > 0}
            <button class="chip excl" aria-pressed={hideReviewed} onclick={() => (hideReviewed = !hideReviewed)} title={tr('在当前列表中排除已校对的条目', 'Hide reviewed entries')}>{tr('隐藏已校对', 'Hide Reviewed')}</button>
          {/if}
          {#if mod.counts.final_ > 0}
            <button class="chip excl" aria-pressed={hideFinal} onclick={() => (hideFinal = !hideFinal)} title={tr('在当前列表中排除已定稿的条目', 'Hide final entries')}>{tr('隐藏定稿', 'Hide Final')}</button>
          {/if}
        {/if}
        <input class="input search" bind:this={searchEl} bind:value={query} placeholder={tr('搜原文 / 译文 / key', 'Search source / target / key')} aria-label={tr('搜索条目', 'Search units')} />
        {#each views as v}
          <span class="chip view"><button class="link plain" onclick={() => useView(v)} title={tr('套用这个筛选', 'Apply saved view')}>★ {v.name}</button><button class="link plain x" onclick={() => (views = views.filter((x) => x !== v))} title={t('common.delete')} aria-label={t('common.delete')}>×</button></span>
        {/each}
        <button class="ib sm" onclick={saveView} title={tr('把当前筛选存成视图', 'Save current filter as view')} aria-label={tr('保存视图', 'Save view')}><Icon name="star" size={13} /></button>
        {#if lastUndo}<button class="ib sm accent" onclick={undoLast} title={tr(`撤销上一次批量修改：${lastUndo.label}`, `Undo last batch: ${lastUndo.label}`)} aria-label={tr('撤销', 'Undo')}><Icon name="undo" size={14} /></button>{/if}
        <span class="grow"></span>
        {#if mod.counts.untranslated + mod.counts.needs_review > 0}
          <TranslateButton modId={mod.id} label={tr('机翻剩余', 'Translate Remaining')} {hasBrief} {briefStatus} onEditBrief={openBriefModal} />
        {/if}
        <button class="ib sm box" aria-pressed={panel === 'replace'} onclick={() => (panel = panel === 'replace' ? null : 'replace')} title={tr('查找替换 / 繁简互转（Ctrl+H）', 'Find & Replace (Ctrl+H)')} aria-label={tr('查找替换', 'Find & Replace')}><Icon name="replace" size={14} /></button>
        <span class="more-wrap">
          <button
            class="ib sm box"
            aria-expanded={moreOpen}
            aria-pressed={panel === 'working' || panel === 'deliver' || panel === 'changelog'}
            onclick={() => (moreOpen = !moreOpen)}
            title={tr('版本管理、导出交稿、AI 巡检、改动说明与背景设定', 'Versions, Export, AI Audit, Changelog & Brief')}
            aria-label={tr('更多', 'More')}
          ><Icon name="more" size={14} /></button>
          {#if moreOpen}
            <button class="more-scrim" aria-label={t('common.close')} onclick={() => (moreOpen = false)}></button>
            <div class="more-menu" role="menu">
              <button role="menuitem" onclick={() => { panel = panel === 'working' ? null : 'working'; moreOpen = false; }}>
                <span>{tr('版本管理', 'Versions')}</span><span class="muted small">{verList.length ? tr(`${verList.length + 1} 版`, `${verList.length + 1}`) : ''}</span>
              </button>
              <button role="menuitem" onclick={() => { panel = panel === 'deliver' ? null : 'deliver'; moreOpen = false; }}>
                <span>{tr('导出给作者', 'Export for Author')}</span><span class="muted small">{tr('交稿', 'Deliver')}</span>
              </button>
              <button role="menuitem" onclick={() => { panel = panel === 'changelog' ? null : 'changelog'; moreOpen = false; }}>
                <span>{tr('改动说明', 'Changelog')}</span><span class="muted small">{tr('日志', 'Log')}</span>
              </button>
              <button role="menuitem" onclick={() => { moreOpen = false; rescanCurrentMod(); }}>
                <span>{t('editor.rescanBtn')}</span><span class="muted small">{tr('零 Token', '0 Token')}</span>
              </button>
              {#if mod.doubt > 0}
                <button role="menuitem" onclick={() => { moreOpen = false; retranslateDoubtMod(); }}>
                  <span>{t('editor.retranslateDoubtBtn')}</span><span class="muted small">{t('common.units', { n: mod.doubt })}</span>
                </button>
              {/if}
              <button role="menuitem" onclick={() => { moreOpen = false; runAiAudit(); }}>
                <span>{tr('AI 批量巡检', 'AI Batch Audit')}</span><span class="muted small">{sel.size ? t('common.units', { n: sel.size }) : tr('查疑点', 'QA')}</span>
              </button>
              <button role="menuitem" onclick={() => { moreOpen = false; openBriefModal(); }}>
                <span>{tr('游戏与 Mod 背景', 'Game & Mod Brief')}</span><span class="muted small">{briefStatus === 'custom' ? tr('已设', 'Set') : briefStatus === 'builtin' ? tr('内置', 'Built-in') : tr('未设', 'None')}</span>
              </button>
              <button role="menuitem" onclick={() => { moreOpen = false; showHelp = true; }}>
                <span>{tr('快捷键设置', 'Shortcuts')}</span><span class="muted small">?</span>
              </button>
            </div>
          {/if}
        </span>
        <span class="seg" role="group" aria-label={tr('编辑区布局', 'Editor Layout')}>
          <button class="ib sm box" aria-pressed={layout === 'bottom'} onclick={() => (layout = 'bottom')} title={tr('上下分栏：编辑区居中在底部（推荐）', 'Bottom Split Layout (Recommended)')} aria-label={tr('底栏布局', 'Bottom layout')}><Icon name="layout-bottom" size={14} /></button>
          <button class="ib sm box" aria-pressed={layout === 'right'} onclick={() => (layout = 'right')} title={tr('左右三栏：编辑区在右侧', 'Right Split Layout')} aria-label={tr('右栏布局', 'Right layout')}><Icon name="layout-right" size={14} /></button>
          <button class="ib sm box" aria-pressed={layout === 'compact'} onclick={() => (layout = 'compact')} title={tr('紧凑模式：一行一条、就地编辑（Ctrl+K）', 'Compact Inline Mode (Ctrl+K)')} aria-label={tr('紧凑布局', 'Compact layout')}><Icon name="layout-compact" size={14} /></button>
        </span>
      </div>
      {#if compare && (verList.length > 0 || compare.with_baseline > 0 || compare.lint > 0)}
        <div class="filters cmp">
          <span class="muted small">{tr('对照', 'Compare')}</span>
          {#if verList.length > 1}
            <select class="cmpsel" value={cmpRef} onchange={(e) => setCmp((e.currentTarget as HTMLSelectElement).value)} aria-label={tr('和哪个版本对照', 'Compare version')} title={tr('「不同」「我新增」「我缺」都是相对这个版本', 'Diff counts are relative to this version')}>
              {#each verList as v}<option value={v.ref}>{v.name} ({v.count})</option>{/each}
            </select>
          {:else}<span class="small"><i class="vdot" style="background:{verColor(cmpRef)}"></i>{cmpName}</span>{/if}
          {#each [{ k: 'modified', l: tr('不同', 'Diff'), n: compare.modified }, { k: 'no_baseline', l: tr('我新增', 'Added'), n: compare.no_baseline }, { k: 'baseline_only', l: tr('我缺', 'Missing'), n: compare.baseline_only }] as d}
            {#if d.n > 0}
              <button class="chip" aria-pressed={diffFilter === d.k} onclick={() => (diffFilter = diffFilter === d.k ? null : (d.k as Diff))}>{d.l} {d.n}</button>
            {/if}
          {/each}
          <span class="muted small">{tr('一致', 'Same')} {compare.same}</span>
          {#if compare.lint > 0}
            <button class="chip warn" aria-pressed={lintOnly} onclick={() => (lintOnly = !lintOnly)}>{tr('有告警', 'QA')} {compare.lint}</button>
            <button class="ib sm" disabled={busy} onclick={autofixLintUnits} title={tr('自动修整：一键清理零宽字符、修复误加真换行并补齐首尾空格（可撤销）', 'Auto-fix whitespace, zero-width chars, and stray newlines (undoable)')} aria-label={tr('自动修整', 'Auto-fix')}><Icon name="wand" size={13} /></button>
            <button class="ib sm" disabled={busy} onclick={retryLintUnits} title={tr('重翻告警：按告警类型勾选并可选指定模型重新翻译', 'Retranslate entries with QA findings')} aria-label={tr('重翻告警', 'Retranslate QA')}><Icon name="refresh" size={13} /></button>
          {/if}
          <label class="row small"><input type="checkbox" checked={!strict} onchange={(e) => (strict = !(e.currentTarget as HTMLInputElement).checked)} /> {tr('忽略标点和空白差异', 'Ignore punctuation & spaces')}</label>
          {#if compare.last_delivery}<span class="muted small grow right">{tr('上次交稿', 'Last delivery')} {when(compare.last_delivery.at)}</span>{/if}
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
          <label class="row small"><input type="checkbox" bind:checked={dInPlace} /> 直接覆盖工作副本（先备份）</label>
          <label class="row small"><input type="checkbox" checked={!dKeepNl} onchange={(e) => (dKeepNl = !(e.currentTarget as HTMLInputElement).checked)} /> 真换行写成 \n</label>
          <label class="row small"><input type="checkbox" bind:checked={dRecord} /> 记录为一次交稿</label>
          <div class="row">
            <input class="input grow" bind:value={dNote} placeholder="备注（可选）" aria-label="交稿备注" />
            {#if !app.serverMode}<button class="btn sm pri" onclick={deliver}>导出</button>{/if}
            <button class="ib sm pri" onclick={() => modId && downloadModZip(modId, dKeepNl).catch((e) => toast((e as Error).message))} title="打包下载全部中文译文 (.zip)" aria-label="下载 ZIP"><Icon name="download" size={13} /></button>
          </div>
          <details class="small pt">
            <summary class="muted">ParaTranz 协作</summary>
            <div class="row">
              <button class="ib sm box" onclick={() => submit({ kind: 'paratranz_export', mod_id: modId })} title="导出 ParaTranz JSON（写到 exports/paratranz）" aria-label="导出 JSON"><Icon name="upload" size={13} /></button>
              <input class="input grow" bind:value={ptPath} placeholder="ParaTranz JSON 路径" aria-label="ParaTranz 文件路径" />
              <button class="ib sm box" type="button" onclick={async () => { const p = await pickPath('file', { title: '选择 ParaTranz JSON', extensions: ['json'] }); if (p) ptPath = p; }} title="选择 ParaTranz JSON 文件" aria-label="选文件"><Icon name="file" size={13} /></button>
              <button class="ib sm box" type="button" onclick={async () => { const p = await pickPath('folder', { title: '选择 ParaTranz 目录' }); if (p) ptPath = p; }} title="选择 ParaTranz 目录" aria-label="选目录"><Icon name="folder" size={13} /></button>
              <button class="ib sm pri" disabled={!ptPath.trim() || busy} onclick={ptImport} title="导入 ParaTranz（按 key 对回，整次可撤销）" aria-label="导入"><Icon name="download" size={13} /></button>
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
            <label class="row small" title="跨全部已导入 Mod 全局搜索与替换"><input type="checkbox" bind:checked={rGlobal} /> 跨全部 Mod</label>
            {#if !rGlobal}<label class="row small"><input type="checkbox" bind:checked={rScope} /> 只在当前筛选里</label>{/if}
            <button class="btn sm" type="submit" disabled={!rFind}>预览</button>
            <button class="btn sm" type="button" disabled={busy} onclick={formatCjkMod} title="中英文之间自动补空格（可撤销）">中英排版</button>
            <button class="btn sm" type="button" disabled={busy} onclick={() => convertZhMod(false)} title="批量繁体转简体（可撤销）">繁→简</button>
            <button class="btn sm" type="button" disabled={busy} onclick={() => convertZhMod(true)} title="批量简体转繁体（可撤销）">简→繁</button>
            {#if rHits.length}<span class="muted small">命中 {rTotal} 条{rTotal > rHits.length ? `（显示前 ${rHits.length}）` : ''}</span><button class="btn sm pri" type="button" disabled={!rPick.size} onclick={replaceApply}>替换 {rPick.size} 条</button>{/if}
          </form>
          {#if rErr}<div class="error small">{rErr}</div>{/if}
          {#if rHits.length}
            <div class="hits">
              {#each rHits as h (h.id)}
                <label class="hit small"><input type="checkbox" checked={rPick.has(h.id)} onchange={(e) => { const s = new Set(rPick); if ((e.currentTarget as HTMLInputElement).checked) s.add(h.id); else s.delete(h.id); rPick = s; }} />{#if h.mod_name}<span class="pill">{h.mod_name}</span>{/if}<span class="mono muted k">{h.key}</span><span class="grow"><WordDiff old={h.old} now={h.new} /></span>{#if h.locked}<span class="muted" title="人工改过，默认不勾">已锁定</span>{/if}</label>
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
              onclick={() => { select(i); mobileEdit = true; }}
              onkeydown={() => {}}
              title={open ? undefined : u.source}
            >
              <div class="line" class:big={open}>
                <input class="pick" type="checkbox" checked={sel.has(u.id)} aria-label="选中" onclick={(e) => { e.stopPropagation(); toggleSel(i, e.shiftKey); }} />
                <i class="st" style="background:{COLOR[u.state]}" title={unitStateLabel(u.state)}></i>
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
                    <span class="cell" style={fx('tgt')} class:none={!u.text} title={u.text ?? undefined}>{u.text ?? tr('（未翻译）', '(Untranslated)')}</span>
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
        {#if !loading && items.length === 0}<div class="empty">{tr('没有符合条件的条目。', 'No matching entries.')}</div>{/if}
      </div>
      {#if sel.size}
        <div class="float" role="toolbar" aria-label={tr('批量操作', 'Bulk actions')}>
          <b>{tr(`已选 ${sel.size} 条`, `${sel.size} selected`)}</b>
          {#if sel.size < total}<button class="link small" onclick={selectAll} title="Ctrl+A">{tr(`全选当前筛选 ${total}`, `Select all ${total}`)}</button>{/if}
          <button class="btn sm" disabled={busy} onclick={() => bulk('review', tr('校对通过', 'Approve'))}>{tr('校对通过', 'Approve')}</button>
          {#if compare && compare.with_baseline > 0}<button class="btn sm" disabled={busy} onclick={() => bulk('adopt_baseline', tr('采用自带版', 'Adopt Baseline'))}>{tr('采用自带版', 'Adopt Baseline')}</button>{/if}
          {#if modId}<TranslateButton modId={modId} only={[...sel]} up done={() => (sel = new Set())} />{/if}
          <button class="btn sm" disabled={busy} onclick={() => bulk('doubt', tr('标疑问', 'Flag Doubt'))}>{tr('标疑问', 'Doubt')}</button>
          <button class="btn sm" disabled={busy} onclick={() => bulk('undoubt', tr('取消疑问', 'Clear Doubt'))}>{tr('取消疑问', 'Clear Doubt')}</button>
          <button class="link small" onclick={() => (sel = new Set())} title="Esc">{tr('取消选择', 'Clear')}</button>
        </div>
      {/if}
    </section>

    {#if layout === 'bottom'}
      <div class="h-rz" role="separator" aria-orientation="horizontal" aria-label="拖动调整编辑区高度" title="拖动调整上下比例，双击恢复默认" onpointerdown={startBottomResize} ondblclick={() => (bottomH = 310)}></div>
      <section class="detail bottom" class:swap={wbSwap} bind:this={wbEl} style="height:{bottomH}px; --wb-left:{wbSplit}%">
        {#if unit}
          <div class="mob-bar row">
            <button class="ib box" onclick={() => (mobileEdit = false)} title="返回条目列表" aria-label="返回列表"><Icon name="arrow-left" size={16} /></button>
            <span class="muted small grow" style="text-align:center">{selected + 1} / {total || items.length}</span>
            <button class="ib box" disabled={selected <= 0} onclick={() => select(selected - 1)} title="上一条" aria-label="上一条"><Icon name="chevron-left" size={16} /></button>
            <button class="ib box" disabled={selected >= items.length - 1} onclick={() => select(selected + 1)} title="下一条" aria-label="下一条"><Icon name="chevron-right" size={16} /></button>
          </div>
          <div class="box wb-ref">
            <div class="row aux-bar" role="toolbar" aria-label="参考区模块组合与排序">
              {#each auxOrder as k (k)}
                {#if (k !== 'sib' || (detail?.siblings.length ?? 0) > 0) && (k !== 'rel' || (detail?.related?.length ?? 0) > 0) && (k !== 'nbr' || (detail?.neighbors?.length ?? 0) > 0)}
                  {@const cnt = auxCount(k)}
                  <button
                    class="aux-chip"
                    class:dragging={auxDrag === k}
                    class:over={auxOver === k && auxDrag !== k}
                    data-aux-key={k}
                    aria-pressed={auxShown.includes(k)}
                    title="点击显示/隐藏，按住拖动调整顺序"
                    onpointerdown={(ev) => startAuxDrag(k, ev, true)}
                    onclick={() => { if (!auxJustDragged) toggleAux(k); }}
                  ><span class="grip">⋮</span>{AUX_LABEL[k]}{cnt !== null ? ` (${cnt})` : ''}</button>
                {/if}
              {/each}
              <span class="grow"></span>
              <button class="ib sm" onclick={() => (wbSwap = !wbSwap)} title="互换参考区与译文编辑区的左右位置" aria-label="互换左右"><Icon name="swap" size={13} /></button>
              <button
                class="ib sm"
                onclick={() => (auxDir = auxDir === 'col' ? 'row' : 'col')}
                title={auxDir === 'col' ? '切换参考模块为左右并排' : '切换参考模块为上下堆叠'}
                aria-label="切换参考模块排列"
              ><Icon name={auxDir === 'col' ? 'cols' : 'rows'} size={13} /></button>
            </div>
            <div class="aux-grid" class:row-dir={auxDir === 'row'}>
              {#each activeAux as k (k)}
                {@const cnt = auxCount(k)}
                <div
                  class="aux-sec"
                  class:dragging={auxDrag === k}
                  class:over={auxOver === k && auxDrag !== k}
                  data-aux-key={k}
                  role="region"
                  aria-label={AUX_LABEL[k]}
                >
                  <div
                    class="aux-sec-h row"
                    role="presentation"
                    title="按住拖动调整卡片顺序"
                    onpointerdown={(ev) => startAuxDrag(k, ev, false)}
                  >
                    <span class="grip">⋮⋮</span>
                    <b>{AUX_LABEL[k]}</b>
                    {#if cnt !== null}<span class="muted small">({cnt})</span>{/if}
                    <span class="grow"></span>
                    {#if k === 'src'}
                      {#if selectedSrc}
                        <button class="ib sm accent" onclick={() => runConcordance(selectedSrc)} title="查例句：在项目与 TM 中反查「{selectedSrc.slice(0, 24)}」" aria-label="查例句"><Icon name="search" size={13} /></button>
                        <button class="ib sm accent" onclick={() => openAddTerm(selectedSrc)} title="加术语：把「{selectedSrc.slice(0, 24)}」加入术语库" aria-label="加术语"><Icon name="term-add" size={13} /></button>
                      {:else}
                        <button class="ib sm" onclick={() => runConcordance('')} title="反查词组历史译法" aria-label="反查"><Icon name="search" size={13} /></button>
                      {/if}
                      <button class="ib sm" aria-pressed={qtMode !== 'off'} onclick={cycleQtMode} title="划词翻译：{QT_MODE_LABEL[qtMode]}（点击切换：内联 / 气泡 / 浮窗 / 关闭）" aria-label="切换划词模式"><Icon name="translate" size={13} /></button>
                      <button class="ib sm" onclick={() => { draft = unit.source; textEl?.focus(); }} title="复制原文到译文框（{formatCombo(keys.copySrc)}）" aria-label="复制原文"><Icon name="copy" size={13} /></button>
                    {:else if k === 'terms'}
                      <button class="ib sm" onclick={() => openAddTerm('')} title="快捷添加术语" aria-label="新增术语"><Icon name="plus" size={13} /></button>
                    {:else if k === 'sib'}
                      <button class="ib sm box" onclick={syncSiblings} disabled={!draft.trim()} title="将当前译文同步到全部同原文条目" aria-label="同步到全部"><Icon name="sync" size={13} /></button>
                    {/if}
                    {#if activeAux.length > 1}
                      <button class="ib sm" onclick={() => toggleAux(k)} title="隐藏「{AUX_LABEL[k]}」" aria-label="隐藏 {AUX_LABEL[k]}"><Icon name="x" size={13} /></button>
                    {/if}
                  </div>
                  <div class="aux-sec-body">
                    {#if k === 'src'}
                      <div class="src" role="presentation" onmouseup={captureSourceSelection}><SourceText text={unit.source} placeholders={detail?.placeholders ?? []} terms={detail?.terms ?? []} onInsert={insert} /></div>
                      {#if qtMode === 'inline' && qtText}
                        <div class="qt-inline small">
                          <div class="row qt-head">
                            <span class="muted ellipsis" style="max-width:36%" title={qtText}>「{qtText}」</span>
                            <select class="qt-sel" value={qtProvider} onchange={(e) => setQtProvider((e.currentTarget as HTMLSelectElement).value as QtProvider)} aria-label="划词翻译源">
                              {#each ['auto', 'compare', 'bing', 'google', 'mymemory'] as p}<option value={p}>{QT_PROV_LABEL[p as QtProvider]}</option>{/each}
                            </select>
                            <label class="row" style="gap:2px;cursor:pointer" title="开启后仅按住 Alt 划词或双击单词时才翻译，防止日常复制误触"><input type="checkbox" bind:checked={qtAltOnly} /><span class="muted">Alt</span></label>
                            <span class="grow"></span>
                            {#if qtRes}
                              <button class="ib sm" onclick={() => insert(qtRes!.text)} title="插入译文到光标处" aria-label="插入"><Icon name="insert" size={13} /></button>
                              <button class="ib sm" onclick={() => copyText(qtRes!.text, '译文')} title="复制划词译文" aria-label="复制"><Icon name="copy" size={13} /></button>
                              <button class="ib sm" onclick={() => openAddTerm(qtText, qtRes!.text)} title="加入术语库" aria-label="加入术语"><Icon name="term-add" size={13} /></button>
                            {/if}
                            <button class="ib sm" onclick={clearQuickTranslate} title="关闭划词译文" aria-label="关闭划词译文"><Icon name="x" size={13} /></button>
                          </div>
                          {#if qtLoading}
                            <div class="muted">翻译中…</div>
                          {:else if qtErr}
                            <div class="error">{qtErr}</div>
                          {:else if qtRes}
                            {#if qtRes.alts && qtRes.alts.length > 1}
                              {#each qtRes.alts as alt}
                                <div class="row qt-alt">
                                  <span class="pill">{alt.provider}</span>
                                  <span class="qt-body grow">{alt.text}</span>
                                  <button class="ib sm" onclick={() => insert(alt.text)} title="插入此译文" aria-label="插入"><Icon name="insert" size={12} /></button>
                                </div>
                              {/each}
                            {:else}
                              <div class="qt-body">{qtRes.text} <span class="muted">· {qtRes.provider}{qtRes.cached ? ' (缓存)' : ''}</span></div>
                            {/if}
                            {#if qtRes.dict && qtRes.dict.length > 0}
                              <div class="qt-dict">
                                {#each qtRes.dict as d}
                                  <div class="row" style="gap:4px;flex-wrap:wrap">
                                    {#if d.pos}<span class="muted">{d.pos}</span>{/if}
                                    {#each d.meanings as m}
                                      <button class="qt-m" onclick={() => insert(m)} title="点击插入「{m}」">{m}</button>
                                    {/each}
                                  </div>
                                {/each}
                              </div>
                            {/if}
                          {/if}
                        </div>
                      {/if}
                      {#if detail?.source_change}
                        <div class="chg small"><span class="warn">英文改过：</span><WordDiff old={detail.source_change.old} now={detail.source_change.new} /></div>
                      {/if}
                    {:else if !detail}
                      <div class="muted small">加载参考中…</div>
                    {:else if k === 'rel'}
                      {#each detail.related ?? [] as r}
                        <div class="rel-item small">
                          <div class="row" style="gap:6px;margin-bottom:2px">
                            <span class="tag c-tm">{r.label}</span>
                            <span class="mono muted ellipsis grow" title="{r.key} ({r.resource})">{r.key}</span>
                            <button class="ib sm" onclick={() => jumpToRelated(r)} title="跳转到该关联词条" aria-label="跳转"><Icon name="jump" size={13} /></button>
                          </div>
                          <div class="rel-src">{r.source}</div>
                          <div class="muted" class:none={!r.text}>{r.text ?? '（未翻译）'}</div>
                        </div>
                      {/each}
                    {:else if k === 'nbr'}
                      {#each detail.neighbors ?? [] as n}
                        <div class="rel-item small">
                          <div class="row" style="gap:6px;margin-bottom:2px">
                            <span class="tag {n.dir === 'prev' ? 'c-base' : 'c-van'}">{n.dir === 'prev' ? '上文' : '下文'}</span>
                            <span class="mono muted ellipsis grow" title={n.key}>{n.key}</span>
                            <button class="ib sm" onclick={() => jumpToRelated(n)} title="跳转到该相邻词条" aria-label="跳转"><Icon name="jump" size={13} /></button>
                          </div>
                          <div class="rel-src">{n.source}</div>
                          <div class="muted" class:none={!n.text}>{n.text ?? '（未翻译）'}</div>
                        </div>
                      {/each}
                    {:else if k === 'cand'}
                      {#each candidates as c, n}
                        <button class="tm" onclick={() => useTm(c.text)} title="Ctrl+{n + 1} 采用">
                          <span class="num">{n + 1}</span>
                          <span class="grow"><span class="tag {c.cls}">{c.label}</span>{#if c.note}<span class="muted small"> {c.note}</span>{/if}<br /><b>{c.text}</b></span>
                        </button>
                      {:else}<div class="muted small">没有可用的候选</div>{/each}
                    {:else if k === 'terms'}
                      {#each detail.terms as t}
                        <button class="term-row small" onclick={() => insert(t.target)} title="点击插入译名「{t.target}」">
                          <b>{t.source}</b> → <span class="term-tgt">{t.target}</span>{#if t.forbidden.length}<span class="muted">（禁：{t.forbidden.join('、')}）</span>{/if}
                        </button>
                      {:else}<div class="muted small">这条原文里没有术语。<a href="#/terms">添加术语</a></div>{/each}
                    {:else if k === 'hist'}
                      {#each detail.history as h}
                        <div class="small" style="margin-bottom:6px"><span class="muted">{when(h.at)}</span> {HIST[h.kind] ?? h.kind} <span class="muted">· {h.actor}</span>{#if h.new && !['unit_added', 'source_changed', 'source_removed', 'source_restored'].includes(h.kind)}<div class="muted hist">{h.new}{#if h.new !== draft} <button class="ib sm" onclick={() => { draft = h.new ?? ''; textEl?.focus(); }} title="恢复这一版到输入框" aria-label="恢复"><Icon name="restore" size={12} /></button>{/if}</div>{/if}</div>
                      {/each}
                    {:else if k === 'sib'}
                      {#each detail.siblings as s}
                        <div class="small" style="margin-bottom:6px"><span class="mono muted">{s.key}</span>{#if s.mod_id !== detail.mod_id}<span class="muted"> · {s.mod}</span>{/if}<br /><span class:none={!s.text} class:diffx={s.text !== draft}>{s.text ?? '（未翻译）'}</span></div>
                      {/each}
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          </div>

          <div class="v-rz" role="separator" aria-orientation="vertical" aria-label="拖动调整左右宽度" title="拖动调整参考区与译文区宽度，双击恢复对半" onpointerdown={startWbSplit} ondblclick={() => (wbSplit = 52)}></div>

          <div class="box wb-edit">
            <div class="row wb-meta small">
              <b style="font-size:12px">{tr('我的译文', 'Translation')}</b>
              <span class="pill st-{unit.state}">{unitStateLabel(unit.state)}</span>
              {#if unit.diff === 'modified'}<span class="pill c-base">{tr('已修订', 'Modified')}</span>{/if}
              {#if unit.origin}<span class="muted">· {originLabel(unit.origin)}</span>{/if}
              {#if filledBy}<span class="muted" title="{when(filledBy.at)} {filledBy.actor}">· {filledBy.actor}{filledBy.new !== unit.text ? tr('（已改）', ' (edited)') : ''}</span>{/if}
              {#if unit.locked}<span class="muted" title={tr('已锁定：人工改过，机器不会覆盖', 'Locked: human-edited, protected from MT overwrite')}><Icon name="lock" size={12} /></span>{/if}
              <span class="grow"></span>
              <span class="mono muted ellipsis" style="max-width:42%" title="{unit.key} ({unit.resource})">{unit.key}</span>
            </div>
            <textarea class="input wb-ta" bind:this={textEl} bind:value={draft} placeholder={tr('输入译文', 'Enter translation…')} aria-label={t('common.target')} disabled={unit.state === 'obsolete'}></textarea>
            {#if richPreview}
              <div class="rich-prev small" title="游戏内富文本与换行预览">
                <span class="muted">预览：</span>{#each richPreview as seg}{#if seg.br}<br />{:else}<span style={seg.color ? `color:${seg.color}` : ''} class:rich-b={seg.bold} class:rich-i={seg.italic}>{seg.text}</span>{/if}{/each}
              </div>
            {/if}
            {#if lengthWarn}
              <div class="small warn">{lengthWarn}</div>
            {/if}
            {#if noteOpen || noteDraft.trim()}
              <input
                class="input small note-in"
                bind:this={noteEl}
                bind:value={noteDraft}
                onblur={() => { saveUnitNote(); if (!noteDraft.trim()) noteOpen = false; }}
                onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); (e.currentTarget as HTMLInputElement).blur(); } }}
                placeholder="校对备注"
                aria-label="校对备注"
              />
            {/if}
            {#if unit.baseline && unit.baseline !== draft && draft}
              <div class="chg small muted wb-diff" title="和自带译文相比">改动：<WordDiff old={unit.baseline} now={draft} /></div>
            {/if}
            {#if qa.length}
              <div class="qa">
                {#each qaOpen ? qa : qa.slice(0, 1) as f}
                  <div class="qa-line {f.severity}"><span>● {f.detail || f.kind}</span><button class="link" onclick={() => ignoreCheck(f.kind)} title="误报：这条以后不再提示（英文变了会重新检查）">忽略</button></div>
                {/each}
                {#if qa.length > 1}<button class="link small" onclick={() => (qaOpen = !qaOpen)}>{qaOpen ? '收起' : `还有 ${qa.length - 1} 项`}</button>{/if}
              </div>
            {:else if draft.trim()}
              <div class="muted small ok" title="质检通过"><Icon name="check" size={13} /></div>
            {/if}
            <div class="row wb-acts">
              <button
                class="ib box"
                class:pri={dirty}
                onclick={() => save(true)}
                disabled={saving || !dirty}
                title={dirty ? `保存并下一条（${formatCombo(keys.save)}）` : '修改译文后可保存；无需修改请直接点「校对通过」'}
                aria-label="保存并下一条"
              ><Icon name="save" size={14} /></button>
              <button
                class="ib box"
                class:pri={!dirty && canReview}
                onclick={review}
                disabled={!canReview}
                title="校对通过（{formatCombo(keys.review)}）"
                aria-label="校对通过"
              ><Icon name="check" size={15} /></button>
              {#if unit.state === 'reviewed'}<button class="ib box" onclick={finalize} title="定稿（{formatCombo(keys.finalize)}）" aria-label="定稿"><Icon name="check-double" size={14} /></button>{/if}
              <button class="ib box" onclick={toggleDoubt} aria-pressed={unit.doubt} title="{unit.doubt ? '取消疑问' : '标疑问'}（{formatCombo(keys.doubt)}）" aria-label="标疑问"><Icon name="flag" size={14} /></button>
              <button class="ib box" onclick={openAssist} disabled={assistLoading} title={assistLoading ? 'AI 思考中…' : 'AI 助手：润色 / 换 3 种译法 / 自定义指令'} aria-label="AI 助手"><Icon name="sparkles" size={14} /></button>
              <span class="grow"></span>
              {#if sessionDone > 0}<span class="muted small" title="本次会话已校对/保存条数">{sessionDone}{sessionEta ? ` · ${sessionEta}` : ''}</span>{/if}
              <button
                class="ib sm"
                class:on={!!noteDraft.trim()}
                onclick={() => { noteOpen = !noteOpen; if (noteOpen) queueMicrotask(() => noteEl?.focus()); }}
                title="校对备注"
                aria-label="校对备注"
              ><Icon name="note" size={14} /></button>
              <button class="ib sm" onclick={openPromptPreview} disabled={promptLoading} title="查看发送给大模型的完整 Prompt 与估算 Token" aria-label="Prompt"><Icon name="code" size={14} /></button>
              <button class="ib sm" onclick={() => (showHelp = true)} title="快捷键设置" aria-label="快捷键"><Icon name="keyboard" size={14} /></button>
            </div>
          </div>
        {:else}
          <div class="empty grow">选择一条开始审校</div>
        {/if}
      </section>
    {/if}
    </div>

    {#if layout === 'right'}
    <section class="detail">
      {#if unit}
        <div class="box">
          <h4>
            原文 <span class="mono">{unit.key}</span>
            <span class="grow"></span>
            {#if selectedSrc}
              <button class="ib sm accent" onclick={() => runConcordance(selectedSrc)} title="查例句" aria-label="查例句"><Icon name="search" size={13} /></button>
              <button class="ib sm accent" onclick={() => openAddTerm(selectedSrc)} title="加入术语库" aria-label="加术语"><Icon name="term-add" size={13} /></button>
            {/if}
          </h4>
          <div class="src" role="presentation" onmouseup={captureSourceSelection}><SourceText text={unit.source} placeholders={detail?.placeholders ?? []} terms={detail?.terms ?? []} onInsert={insert} /></div>
          {#if qtMode === 'inline' && qtText}
            <div class="qt-inline small">
              <div class="row qt-head">
                <span class="muted ellipsis" style="max-width:45%" title={qtText}>「{qtText}」</span>
                <select class="qt-sel" value={qtProvider} onchange={(e) => setQtProvider((e.currentTarget as HTMLSelectElement).value as QtProvider)} aria-label="划词翻译源">
                  {#each ['auto', 'bing', 'google', 'mymemory'] as p}<option value={p}>{QT_PROV_LABEL[p as QtProvider]}</option>{/each}
                </select>
                <span class="grow"></span>
                {#if qtRes}
                  <button class="ib sm" onclick={() => insert(qtRes!.text)} title="插入译文" aria-label="插入"><Icon name="insert" size={13} /></button>
                  <button class="ib sm" onclick={() => copyText(qtRes!.text, '译文')} title="复制译文" aria-label="复制"><Icon name="copy" size={13} /></button>
                  <button class="ib sm" onclick={() => openAddTerm(qtText, qtRes!.text)} title="加入术语库" aria-label="加术语"><Icon name="term-add" size={13} /></button>
                {/if}
                <button class="ib sm" onclick={clearQuickTranslate} title="关闭" aria-label="关闭"><Icon name="x" size={13} /></button>
              </div>
              {#if qtLoading}<div class="muted">翻译中…</div>
              {:else if qtErr}<div class="error">{qtErr}</div>
              {:else if qtRes}<div class="qt-body">{qtRes.text} <span class="muted">· {qtRes.provider}{qtRes.cached ? ' (缓存)' : ''}</span></div>
              {/if}
            </div>
          {/if}
          {#if detail?.source_change}
            <div class="chg small"><span class="warn">英文改过：</span><WordDiff old={detail.source_change.old} now={detail.source_change.new} /></div>
          {/if}
          <div class="muted small">{unit.resource}</div>
        </div>
        <div class="box">
          <h4>
            {tr('我的译文', 'Translation')}
            <span class="pill st-{unit.state}">{unitStateLabel(unit.state)}</span>
            {#if unit.diff === 'modified'}<span class="pill c-base">{tr('已修订', 'Modified')}</span>{/if}
            {#if unit.origin}<span class="muted">· {originLabel(unit.origin)}</span>{/if}
            {#if filledBy}<span class="muted" title="{when(filledBy.at)} {filledBy.actor}">· {filledBy.actor}{filledBy.new !== unit.text ? tr('（已改）', ' (edited)') : ''}</span>{/if}
            {#if unit.locked}<span class="muted" title={tr('人工改过，机器不会覆盖', 'Locked: protected from MT overwrite')}>· {tr('已锁定', 'Locked')}</span>{/if}
          </h4>
          <textarea class="input" bind:this={textEl} bind:value={draft} placeholder={tr('输入译文', 'Enter translation…')} aria-label={t('common.target')} disabled={unit.state === 'obsolete'}></textarea>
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
            <div class="muted small ok" title="质检通过"><Icon name="check" size={13} /></div>
          {/if}
          <div class="row acts">
            <button class="ib box" class:pri={dirty} onclick={() => save(true)} disabled={saving || !dirty} title="保存并下一条（{formatCombo(keys.save)}）" aria-label="保存并下一条"><Icon name="save" size={14} /></button>
            <button class="ib box" class:pri={!dirty && canReview} onclick={review} disabled={!canReview} title="校对通过（{formatCombo(keys.review)}）" aria-label="校对通过"><Icon name="check" size={15} /></button>
            {#if unit.state === 'reviewed'}<button class="ib box" onclick={finalize} title="定稿（{formatCombo(keys.finalize)}）" aria-label="定稿"><Icon name="check-double" size={14} /></button>{/if}
            <button class="ib box" onclick={toggleDoubt} aria-pressed={unit.doubt} title="{unit.doubt ? '取消疑问' : '标疑问'}（{formatCombo(keys.doubt)}）" aria-label="标疑问"><Icon name="flag" size={14} /></button>
            <button class="ib box" onclick={openAssist} disabled={assistLoading} title="AI 助手：润色 / 换 3 种译法 / 解释原文语境" aria-label="AI 助手"><Icon name="sparkles" size={14} /></button>
            <button class="ib box" onclick={openPromptPreview} disabled={promptLoading} title="查看发送给大模型的完整 Prompt 与估算 Token" aria-label="Prompt"><Icon name="code" size={14} /></button>
          </div>
        </div>
        {#if detail}
          {#if (detail.related?.length ?? 0) > 0}
            <div class="box">
              <h4>同实体关联</h4>
              {#each detail.related ?? [] as r}
                <div class="rel-item small">
                  <div class="row" style="gap:6px;margin-bottom:2px">
                    <span class="tag c-tm">{r.label}</span>
                    <span class="mono muted ellipsis grow" title="{r.key} ({r.resource})">{r.key}</span>
                    <button class="ib sm" onclick={() => jumpToRelated(r)} title="跳转到该关联词条" aria-label="跳转"><Icon name="jump" size={13} /></button>
                  </div>
                  <div class="rel-src">{r.source}</div>
                  <div class="muted" class:none={!r.text}>{r.text ?? '（未翻译）'}</div>
                </div>
              {/each}
            </div>
          {/if}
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
              <h4>英文相同的其他条目 <span class="grow"></span><button class="ib sm box" onclick={syncSiblings} disabled={!draft.trim()} title="同步到全部同原文条目" aria-label="同步到全部"><Icon name="sync" size={13} /></button></h4>
              {#each detail.siblings as s}
                <div class="small"><span class="mono muted">{s.key}</span>{#if s.mod_id !== detail.mod_id}<span class="muted"> · {s.mod}</span>{/if}<br /><span class:none={!s.text} class:diffx={s.text !== draft}>{s.text ?? '（未翻译）'}</span></div>
              {/each}
            </div>
          {/if}
          <div class="box">
            <h4>术语 <span class="grow"></span><button class="ib sm" onclick={() => openAddTerm('')} title="新增术语" aria-label="新增术语"><Icon name="plus" size={13} /></button></h4>
            {#each detail.terms as t}
              <div><b>{t.source}</b> → {t.target}{#if t.forbidden.length}<span class="muted">（不要译成：{t.forbidden.join('、')}）</span>{/if}</div>
            {:else}<div class="muted small">这条原文里没有术语。<a href="#/terms">添加术语</a></div>{/each}
          </div>
          <div class="box">
            <h4>历史</h4>
            {#each detail.history as h}
              <div class="small"><span class="muted">{when(h.at)}</span> {HIST[h.kind] ?? h.kind} <span class="muted">· {h.actor}</span>{#if h.new && !['unit_added', 'source_changed', 'source_removed', 'source_restored'].includes(h.kind)}<div class="muted hist">{h.new}{#if h.new !== draft} <button class="ib sm" onclick={() => { draft = h.new ?? ''; textEl?.focus(); }} title="恢复这一版到输入框" aria-label="恢复"><Icon name="restore" size={12} /></button>{/if}</div>{/if}</div>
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

{#if termDlg}
  <QuickTermModal bind:dlg={termDlg} mod={mod ?? null} saving={termSaving} onClose={() => (termDlg = null)} onSave={saveQuickTerm} />
{/if}

{#if (qtMode === 'popover' || qtMode === 'corner') && qtText}
  <div
    class="qt-float {qtMode === 'popover' ? 'qt-pop' : 'qt-corner'}"
    class:below={qtMode === 'popover' && qtPos?.below}
    style={qtMode === 'popover' && qtPos ? `left:${qtPos.x}px;top:${qtPos.y}px` : ''}
    role="status"
    aria-label="划词即译"
  >
    <div class="row qt-head small">
      <span class="muted ellipsis" style="max-width:46%" title={qtText}>「{qtText}」</span>
      <select class="qt-sel" value={qtProvider} onchange={(e) => setQtProvider((e.currentTarget as HTMLSelectElement).value as QtProvider)} aria-label="划词翻译源">
        {#each ['auto', 'compare', 'bing', 'google', 'mymemory'] as p}<option value={p}>{QT_PROV_LABEL[p as QtProvider]}</option>{/each}
      </select>
      <label class="row" style="gap:2px;cursor:pointer" title="仅按住 Alt 划词或双击单词触发"><input type="checkbox" bind:checked={qtAltOnly} /><span class="muted">Alt</span></label>
      <span class="grow"></span>
      <button class="ib sm" onclick={cycleQtMode} title="划词显示方式：{QT_MODE_LABEL[qtMode]}（点击切换）" aria-label="切换显示方式"><Icon name="translate" size={13} /></button>
      <button class="ib sm" onclick={clearQuickTranslate} title="关闭" aria-label="关闭"><Icon name="x" size={13} /></button>
    </div>
    {#if qtLoading}
      <div class="muted small">翻译中…</div>
    {:else if qtErr}
      <div class="error small">{qtErr}</div>
    {:else if qtRes}
      {#if qtRes.alts && qtRes.alts.length > 1}
        {#each qtRes.alts as alt}
          <div class="row qt-alt small">
            <span class="pill">{alt.provider}</span>
            <span class="qt-body grow">{alt.text}</span>
            <button class="ib sm" onclick={() => insert(alt.text)} title="插入此译文" aria-label="插入"><Icon name="insert" size={12} /></button>
          </div>
        {/each}
      {:else}
        <div class="qt-body small">{qtRes.text}</div>
      {/if}
      {#if qtRes.dict && qtRes.dict.length > 0}
        <div class="qt-dict small">
          {#each qtRes.dict as d}
            <div class="row" style="gap:4px;flex-wrap:wrap">
              {#if d.pos}<span class="muted">{d.pos}</span>{/if}
              {#each d.meanings as m}
                <button class="qt-m" onclick={() => insert(m)}>{m}</button>
              {/each}
            </div>
          {/each}
        </div>
      {/if}
      <div class="row small" style="gap:4px;margin-top:4px">
        <span class="muted">{qtRes.provider}{qtRes.cached ? ' · 缓存' : ''}</span>
        <span class="grow"></span>
        <button class="ib sm" onclick={() => insert(qtRes!.text)} title="插入译文到光标处" aria-label="插入"><Icon name="insert" size={13} /></button>
        <button class="ib sm" onclick={() => copyText(qtRes!.text, '译文')} title="复制译文" aria-label="复制"><Icon name="copy" size={13} /></button>
        <button class="ib sm" onclick={() => openAddTerm(qtText, qtRes!.text)} title="加入术语库" aria-label="加术语"><Icon name="term-add" size={13} /></button>
      </div>
    {/if}
  </div>
{/if}

{#if concDlg}
  <ConcordanceModal
    bind:query={concQuery}
    loading={concLoading}
    items={concItems}
    onSearch={() => runConcordance()}
    onInsert={(t) => { insert(t); concDlg = false; }}
    onAdopt={(t) => { draft = t; concDlg = false; textEl?.focus(); }}
    onClose={() => (concDlg = false)}
  />
{/if}

{#if briefDlg && mod}
  <ModBriefModal
    modId={mod.id}
    modName={mod.name}
    gameId={briefDlg.game_id}
    initialGameBrief={briefDlg.game_brief}
    defaultGameBrief={briefDlg.default_game_brief}
    initialSteamAppId={briefDlg.steam_appid}
    initialBrief={briefDlg.brief}
    initialWorkshopId={briefDlg.workshop_id}
    onSaved={(hasCustom) => (briefStatus = hasCustom ? 'custom' : hasBuiltinBrief ? 'builtin' : 'none')}
    onClose={() => (briefDlg = null)}
  />
{/if}

{#if assistDlg}
  <AssistModal
    mode={assistMode}
    bind:instruction={assistInst}
    loading={assistLoading}
    err={assistErr}
    res={assistRes}
    onRun={runAssist}
    onAdopt={(t) => { draft = t; assistDlg = false; textEl?.focus(); }}
    onClose={() => (assistDlg = false)}
  />
{/if}

{#if lintRetryDlg}
  <LintRetryModal
    kinds={lintRetryDlg.kinds}
    pick={lintRetryPick}
    llms={lintRetryLlms}
    bind:llm={lintRetryLlm}
    idsCount={lintRetryIds.length}
    onToggle={toggleLintKind}
    onConfirm={confirmLintRetry}
    onClose={() => (lintRetryDlg = null)}
  />
{/if}

{#if promptDlg}
  <PromptModal prompt={promptDlg} onCopy={copyText} onEditBrief={openBriefModal} onClose={() => (promptDlg = null)} />
{/if}

{#if showHelp}
  <ShortcutsModal
    meta={KEY_META}
    {keys}
    {recordingKey}
    {formatCombo}
    onToggleRecord={(id) => (recordingKey = recordingKey === id ? null : (id as KeyAction))}
    onReset={resetKeys}
    onClose={() => { showHelp = false; recordingKey = null; }}
  />
{/if}

<style>
  .ed { height: 100%; display: grid; grid-template-columns: 240px minmax(0, 1fr) 380px; min-height: 0; }
  .ed.nomods { grid-template-columns: minmax(0, 1fr) 380px; }
  .ed.bottom, .ed.compact { grid-template-columns: 240px minmax(0, 1fr); }
  .ed.bottom.nomods, .ed.compact.nomods { grid-template-columns: minmax(0, 1fr); }
  .main-wrap { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
  .main-wrap > .list { flex: 1; }
  .ed.bottom .list { border-right: 0; }
  .h-rz { height: 6px; flex: none; cursor: row-resize; background: var(--panel2); border-top: 1px solid var(--border); border-bottom: 1px solid var(--border); touch-action: none; }
  .h-rz:hover { background: var(--accent-bg); border-color: var(--accent); }
  .detail.bottom { flex: none; display: grid; grid-template-columns: minmax(260px, var(--wb-left, 52%)) 6px minmax(260px, 1fr); gap: 0; padding: 10px 12px; overflow: hidden; background: var(--bg); }
  .detail.bottom.swap .wb-ref { order: 3; }
  .detail.bottom.swap .v-rz { order: 2; }
  .detail.bottom.swap .wb-edit { order: 1; }
  .v-rz { width: 6px; cursor: col-resize; touch-action: none; border-radius: 3px; }
  .v-rz:hover { background: var(--accent-bg); }
  .wb-ref { display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow: hidden; padding: 8px 10px; }
  .wb-edit { display: flex; flex-direction: column; gap: 6px; min-width: 0; min-height: 0; padding: 8px 10px; }
  .wb-meta { flex: none; gap: 6px; }
  .ellipsis { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .wb-ta { flex: 1; min-height: 70px; resize: none; font-size: 14px; }
  .wb-diff { max-height: 60px; overflow: auto; }
  .wb-acts { flex: none; flex-wrap: wrap; margin-top: 2px; }
  .aux-bar { flex: none; gap: 4px; flex-wrap: wrap; border-bottom: 1px solid var(--border); padding-bottom: 6px; margin-bottom: 6px; }
  .aux-chip { display: inline-flex; align-items: center; gap: 3px; border: 1px solid var(--border); background: var(--panel); padding: 1px 7px; border-radius: 99px; font-size: 11px; color: var(--muted); cursor: pointer; }
  .aux-chip:hover { color: var(--text); border-color: color-mix(in srgb, var(--accent) 50%, var(--border)); }
  .aux-chip[aria-pressed='true'] { color: var(--accent); background: var(--accent-bg); border-color: var(--accent); font-weight: 600; }
  .aux-chip.dragging { opacity: .5; }
  .aux-chip.over { box-shadow: -2px 0 0 var(--accent); }
  .grip { color: var(--muted); opacity: .55; cursor: grab; user-select: none; font-size: 11px; }
  .aux-grid { flex: 1; min-height: 0; display: flex; flex-direction: column; gap: 8px; overflow: auto; }
  .aux-grid.row-dir { flex-direction: row; overflow: hidden; }
  .aux-sec { display: flex; flex-direction: column; min-width: 0; border: 1px solid var(--border); border-radius: 6px; background: var(--bg); padding: 6px 8px; }
  .aux-grid.row-dir .aux-sec { flex: 1; min-height: 0; overflow: hidden; }
  .aux-sec.dragging { opacity: .55; border-style: dashed; }
  .aux-sec.over { border-color: var(--accent); box-shadow: 0 0 0 1px var(--accent); }
  .aux-sec-h { flex: none; gap: 4px; font-size: 12px; margin-bottom: 4px; cursor: grab; user-select: none; }
  .aux-sec-body { flex: 1; min-height: 0; overflow: auto; }
  .term-row { display: block; width: 100%; text-align: left; border: 0; background: none; padding: 3px 4px; border-radius: 4px; cursor: pointer; color: inherit; }
  .term-row:hover { background: var(--panel2); }
  .term-tgt { color: var(--info); font-weight: 600; }
  .qt-inline { margin-top: 6px; padding: 6px 8px; border-radius: 6px; border: 1px solid color-mix(in srgb, var(--accent) 35%, var(--border)); background: var(--panel2); display: flex; flex-direction: column; gap: 4px; }
  .qt-float { position: fixed; z-index: 45; width: 340px; max-width: calc(100vw - 24px); padding: 8px 10px; border-radius: 8px; border: 1px solid color-mix(in srgb, var(--accent) 45%, var(--border)); background: var(--panel); color: var(--text); box-shadow: 0 10px 28px rgba(0, 0, 0, .32); display: flex; flex-direction: column; gap: 4px; }
  .qt-pop { transform: translateY(-100%); }
  .qt-pop.below { transform: none; }
  .qt-corner { right: 16px; bottom: 56px; }
  .qt-head { gap: 6px; align-items: center; }
  .qt-sel { font-size: 11px; padding: 1px 4px; border-radius: 4px; border: 1px solid var(--border); background: var(--bg); color: var(--muted); }
  .qt-body { white-space: pre-wrap; word-break: break-word; line-height: 1.45; }
  .qt-alt { gap: 6px; align-items: baseline; }
  .qt-dict { display: flex; flex-direction: column; gap: 3px; border-top: 1px dashed var(--border); padding-top: 4px; margin-top: 2px; }
  .qt-m { border: 1px solid var(--border); background: var(--bg); color: var(--text); border-radius: 4px; padding: 0 5px; font-size: 11px; cursor: pointer; }
  .qt-m:hover { border-color: var(--accent); color: var(--accent); }
  .rich-prev { padding: 4px 8px; border-radius: 5px; background: var(--panel2); border: 1px dashed var(--border); line-height: 1.4; word-break: break-word; }
  .rich-b { font-weight: 700; }
  .rich-i { font-style: italic; }
  .note-in { padding: 3px 8px; font-size: 11px; color: var(--muted); background: var(--bg); }
  .note-in:focus { color: var(--text); }
  .seg { display: inline-flex; }
  .seg .btn { border-radius: 0; margin-left: -1px; }
  .seg .btn:first-child { border-radius: 6px 0 0 6px; margin-left: 0; }
  .seg .btn:last-child { border-radius: 0 6px 6px 0; }
  .chip.excl { border-style: dashed; }
  .mods { border-right: 1px solid var(--border); overflow: auto; background: var(--panel); }
  .ws-bar { padding: 6px 10px; border-bottom: 1px solid var(--border); background: var(--accent-bg); font-size: 12px; gap: 6px; }
  .ws-tag { color: var(--accent); font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ws-clr { border: 1px solid var(--border); background: var(--panel); color: var(--muted); border-radius: 5px; padding: 1px 7px; font-size: 11px; cursor: pointer; }
  .ws-clr:hover { color: var(--text); border-color: var(--accent); }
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
  .st-reviewed { background: var(--ok-bg); color: var(--ok); }
  .st-final { background: var(--final-bg); color: var(--final); }
  .st-needs_review { background: var(--warn-bg); color: var(--warn); }
  .st-obsolete { background: var(--panel2); color: var(--muted); }
  a { color: var(--accent); }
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
  .accent-link { color: var(--accent) !important; text-decoration: none; font-weight: 600; }
  .rel-item { padding: 6px 8px; border: 1px solid var(--border); border-radius: 6px; margin-bottom: 6px; background: var(--bg); }
  .rel-item:last-child { margin-bottom: 0; }
  .rel-src { color: var(--text); white-space: pre-wrap; word-break: break-word; margin-bottom: 2px; }
  .more-wrap { position: relative; display: inline-block; }
  .more-scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 19; cursor: default; }
  .more-menu { position: absolute; right: 0; top: calc(100% + 4px); z-index: 20; min-width: 170px; padding: 4px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); box-shadow: 0 8px 24px rgba(0, 0, 0, .24); display: flex; flex-direction: column; gap: 2px; }
  .more-menu button { display: flex; justify-content: space-between; align-items: center; gap: 12px; width: 100%; border: 0; background: transparent; color: var(--text); padding: 6px 8px; border-radius: 5px; font-size: 12px; cursor: pointer; text-align: left; }
  .more-menu button:hover { background: var(--panel2); }
  .mob-bar { display: none; }

  @media (max-width: 768px) {
    .ed { display: flex !important; flex-direction: column; }
    aside.mods, .h-rz, .v-rz, .seg, .head, .pick, .cell.base, .k { display: none !important; }
    .main-wrap { width: 100%; height: 100%; }
    .filters { flex-wrap: nowrap; overflow-x: auto; gap: 6px; padding: 6px 8px; -webkit-overflow-scrolling: touch; }
    .filters .search { min-width: 120px; width: 140px; flex: none; }
    .ed:not(.mob-editing) section.detail { display: none !important; }
    .ed.mob-editing section.list { display: none !important; }
    .ed.mob-editing section.detail.bottom {
      display: flex !important;
      flex-direction: column;
      height: 100% !important;
      flex: 1;
      overflow-y: auto;
      padding: 8px;
      gap: 8px;
    }
    .mob-bar { display: flex; flex: none; padding-bottom: 4px; border-bottom: 1px solid var(--border); }
    .wb-ref, .wb-edit { width: 100% !important; flex: none !important; min-height: auto; }
    .wb-ta { min-height: 110px; font-size: 15px; }
    .wb-acts { gap: 8px; flex-wrap: wrap; }
    .wb-acts .ib { width: 36px; height: 36px; }
    .aux-grid { max-height: 36vh; }
    .line { padding: 0 10px; gap: 8px; }
  }
</style>
