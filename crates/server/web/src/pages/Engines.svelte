<script lang="ts">
  // 翻译引擎：分组选择、OpenAI 兼容厂商预设胶囊、/models 主动探测、单/批量测活与占位符试翻校验。
  import { api } from '../lib/api';
  import { app, go, toast } from '../lib/app.svelte';
  import { t, tr } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import {
    wan,
    type EngineError,
    type EngineKind,
    type EngineRow,
    type ModelInfo,
    type PingModelsResponse,
    type PingResult,
    type ProbeModelsResponse,
  } from '../lib/types';
  import {
    DEFAULT_TEST_SAMPLE,
    KIND_NAME,
    LLM_SERVICES,
    PRESETS,
    PROMPT_PRESETS,
    advise,
    isLocal,
    localServiceOf,
    nextReset,
    normalizeBaseUrl,
    presetsFor,
    type Preset,
    type RecRegion,
  } from '../lib/engines';

  type Data = {
    configured: boolean;
    path: string;
    month: string;
    ollama: boolean;
    ollama_models?: number | null;
    lmstudio: boolean;
    lmstudio_models?: number | null;
    items: EngineRow[];
  };

  let data = $state<Data | null>(null);
  let loadErr = $state('');
  let checkingLocal = $state(false);

  async function reload() {
    try {
      data = await api.get<Data>('/api/engines');
      loadErr = '';
    } catch (e) {
      loadErr = (e as Error).message;
    }
  }

  async function refreshLocal() {
    checkingLocal = true;
    try {
      const r = await api.get<{
        ollama: boolean;
        ollama_models?: number | null;
        lmstudio: boolean;
        lmstudio_models?: number | null;
      }>('/api/engines/local-status');
      if (data) {
        data.ollama = r.ollama;
        data.ollama_models = r.ollama_models ?? null;
        data.lmstudio = r.lmstudio;
        data.lmstudio_models = r.lmstudio_models ?? null;
      }
      const found = [
        r.ollama && (r.ollama_models != null ? `Ollama (${r.ollama_models} 个模型)` : 'Ollama'),
        r.lmstudio && (r.lmstudio_models != null ? `LM Studio (${r.lmstudio_models} 个模型)` : 'LM Studio'),
      ].filter(Boolean);
      toast(found.length ? `已检测到本机服务：${found.join('、')}` : '未检测到本机 Ollama (11434) 或 LM Studio (1234)');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      checkingLocal = false;
    }
  }

  $effect(() => {
    void app.version;
    reload();
  });

  const items = $derived(data?.items ?? []);
  const mtList = $derived(items.filter((e) => !e.llm));
  const llmList = $derived(items.filter((e) => e.llm));
  const usedTotal = $derived(items.reduce((a, e) => a + e.used, 0));
  const tokensTotal = $derived(items.reduce((a, e) => a + (e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0), 0));

  function fmtTok(n: number): string {
    if (n >= 1_000_000) return (n / 1_000_000).toFixed(2) + 'M';
    if (n >= 1_000) return (n / 1_000).toFixed(1) + 'k';
    return String(n);
  }

  // ── 行状态 ──
  type Pill = { cls: string; text: string; tip?: string; fix?: boolean };
  function pill(e: EngineRow): Pill {
    if (!e.enabled) return { cls: '', text: t('common.disabled') };
    if (e.exhausted) return { cls: 'warn', text: tr(`本月用完 · ${nextReset()}恢复`, `Exhausted · resets ${nextReset()}`), tip: e.exhausted_note ?? undefined };
    if (e.kind === 'openai' && isLocal(e.base_url)) {
      const svc = localServiceOf(e.base_url);
      if (svc === 'ollama' && data && !data.ollama) return { cls: '', text: t('engines.statusDisconnected'), tip: tr('本机 Ollama (11434) 未运行', 'Local Ollama (11434) is not running') };
      if (svc === 'lmstudio' && data && !data.lmstudio) return { cls: '', text: t('engines.statusDisconnected'), tip: tr('本机 LM Studio (1234) 未运行', 'Local LM Studio (1234) is not running') };
    }
    if (e.error) {
      return {
        cls: 'bad',
        text: e.error.label,
        tip: advise(e.error.code, isLocal(e.base_url), e.error.advice) || e.error.detail,
        fix: true,
      };
    }
    if (e.limit && e.used / e.limit > 0.9) {
      return { cls: 'warn', text: t('engines.statusNearLimit'), tip: tr(`本月还剩 ${wan(Math.max(e.limit - e.used, 0))} 字`, `${Math.max(e.limit - e.used, 0)} chars left this month`) };
    }
    return { cls: 'ok', text: t('engines.statusAvailable') };
  }

  function sub(e: EngineRow) {
    if (e.kind === 'openai') {
      return [e.model, isLocal(e.base_url) ? t('common.local') : hostOf(e.base_url)].filter(Boolean).join(' · ');
    }
    return [KIND_NAME[e.kind], e.region].filter(Boolean).join(' · ');
  }

  function hostOf(u: string | null) {
    try { return u ? new URL(u).host : ''; } catch { return ''; }
  }

  async function toggle(e: EngineRow) {
    try {
      await api.put(`/api/engines/${e.id}`, { enabled: !e.enabled });
      e.enabled = !e.enabled;
    } catch (err) {
      toast((err as Error).message);
    }
  }

  // ── 拖动排序（各列内部）──
  let dragId = $state<string | null>(null);
  let overId = $state<string | null>(null);
  async function drop(target: EngineRow) {
    const from = dragId;
    dragId = overId = null;
    if (!from || from === target.id) return;
    const list = items.map((e) => e.id);
    const a = list.indexOf(from), b = list.indexOf(target.id);
    list.splice(a, 1);
    list.splice(b, 0, from);
    if (data) data.items = list.map((id) => items.find((e) => e.id === id)!);
    try {
      await api.post('/api/engines/order', { ids: list });
    } catch (err) {
      toast((err as Error).message);
      reload();
    }
  }

  // ── 右侧编辑栏 ──
  type Form = {
    id: string; kind: EngineKind; isNew: boolean; preset?: Preset;
    enabled: boolean; limit: string; region: string; model: string; base_url: string; json_mode: boolean;
    auth_header: string; thinking: string; system_prompt: string;
    min_interval_ms: string; max_batch: string;
    key: string; secret: string; keyHint: string | null; secretHint: string | null;
    reuseFromId?: string | null;
  };
  type TestResultState = {
    ok: boolean;
    text?: string;
    ms?: number;
    placeholders_checked?: number;
    placeholders_ok?: boolean;
    placeholder_warning?: string | null;
    code?: string;
    label?: string;
    advice?: string;
    detail?: string;
  };

  let picking = $state(false);
  let recRegion = $state<RecRegion>(
    typeof localStorage !== 'undefined' && localStorage.getItem('unilang.recRegion') === 'cn' ? 'cn' : 'global'
  );
  function setRecRegion(r: RecRegion) {
    recRegion = r;
    if (typeof localStorage !== 'undefined') localStorage.setItem('unilang.recRegion', r);
  }
  const llmPresets = $derived(presetsFor('llm', recRegion));
  const mtPresets = $derived(presetsFor('mt', recRegion));
  let form = $state<Form | null>(null);
  let sample = $state(DEFAULT_TEST_SAMPLE);
  let testing = $state(false);
  let result = $state<TestResultState | null>(null);
  let saving = $state(false);
  let quickEnabling = $state<string | null>(null);

  async function quickEnableLocal(p: Preset) {
    if (!p.localService || quickEnabling) return;
    quickEnabling = p.id;
    try {
      const base_url = p.base_url ?? (p.localService === 'ollama' ? 'http://127.0.0.1:11434/v1' : 'http://127.0.0.1:1234/v1');
      const r = await api.post<{ models?: ModelInfo[]; error?: EngineError }>('/api/engines/models', { base_url });
      const first = r.models?.find((m) => !m.reasoning)?.id ?? r.models?.[0]?.id;
      if (!first) {
        toast(`${p.name} 在线但未检测到已加载模型，请先在本地加载一个模型`);
        startNew(p);
        return;
      }
      const id = items.some((x) => x.id === p.id) ? `${p.id}-${Date.now().toString(36).slice(-3)}` : p.id;
      await api.put(`/api/engines/${encodeURIComponent(id)}`, {
        kind: 'openai',
        enabled: true,
        base_url,
        model: first,
        json_mode: true,
      });
      toast(`已一键启用 ${p.name}（${first}）`);
      picking = false;
      form = null;
      await reload();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      quickEnabling = null;
    }
  }

  // ── OpenAI 主动探测与测活状态 ──
  let customMode = $state(false);
  let customAuthHeader = $state(false);
  let normHint = $state('');
  let probing = $state(false);
  let probedModels = $state<ModelInfo[]>([]);
  let probeMeta = $state<{ total: number; filtered: number } | null>(null);
  let probeDegraded = $state<string | null>(null);
  let probeErr = $state<EngineError | null>(null);
  let comboOpen = $state(false);
  let pingMap = $state<Record<string, PingResult>>({});
  let pingingModels = $state<Record<string, boolean>>({});
  let batchPinging = $state(false);
  let lastAutoProbed = $state('');

  function resetProbeState() {
    normHint = '';
    probing = false;
    probedModels = [];
    probeMeta = null;
    probeDegraded = null;
    probeErr = null;
    comboOpen = false;
    pingMap = {};
    pingingModels = {};
    batchPinging = false;
    lastAutoProbed = '';
  }

  const filteredModels = $derived.by(() => {
    const q = form?.model.trim().toLowerCase() ?? '';
    if (!q) return probedModels;
    // 如果输入框刚好等于某个已选模型名，仍展示全部方便切换
    if (probedModels.some((m) => m.id.toLowerCase() === q)) return probedModels;
    return probedModels.filter((m) => m.id.toLowerCase().includes(q));
  });

  const presetOf = (e: EngineRow) => {
    if (e.kind !== 'openai') return PRESETS.find((p) => p.kind === e.kind);
    const svc = localServiceOf(e.base_url);
    if (svc === 'ollama') return PRESETS.find((p) => p.id === 'ollama');
    if (svc === 'lmstudio') return PRESETS.find((p) => p.id === 'lmstudio');
    if (e.base_url?.includes('deepseek.com')) return PRESETS.find((p) => p.id === 'deepseek');
    if (e.base_url?.includes('siliconflow.cn')) return PRESETS.find((p) => p.id === 'siliconflow');
    if (e.base_url?.includes('askdiandian.com')) return PRESETS.find((p) => p.id === 'dots');
    return PRESETS.find((p) => p.id === 'openai');
  };

  function edit(e: EngineRow) {
    picking = false;
    resetProbeState();
    result = e.error
      ? { ok: false, code: e.error.code, label: e.error.label, advice: e.error.advice, detail: e.error.detail }
      : null;
    const base = e.base_url ?? '';
    const ah = e.auth_header ?? '';
    customMode = e.kind === 'openai' && !LLM_SERVICES.some((s) => s.base_url === normalizeBaseUrl(base));
    customAuthHeader = !!ah && ah !== 'api-key' && ah !== 'x-api-key';
    form = {
      id: e.id, kind: e.kind, isNew: false, preset: presetOf(e), enabled: e.enabled,
      limit: e.limit ? String(e.limit) : '', region: e.region ?? '', model: e.model ?? '', base_url: base,
      json_mode: e.json_mode ?? true, auth_header: ah, thinking: e.thinking ?? '', system_prompt: e.system_prompt ?? '',
      min_interval_ms: e.min_interval_ms ? String(e.min_interval_ms) : '', max_batch: e.max_batch ? String(e.max_batch) : '',
      key: '', secret: '', keyHint: e.key_hint, secretHint: e.secret_hint,
    };
    if (e.kind === 'openai' && isLocal(base)) {
      void probeModels(false);
    }
  }

  function freeId(base: string) {
    let id = base, n = 2;
    while (items.some((e) => e.id === id)) id = `${base}-${n++}`;
    return id;
  }

  function startNew(p: Preset) {
    picking = false;
    resetProbeState();
    result = null;
    const base = p.base_url ?? '';
    const ah = p.auth_header ?? '';
    customMode = p.id === 'openai';
    customAuthHeader = !!ah && ah !== 'api-key' && ah !== 'x-api-key';
    form = {
      id: freeId(p.id), kind: p.kind, isNew: true, preset: p, enabled: true,
      limit: p.monthly ? String(p.monthly) : '', region: p.region ?? '', model: p.model ?? '', base_url: base,
      json_mode: true, auth_header: ah, thinking: p.thinking ?? '', system_prompt: '', min_interval_ms: '', max_batch: '', key: '', secret: '', keyHint: null, secretHint: null, reuseFromId: null,
    };
    if (p.kind === 'openai' && p.localService) {
      void probeModels(false);
    }
  }

  /** 复用已有 OpenAI 引擎的 Base URL 与 Key，快速添加第二个模型。 */
  function duplicateWithSameKey(e: EngineRow) {
    picking = false;
    resetProbeState();
    result = null;
    const base = e.base_url ?? '';
    const ah = e.auth_header ?? '';
    customMode = !LLM_SERVICES.some((s) => s.base_url === normalizeBaseUrl(base));
    customAuthHeader = !!ah && ah !== 'api-key' && ah !== 'x-api-key';
    form = {
      id: freeId(e.id), kind: 'openai', isNew: true, preset: presetOf(e), enabled: true,
      limit: e.limit ? String(e.limit) : '', region: '', model: '', base_url: base,
      json_mode: e.json_mode ?? true, auth_header: ah, thinking: e.thinking ?? '', system_prompt: e.system_prompt ?? '',
      min_interval_ms: e.min_interval_ms ? String(e.min_interval_ms) : '', max_batch: e.max_batch ? String(e.max_batch) : '',
      key: '', secret: '', keyHint: e.key_hint, secretHint: null,
      reuseFromId: e.id,
    };
    toast(`已复用「${e.id}」的接口地址与密钥，选择新模型即可保存`);
    void probeModels(true);
  }

  function close() {
    form = null;
    picking = false;
    result = null;
    resetProbeState();
  }

  const trimStr = (v: unknown) => (v == null ? '' : String(v)).trim();

  function body(f: Form) {
    const lim = trimStr(f.limit);
    const b: Record<string, unknown> = {
      enabled: f.enabled,
      limit_set: true,
      monthly_chars: lim ? Number(lim) : null,
    };
    if (f.isNew) b.kind = f.kind;
    if (needsRegion(f)) b.region = f.region;
    if (f.kind === 'openai') {
      Object.assign(b, {
        model: trimStr(f.model),
        base_url: normalizeBaseUrl(trimStr(f.base_url)),
        json_mode: f.json_mode,
        auth_header: trimStr(f.auth_header),
        thinking: trimStr(f.thinking),
        system_prompt: trimStr(f.system_prompt),
        min_interval_ms: Number(trimStr(f.min_interval_ms)) || 0,
        max_batch: Number(trimStr(f.max_batch)) || 0,
      });
    }
    if (trimStr(f.key)) b.key = trimStr(f.key);
    else if (f.isNew && f.reuseFromId) b.reuse_key_from = f.reuseFromId;
    if (trimStr(f.secret)) b.secret = trimStr(f.secret);
    return b;
  }

  const needsRegion = (f: Form) => f.kind === 'microsoft' || f.kind === 'tencent';
  const needsSecret = (f: Form) => f.kind === 'tencent' || f.kind === 'baidu';
  const keyless = (f: Form) => f.kind === 'openai' && isLocal(f.base_url);
  const limitBad = (f: Form) => {
    const s = trimStr(f.limit);
    return !!s && !(Number(s) >= 0);
  };
  const missing = (f: Form) => {
    if (!/^[A-Za-z0-9_-]{1,40}$/.test(f.id)) return tr('名称只能用字母、数字、- 和 _', 'Name may only contain letters, digits, - and _');
    if (f.kind === 'openai' && (!f.base_url.trim() || !f.model.trim())) return tr('请填接口地址和模型名', 'Base URL and Model are required');
    if (!keyless(f) && !f.key.trim() && !f.keyHint) return tr('请填 ', 'Required: ') + (f.preset?.keyLabel ?? 'API Key');
    if (needsSecret(f) && !f.secret.trim() && !f.secretHint) return tr('请填 ', 'Required: ') + (f.preset?.secretLabel ?? 'Secret');
    if (limitBad(f)) return tr('上限要填数字', 'Limit must be a number');
    return '';
  };

  function activeServiceId(f: Form): string {
    if (customMode) return 'custom';
    const norm = normalizeBaseUrl(f.base_url);
    return LLM_SERVICES.find((s) => s.base_url === norm)?.id ?? 'custom';
  }

  function pickService(id: string) {
    if (!form) return;
    resetProbeState();
    result = null;
    if (id === 'custom') {
      customMode = true;
      return;
    }
    const s = LLM_SERVICES.find((x) => x.id === id);
    if (!s) return;
    customMode = false;
    form.base_url = s.base_url;
    form.model = s.model;
    form.auth_header = s.auth_header ?? '';
    form.thinking = s.thinking ?? '';
    customAuthHeader = !!form.auth_header && form.auth_header !== 'api-key' && form.auth_header !== 'x-api-key';
    if (s.local) {
      void probeModels(false);
    }
  }

  function onBaseUrlBlur() {
    if (!form || form.kind !== 'openai') return;
    const raw = form.base_url.trim();
    if (!raw) return;
    const norm = normalizeBaseUrl(raw);
    if (norm !== raw) {
      form.base_url = norm;
      normHint = `已自动剥离冗余后缀 → ${norm}`;
    }
    maybeAutoProbe();
  }

  function maybeAutoProbe() {
    if (!form || form.kind !== 'openai' || probing) return;
    const norm = normalizeBaseUrl(form.base_url);
    if (!norm) return;
    const hasCred = isLocal(norm) || !!form.key.trim() || !!form.keyHint || !!form.reuseFromId;
    if (!hasCred) return;
    const sig = `${norm}|${form.key.trim() ? 'k' : (form.reuseFromId ?? (form.isNew ? '' : form.id))}`;
    if (sig === lastAutoProbed) return;
    lastAutoProbed = sig;
    void probeModels(false);
  }

  function pingBadge(pr: PingResult): { cls: string; text: string } {
    if (pr.ok) return { cls: 'ok', text: `✅ ${pr.ms ?? 0} ms` };
    if (pr.error?.code === 'timeout') return { cls: 'warn', text: '⏳ 超时' };
    if (pr.error?.code === 'auth' || pr.error?.code === 'not_found' || pr.error?.code === 'server') {
      return { cls: 'bad', text: '❌ 无权限或渠道不可用' };
    }
    return { cls: 'bad', text: `❌ ${pr.error?.label ?? '不可用'}` };
  }

  function activeService(f: Form) {
    if (customMode) return undefined;
    const norm = normalizeBaseUrl(f.base_url);
    return LLM_SERVICES.find((s) => s.base_url === norm);
  }

  function probeAdvice(err: EngineError, baseUrl: string): string {
    if (err.advice) {
      return err.advice;
    }
    switch (err.code) {
      case 'auth':
        return tr(
          '拉取 /models 鉴权失败（401/403）：请检查 API Key 或请求头；若该中转站限制了 /models，仍可手动输入模型名并点「测活」。',
          'Auth failed on /models (401/403). Check your API Key or auth header, or enter the model ID manually and click Ping.',
        );
      case 'not_found':
      case 'client':
        return tr(
          '该服务商未提供标准 /models 列表：请直接手动输入模型名，并点击右侧「测活」或下方「试翻校验」。',
          'Provider does not expose a standard /models list. Enter the model ID manually and click Ping.',
        );
      case 'network':
        return isLocal(baseUrl)
          ? tr('本地服务未启动或端口不对，请先启动再试。', 'Local service is not running or port is wrong.')
          : tr('无法连接到接口地址，请检查 Base URL、网络或代理设置；也可先手动输入模型名。', 'Cannot reach Base URL. Check URL, network, or proxy.');
      default:
        return advise(err.code, isLocal(baseUrl), err.advice) || err.detail || '';
    }
  }

  async function probeModels(openDropdown = true) {
    if (!form || form.kind !== 'openai') return;
    const raw = form.base_url.trim();
    if (!raw) {
      toast('请先填写接口地址（Base URL）');
      return;
    }
    probing = true;
    probeErr = null;
    probeDegraded = null;
    try {
      const r = await api.post<ProbeModelsResponse>('/api/engines/models', {
        id: form.isNew ? (form.reuseFromId ?? undefined) : form.id,
        base_url: raw,
        key: form.key.trim() || undefined,
        auth_header: form.auth_header.trim(),
      });
      if (!r.ok) {
        probeErr = r.error ?? { code: 'bad', label: '拉取失败', detail: '未知错误' };
        return;
      }
      if (r.resolved_base_url && r.resolved_base_url !== form.base_url.trim()) {
        form.base_url = r.resolved_base_url;
        normHint = `已自动归一化地址 → ${r.resolved_base_url}`;
      }
      if (r.degraded) {
        probedModels = [];
        probeMeta = null;
        probeDegraded = r.warning ?? '该服务商未开放 /models 列表，请直接手动输入模型名。';
        return;
      }
      probedModels = r.models ?? [];
      probeMeta = { total: r.total_raw ?? probedModels.length, filtered: r.filtered_out ?? 0 };
      if (!form.model.trim() && probedModels.length > 0) {
        form.model = probedModels[0].id;
      }
      if (openDropdown && probedModels.length > 0) {
        comboOpen = true;
      }
    } catch (e) {
      probeErr = { code: 'network', label: '拉取失败', detail: (e as Error).message };
    } finally {
      probing = false;
    }
  }

  async function pingOne(modelId: string) {
    if (!form || !modelId.trim()) return;
    const m = modelId.trim();
    pingingModels = { ...pingingModels, [m]: true };
    try {
      const r = await api.post<PingModelsResponse>('/api/engines/ping', {
        id: form.isNew ? (form.reuseFromId ?? undefined) : form.id,
        base_url: form.base_url,
        key: form.key.trim() || undefined,
        auth_header: form.auth_header.trim(),
        models: [m],
      });
      if (r.resolved_base_url && r.resolved_base_url !== form.base_url.trim()) {
        form.base_url = r.resolved_base_url;
        normHint = `已自动归一化地址 → ${r.resolved_base_url}`;
      }
      const item = r.results?.[0];
      if (item) {
        pingMap = { ...pingMap, [m]: item };
      }
    } catch (e) {
      pingMap = {
        ...pingMap,
        [m]: { model: m, ok: false, error: { code: 'network', label: '测活失败', detail: (e as Error).message } },
      };
    } finally {
      const next = { ...pingingModels };
      delete next[m];
      pingingModels = next;
    }
  }

  async function pingBatch() {
    if (!form) return;
    const targets = filteredModels.slice(0, 5).map((m) => m.id);
    if (targets.length === 0) return;
    batchPinging = true;
    const busy = { ...pingingModels };
    for (const m of targets) busy[m] = true;
    pingingModels = busy;
    try {
      const r = await api.post<PingModelsResponse>('/api/engines/ping', {
        id: form.isNew ? (form.reuseFromId ?? undefined) : form.id,
        base_url: form.base_url,
        key: form.key.trim() || undefined,
        auth_header: form.auth_header.trim(),
        models: targets,
      });
      if (r.resolved_base_url && r.resolved_base_url !== form.base_url.trim()) {
        form.base_url = r.resolved_base_url;
        normHint = `已自动归一化地址 → ${r.resolved_base_url}`;
      }
      const nextMap = { ...pingMap };
      for (const item of r.results ?? []) {
        nextMap[item.model] = item;
      }
      pingMap = nextMap;
    } catch (e) {
      toast((e as Error).message);
    } finally {
      const nextBusy = { ...pingingModels };
      for (const m of targets) delete nextBusy[m];
      pingingModels = nextBusy;
      batchPinging = false;
    }
  }

  async function test() {
    if (!form) return;
    testing = true;
    result = null;
    try {
      const r = await api.post<{
        ok: boolean;
        text?: string;
        ms?: number;
        placeholders_checked?: number;
        placeholders_ok?: boolean;
        placeholder_warning?: string | null;
        resolved_base_url?: string | null;
        error?: EngineError;
      }>('/api/engines/test', { id: form.id, text: sample, ...body(form) });
      if (r.resolved_base_url && form.kind === 'openai' && r.resolved_base_url !== form.base_url.trim()) {
        form.base_url = r.resolved_base_url;
        normHint = `已自动归一化地址 → ${r.resolved_base_url}`;
      }
      result = r.ok
        ? {
            ok: true,
            text: r.text,
            ms: r.ms,
            placeholders_checked: r.placeholders_checked,
            placeholders_ok: r.placeholders_ok,
            placeholder_warning: r.placeholder_warning,
          }
        : { ok: false, ...r.error };
    } catch (e) {
      result = { ok: false, label: '失败', detail: (e as Error).message };
    } finally {
      testing = false;
    }
  }

  async function save() {
    if (!form || missing(form)) return;
    saving = true;
    try {
      await api.put(`/api/engines/${form.id}`, body(form));
      toast(form.isNew ? tr(`已添加 ${form.id}`, `Added ${form.id}`) : t('common.saved'));
      close();
      reload();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      saving = false;
    }
  }

  async function remove() {
    if (!form || form.isNew) return;
    if (!confirm(tr(`删除引擎「${form.id}」？\n\n钥匙串里的密钥会保留，以后加回同名引擎可以直接用。`, `Delete engine "${form.id}"?\n\nSaved keychain credentials will be kept for reuse.`))) return;
    try {
      await api.del(`/api/engines/${form.id}`);
      close();
      reload();
    } catch (e) {
      toast((e as Error).message);
    }
  }

  const helpOf = (f: Form) =>
    f.kind === 'openai'
      ? LLM_SERVICES.find((s) => s.base_url === normalizeBaseUrl(f.base_url))?.help ?? f.preset?.help
      : f.preset?.help;

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape') {
      if (comboOpen) {
        comboOpen = false;
      } else if (form || picking) {
        close();
      }
    }
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="page" class:withside={!!form || (picking && items.length > 0)}>
  <div class="row head">
    <h2>{t('engines.title')}</h2>
    {#if items.length}<span class="muted small">{tr(`${data?.month} 已用 ${wan(usedTotal)} 字`, `${data?.month} used ${usedTotal} chars`)}{#if tokensTotal > 0} · {fmtTok(tokensTotal)} tokens{/if}</span>{/if}
    <span class="grow"></span>
    {#if items.length}
      <button class="ib box" disabled={checkingLocal} onclick={refreshLocal} title={checkingLocal ? t('engines.checking') : tr('重新检测本机 Ollama (11434) 与 LM Studio (1234)', 'Rescan local Ollama (11434) & LM Studio (1234)')} aria-label={t('engines.refreshLocal')}>
        <Icon name="refresh" size={14} />
      </button>
      <button class="btn sm pri" onclick={() => { form = null; picking = true; }} title={t('engines.addEngineTitle')}>
        <Icon name="plus" size={14} />
        <span>{tr('添加引擎', 'Add engine')}</span>
      </button>
    {/if}
  </div>

  {#if loadErr}
    <div class="error">{loadErr}</div>
  {:else if !data}
    <div class="muted">{t('common.loading')}</div>
  {:else if items.length === 0}
    <!-- 第一次：空页面说明开箱即用内置免费引擎，并引导按 AI 大模型 / 传统机翻 添加 -->
    <div class="builtin-banner">
      <div>
        <b>{tr('内置免费机翻已就绪（开箱即用）', 'Built-in free MT is ready out of the box')}</b>
        <div class="muted small">{tr('无需填写任何 API Key，现在就能直接翻译（Bing / Google / MyMemory）；添加下方大模型可获得术语库与上下文润色效果。', 'Works immediately with zero API keys (Bing / Google / MyMemory). Add an LLM below for glossary & context-aware quality.')}</div>
      </div>
      <span class="pill ok">{tr('兜底生效中', 'Active fallback')}</span>
    </div>
    <div class="empty-guide">
      <h3>{t('engines.addGuide')}</h3>
      {@render picker()}
      <div class="skip-row">
        <button type="button" class="link muted small" onclick={() => go('#/board')}>
          {t('engines.skipAdd')}
        </button>
      </div>
    </div>
  {:else}
    {#if llmList.length}
      {@render lane(t('engines.laneLlm'), tr('优先使用（支持术语库与语境润色）', 'Primary (glossary & context-aware)'), llmList, '↓')}
    {:else}
      <div class="lane">
        <div class="lane-h"><h3>{t('engines.laneLlm')}</h3></div>
        <button class="btn sm pri" onclick={() => { form = null; picking = true; }}>{t('engines.addLlm')}</button>
      </div>
    {/if}

    <div class="lane">
      <div class="lane-h">
        <h3>{t('engines.laneMt')}</h3>
        <span class="muted tiny">{tr('无可用大模型时自动接管', 'Automatic fallback when no LLM is enabled')}</span>
      </div>
      {#if mtList.length}
        {@render lane('', '', mtList, '↓')}
      {/if}
      <div class="eng builtin-eng">
        <span class="ord">∞</span>
        <div class="nm">
          <b>{tr('内置免费通道', 'Built-in Free Channel')}</b>
          <div class="muted tiny">{tr('Bing 网页版 → Google → MyMemory · 免 Key 开箱即用', 'Bing → Google → MyMemory · Zero-config fallback')}</div>
        </div>
        <span class="st">
          <span class="pill {items.some((x) => x.enabled) ? 'info' : 'ok'}">
            {items.some((x) => x.enabled) ? tr('备用兜底', 'Standby') : tr('兜底生效中', 'Active')}
          </span>
        </span>
      </div>
    </div>
  {/if}
</div>

{#snippet lane(title: string, hint: string, list: EngineRow[], arrow: string)}
  <div class="lane">
    <div class="lane-h"><h3>{title}</h3>{#if hint}<span class="muted tiny">{hint}</span>{/if}</div>
    {#each list as e, i (e.id)}
      {@const p = pill(e)}
      {#if i > 0}<div class="flow">{arrow}</div>{/if}
      <div
        class="eng" class:sel={form?.id === e.id && !form.isNew} class:dim={!e.enabled} class:over={overId === e.id && dragId !== e.id}
        role="button" tabindex="0" draggable="true"
        ondragstart={(ev) => { dragId = e.id; ev.dataTransfer?.setData('text/plain', e.id); }}
        ondragover={(ev) => { if (dragId && list.some((x) => x.id === dragId)) { ev.preventDefault(); overId = e.id; } }}
        ondragleave={() => { if (overId === e.id) overId = null; }}
        ondrop={(ev) => { ev.preventDefault(); drop(e); }}
        ondragend={() => (dragId = overId = null)}
        onclick={() => edit(e)}
        onkeydown={(ev) => { if (ev.key === 'Enter') edit(e); }}
      >
        <span class="grip" title="拖动调整顺序">⋮⋮</span>
        <span class="ord">{i + 1}</span>
        <div class="nm"><b>{e.id}</b><div class="muted tiny">{sub(e)}</div></div>
        <span class="st">
          <span class="pill {p.cls}" title={p.tip}>{p.text}</span>
          {#if p.fix}<button class="ib sm" onclick={(ev) => { ev.stopPropagation(); edit(e); }} title="打开配置排查问题" aria-label="排查"><Icon name="wand" size={13} /></button>{/if}
          {#if e.kind === 'openai'}
            <button class="ib sm" title="复用相同接口地址与密钥，快速添加第二个模型" aria-label="添加模型" onclick={(ev) => { ev.stopPropagation(); duplicateWithSameKey(e); }}><Icon name="plus" size={13} /></button>
          {/if}
        </span>
        <div class="usage" title={e.llm ? `本月请求 ${e.requests ?? 0} 次 · 发送 ${e.used} 字${(e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0) > 0 ? ` · 输入 ${e.prompt_tokens ?? 0} / 输出 ${e.completion_tokens ?? 0} tokens` : ''}` : '本月发送的字数（缓存命中的不算）'}>
          {#if e.kind === 'openai' && isLocal(e.base_url)}
            <span>{(e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0) > 0 ? `${fmtTok((e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0))} tok · ${t('common.local')}` : t('engines.localFree')}</span>
          {:else if e.llm && (e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0) > 0}
            <span>{fmtTok((e.prompt_tokens ?? 0) + (e.completion_tokens ?? 0))} tok</span>
            <span class="tiny">{tr(`入 ${fmtTok(e.prompt_tokens ?? 0)} · 出 ${fmtTok(e.completion_tokens ?? 0)}`, `in ${fmtTok(e.prompt_tokens ?? 0)} · out ${fmtTok(e.completion_tokens ?? 0)}`)}</span>
          {:else}
            <div class="bar" class:full={e.exhausted}><i style="width:{e.limit ? Math.min(100, (e.used * 100) / e.limit) : 0}%"></i></div>
            <span>{wan(e.used)} / {e.limit ? wan(e.limit) : t('engines.unlimited')}</span>
          {/if}
        </div>
        <button class="sw" class:off={!e.enabled} role="switch" aria-checked={e.enabled} aria-label="启用 {e.id}" title={e.enabled ? '点一下关闭' : '点一下启用'} onclick={(ev) => { ev.stopPropagation(); toggle(e); }}></button>
      </div>
    {/each}
  </div>
{/snippet}

{#snippet presetCard(p: Preset)}
  {@const running = p.localService === 'ollama' ? data?.ollama : p.localService === 'lmstudio' ? data?.lmstudio : undefined}
  {@const modelCount = p.localService === 'ollama' ? data?.ollama_models : p.localService === 'lmstudio' ? data?.lmstudio_models : null}
  <div
    class="opt"
    role="button"
    tabindex="0"
    onclick={() => startNew(p)}
    onkeydown={(ev) => { if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); startNew(p); } }}
  >
    <div class="opt-top">
      <span class="pill tag {p.tagCls}">{p.tag}</span>
      {#if p.localService}
        <span class="pill tiny-pill {running ? 'ok' : ''}">
          {running ? (modelCount != null ? tr(`● 在线 · ${modelCount} 个模型`, `● Online · ${modelCount} models`) : t('engines.online')) : t('engines.notDetected')}
        </span>
      {/if}
    </div>
    <b>{p.name}</b>
    <span class="muted small">{p.blurb}</span>
    <div class="opt-foot">
      <span class="muted tiny">{p.needs}</span>
      {#if p.localService}
        {#if running}
          <button
            type="button"
            class="btn sm pri"
            disabled={quickEnabling === p.id}
            onclick={(ev) => { ev.stopPropagation(); quickEnableLocal(p); }}
          >{quickEnabling === p.id ? t('engines.enabling') : t('engines.quickEnable')}</button>
        {:else}
          <button
            type="button"
            class="link tiny"
            disabled={checkingLocal}
            onclick={(ev) => { ev.stopPropagation(); refreshLocal(); }}
          >{checkingLocal ? t('engines.checking') : t('engines.refreshLocal')}</button>
        {/if}
      {/if}
    </div>
  </div>
{/snippet}

{#snippet picker()}
  <div class="rec-bar">
    <div class="row" style="gap:6px;flex-wrap:wrap">
      <span class="muted tiny">{t('engines.recRegion')}</span>
      <button type="button" class="chip" aria-pressed={recRegion === 'global'} onclick={() => setRecRegion('global')}>{t('engines.recGlobal')}</button>
      <button type="button" class="chip" aria-pressed={recRegion === 'cn'} onclick={() => setRecRegion('cn')}>{t('engines.recCn')}</button>
    </div>
    <div class="muted tiny">{recRegion === 'cn' ? t('engines.recHintCn') : t('engines.recHintGlobal')}</div>
  </div>

  <div class="pick-group">
    <div class="row pick-head">
      <span class="pick-title">{t('engines.aiGroup')}</span>
      <span class="grow"></span>
      <button type="button" class="link tiny" disabled={checkingLocal} onclick={refreshLocal}>
        {checkingLocal ? t('engines.checking') : `↻ ${t('engines.refreshLocal')}`}
      </button>
    </div>
    <div class="choose">
      {#each llmPresets as p (p.id)}
        {@render presetCard(p)}
      {/each}
    </div>
  </div>

  <div class="pick-group">
    <div class="row pick-head">
      <span class="pick-title">{t('engines.mtGroup')}</span>
    </div>
    <div class="choose">
      {#each mtPresets as p (p.id)}
        {@render presetCard(p)}
      {/each}
    </div>
  </div>
{/snippet}

{#if picking && items.length > 0 && !form}
  <aside class="drawer">
    <div class="row"><h3 class="grow">{t('engines.addEngine')}</h3><button class="link muted" aria-label={t('common.close')} onclick={close}>✕</button></div>
    {@render picker()}
  </aside>
{/if}

{#if form}
  {@const f = form}
  {@const need = missing(f)}
  {@const currentPing = f.model.trim() ? pingMap[f.model.trim()] : undefined}
  <aside class="drawer">
    <div class="row">
      <h3 class="grow">{f.isNew ? `${t('common.add')} ${f.preset?.name ?? KIND_NAME[f.kind]}` : f.id}</h3>
      {#if f.isNew}<button class="link muted small" onclick={() => { form = null; picking = true; resetProbeState(); }}>{t('engines.backToPick')}</button>{/if}
      <button class="link muted" aria-label={t('common.close')} onclick={close}>✕</button>
    </div>

    <div class="field">
      <label for="e-id">{t('engines.name')}</label>
      <input id="e-id" class="input" bind:value={form.id} disabled={!f.isNew} />
    </div>

    {#if f.kind === 'openai'}
      <div class="field">
        <span class="flabel">{t('engines.providerPresets')}</span>
        <div class="chips">
          {#each LLM_SERVICES as s (s.id)}
            <button
              type="button"
              class="chip"
              aria-pressed={activeServiceId(f) === s.id}
              onclick={() => pickService(s.id)}
            >{s.label}</button>
          {/each}
          <button
            type="button"
            class="chip"
            aria-pressed={activeServiceId(f) === 'custom'}
            onclick={() => pickService('custom')}
          >{t('engines.custom')}</button>
        </div>
      </div>

      <div class="field">
        <label for="e-url">
          {t('engines.baseUrl')}
          <span class="q" title={tr('支持自动剥离 /chat/completions，缺失 /v1 时探测会自动补齐', 'Auto-strips /chat/completions and appends /v1 when probing')}>?</span>
        </label>
        <input
          id="e-url"
          class="input mono"
          bind:value={form.base_url}
          onblur={onBaseUrlBlur}
          placeholder="https://api.deepseek.com/v1"
        />
        {#if normHint}
          <div class="hint ok-text">{normHint}</div>
        {/if}
      </div>
    {/if}

    {#if f.kind === 'openai' || !keyless(f)}
      <div class="field">
        <label for="e-key">
          {f.preset?.keyLabel ?? 'API Key'}
          {#if keyless(f)}<span class="opt-badge">{t('engines.optional')}</span>{/if}
          {#if f.preset?.keyHint}<span class="q" title={f.preset.keyHint}>?</span>{/if}
        </label>
        <input
          id="e-key"
          class="input mono"
          type="password"
          autocomplete="off"
          bind:value={form.key}
          onblur={maybeAutoProbe}
          placeholder={f.reuseFromId ? tr(`复用「${f.reuseFromId}」的密钥，留空即可`, `Reusing key from "${f.reuseFromId}", leave blank`) : f.keyHint ? tr(`已保存 ••••${f.keyHint}，留空不改`, `Saved ••••${f.keyHint}, leave blank to keep`) : keyless(f) ? tr('本机服务通常可留空', 'Optional for local service') : tr('粘贴密钥', 'Paste API key')}
        />
        {#if helpOf(f)}
          <div class="hint"><a href={helpOf(f)} target="_blank" rel="noreferrer">{t('engines.getKey')}</a></div>
        {/if}
      </div>
    {/if}

    {#if f.kind === 'openai'}
      <div class="field">
        <label for="e-auth-hdr">
          {t('engines.authHeader')}
          <span class="q" title={tr('绝大多数服务使用标准 Authorization: Bearer；Dots / Azure 等平台需要改为 api-key', 'Most providers use Authorization: Bearer; Azure / Dots require api-key')}>?</span>
        </label>
        <div class="row">
          <select
            id="e-auth-hdr"
            class="input"
            value={customAuthHeader ? '__custom__' : f.auth_header}
            onchange={(e) => {
              const v = (e.currentTarget as HTMLSelectElement).value;
              if (v === '__custom__') {
                customAuthHeader = true;
                if (!form!.auth_header || form!.auth_header === 'api-key' || form!.auth_header === 'x-api-key') {
                  form!.auth_header = '';
                }
              } else {
                customAuthHeader = false;
                form!.auth_header = v;
              }
            }}
          >
            <option value="">Authorization: Bearer（标准）</option>
            <option value="api-key">api-key（Dots / Azure）</option>
            <option value="x-api-key">x-api-key</option>
            <option value="__custom__">自定义请求头…</option>
          </select>
          {#if customAuthHeader}
            <input
              class="input mono"
              style="width:150px"
              bind:value={form.auth_header}
              placeholder="如 X-Auth-Token"
              aria-label="自定义认证请求头名"
            />
          {/if}
        </div>
      </div>
    {/if}

    {#if f.kind === 'openai'}
      <div class="field combo-wrap">
        <div class="row" style="margin-bottom:3px">
          <label for="e-model" style="margin:0">{t('engines.model')}</label>
          <span class="grow"></span>
          <button
            type="button"
            class="link tiny"
            disabled={probing || !f.base_url.trim()}
            onclick={() => probeModels(true)}
          >{probing ? t('engines.fetchingModels') : t('engines.fetchModels')}</button>
        </div>
        <div class="row">
          <input
            id="e-model"
            class="input mono grow"
            bind:value={form.model}
            placeholder={activeService(f)?.modelPlaceholder ?? tr('输入或选择对话模型名', 'Enter or select chat model ID')}
            onfocus={() => { if (probedModels.length > 0) comboOpen = true; }}
            oninput={() => { if (probedModels.length > 0) comboOpen = true; }}
          />
          <button
            type="button"
            class="btn sm"
            disabled={!f.model.trim() || !f.base_url.trim() || !!pingingModels[f.model.trim()]}
            onclick={() => pingOne(f.model)}
            title={tr('发送极短请求验证该模型的真实权限与延迟', 'Send a minimal request to verify access & latency')}
          >{pingingModels[f.model.trim()] ? t('engines.pinging') : t('engines.ping')}</button>
        </div>

        {#if activeService(f)?.modelHint}
          <div class="hint warn-box">{activeService(f)?.modelHint}</div>
        {/if}

        {#if currentPing}
          {@const badge = pingBadge(currentPing)}
          <div class="hint">
            <span class={badge.cls}>{badge.text}</span>
            {#if !currentPing.ok}
              <span class="muted"> — {advise(currentPing.error?.code ?? '', isLocal(f.base_url), currentPing.error?.advice) || currentPing.error?.detail}</span>
            {/if}
          </div>
        {/if}

        {#if probeMeta}
          <div class="hint">
            已获取 {probedModels.length} 个对话模型{#if probeMeta.filtered > 0}（已自动过滤 {probeMeta.filtered} 个非对话模型）{/if}
            {#if probedModels.length > 0}
              · <button type="button" class="link tiny" onclick={() => (comboOpen = !comboOpen)}>{comboOpen ? '收起列表' : '展开列表'}</button>
            {/if}
          </div>
        {/if}
        {#if probeDegraded}
          <div class="hint warn-box">{probeDegraded}</div>
        {/if}
        {#if probeErr}
          <div class="hint err-box">
            <b class="bad">{probeErr.label}</b>：{probeAdvice(probeErr, f.base_url)}
          </div>
        {/if}

        {#if comboOpen && probedModels.length > 0}
          <div class="combo-list">
            <div class="combo-head row">
              <span class="muted tiny">匹配 {filteredModels.length} / {probedModels.length}</span>
              <span class="grow"></span>
              <button
                type="button"
                class="link tiny"
                disabled={batchPinging || filteredModels.length === 0}
                onclick={pingBatch}
              >{batchPinging ? '批量测活中…' : `⚡ 批量测活前 ${Math.min(5, filteredModels.length)} 个`}</button>
              <button type="button" class="link muted tiny" onclick={() => (comboOpen = false)}>收起</button>
            </div>
            <div class="combo-scroll">
              {#each filteredModels.slice(0, 80) as m (m.id)}
                {@const pr = pingMap[m.id]}
                <div class="combo-item" class:active={f.model === m.id}>
                  <button
                    type="button"
                    class="combo-pick"
                    onclick={() => { if (form) form.model = m.id; comboOpen = false; }}
                  >
                    <span class="mono m-id" title={m.id}>{m.id}</span>
                    {#if m.reasoning}<span class="pill info tiny-pill">推理·较慢</span>{/if}
                  </button>
                  {#if pr}
                    {@const badge = pingBadge(pr)}
                    <span
                      class="pill {badge.cls} tiny-pill"
                      title={pr.ok ? `响应延迟 ${pr.ms} ms` : (advise(pr.error?.code ?? '', isLocal(f.base_url), pr.error?.advice) || pr.error?.detail)}
                    >
                      {badge.text}
                    </span>
                  {/if}
                  <button
                    type="button"
                    class="link tiny"
                    disabled={!!pingingModels[m.id]}
                    onclick={() => pingOne(m.id)}
                  >{pingingModels[m.id] ? '…' : '测活'}</button>
                </div>
              {:else}
                <div class="muted tiny" style="padding:8px">没有匹配项，可直接按当前输入的模型名使用</div>
              {/each}
            </div>
          </div>
        {/if}
      </div>
    {/if}

    {#if needsSecret(f)}
      <div class="field">
        <label for="e-sec">{f.preset?.secretLabel ?? '第二个密钥'}</label>
        <input id="e-sec" class="input mono" type="password" autocomplete="off" bind:value={form.secret} placeholder={f.secretHint ? `已保存 ••••${f.secretHint}，留空不改` : '粘贴密钥'} />
      </div>
    {/if}
    {#if needsRegion(f)}
      <div class="field">
        <label for="e-reg">{t('engines.region')}<span class="q" title={tr('要和你创建资源时选的地域一致', 'Must match the region where you created the resource')}>?</span></label>
        {#if f.preset?.regions}
          <select id="e-reg" class="input" bind:value={form.region}>
            {#each f.preset.regions as r}<option value={r.value}>{r.label}</option>{/each}
            {#if f.region && !f.preset.regions.some((r) => r.value === f.region)}<option value={f.region}>{f.region}</option>{/if}
          </select>
        {:else}<input id="e-reg" class="input" bind:value={form.region} />{/if}
      </div>
    {/if}
    {#if !keyless(f)}
      <div class="field">
        <label for="e-lim">{t('engines.monthlyLimit')}<span class="q" title={tr('到了就不再调用，交给下一个引擎。留空 = 不限', 'Stops calling this engine when reached and falls back to the next. Blank = unlimited')}>?</span></label>
        <div class="row">
          <input id="e-lim" class="input" style="width:140px" bind:value={form.limit} placeholder={t('engines.unlimited')} inputmode="numeric" />
          <span class="muted small">{tr('字', 'chars')}{#if f.limit && Number(f.limit) >= 10000} · {wan(Number(f.limit))}{/if}</span>
        </div>
      </div>
    {/if}
    {#if f.kind === 'openai'}
      <div class="field">
        <label for="e-think">
          {t('engines.thinking')}
          <span class="q" title={tr('Dots / Qwen3 等默认开启思考的模型，批量翻译时选「关闭思考」可提速 3~5 倍；若上游不支持会自动降级重试', 'Turning off thinking on reasoning models (e.g. Qwen3/Dots) speeds up batch translation 3-5x')}>?</span>
        </label>
        <select id="e-think" class="input" bind:value={form.thinking}>
          <option value="">{tr('默认（不额外传参）', 'Default (no extra param)')}</option>
          <option value="off">{tr('关闭思考（提速省费 · Dots / Qwen3）', 'Off (faster & cheaper · Dots / Qwen3)')}</option>
          <option value="low">{tr('低强度思考 (reasoning_effort: low)', 'Low (reasoning_effort: low)')}</option>
          <option value="medium">{tr('中强度思考 (reasoning_effort: medium)', 'Medium (reasoning_effort: medium)')}</option>
          <option value="high">{tr('高强度思考 (reasoning_effort: high)', 'High (reasoning_effort: high)')}</option>
        </select>
      </div>

      <details class="field" open={!!f.system_prompt.trim()}>
        <summary class="flabel" style="cursor:pointer">{t('engines.customPrompt')}</summary>
        <div class="chips" style="margin:4px 0 6px">
          {#each PROMPT_PRESETS as pp (pp.id)}
            <button
              type="button"
              class="chip"
              aria-pressed={f.system_prompt.trim() === pp.text}
              onclick={() => (form!.system_prompt = pp.text)}
            >{pp.label}</button>
          {/each}
        </div>
        <textarea
          class="input small"
          rows="3"
          bind:value={form.system_prompt}
          placeholder={t('engines.customPrompt')}
          aria-label={t('engines.customPrompt')}
        ></textarea>
      </details>

      <div class="row" style="gap:8px">
        <label class="field grow">
          <span class="flabel">{t('engines.minInterval')}</span>
          <input class="input" type="number" min="0" step="100" bind:value={form.min_interval_ms} placeholder="0" />
        </label>
        <label class="field grow">
          <span class="flabel">{t('engines.maxBatch')}</span>
          <input class="input" type="number" min="1" max="50" bind:value={form.max_batch} placeholder="25" />
        </label>
      </div>

      <label class="row small check">
        <input type="checkbox" bind:checked={form.json_mode} />
        {t('engines.jsonMode')}
        <span class="q" title={tr('部分本地模型或中转站不支持 response_format 时关掉', 'Disable if your local model or relay does not support response_format')}>?</span>
      </label>
    {/if}

    <div class="test">
      <div class="row" style="margin-bottom:5px">
        <span class="tiny muted">{t('engines.testTranslate')}</span>
        <span class="grow"></span>
        {#if sample !== DEFAULT_TEST_SAMPLE}
          <button type="button" class="link tiny" onclick={() => (sample = DEFAULT_TEST_SAMPLE)}>{t('engines.resetSample')}</button>
        {/if}
      </div>
      <div class="row">
        <input class="input mono" bind:value={sample} aria-label={t('engines.testTranslate')} />
        <button type="button" class="btn sm" disabled={testing} onclick={test}>{testing ? t('engines.testing') : t('engines.testTranslate')}</button>
      </div>
      {#if result}
        {#if result.ok}
          <div class="small res">
            <div><span class="ok">●</span> {result.text} <span class="muted tiny">· {result.ms ?? 0} ms</span></div>
            {#if (result.placeholders_checked ?? 0) > 0}
              {#if result.placeholders_ok}
                <div class="tiny ok" style="margin-top:3px">✓ 占位符校验通过（完整保留 {result.placeholders_checked} 处标签/变量）</div>
              {:else}
                <div class="tiny bad" style="margin-top:3px">⚠ 占位符受损：{result.placeholder_warning}</div>
              {/if}
            {/if}
          </div>
        {:else}
          {@const tip = advise(result.code ?? '', isLocal(f.base_url), result.advice)}
          <div class="small res">
            <span class="bad">● {result.label}</span>
            {#if tip}<div class="muted tiny" style="margin-top:2px">{tip}</div>{/if}
            {#if result.detail}<div class="tiny dim" title={result.detail}>{result.detail}</div>{/if}
          </div>
        {/if}
      {/if}
    </div>

    <span class="grow"></span>
    <div class="row">
      {#if !f.isNew}<button class="link small danger" onclick={remove}>{t('common.delete')}</button>{/if}
      {#if !f.isNew && f.kind === 'openai'}
        {@const orig = items.find((x) => x.id === f.id)}
        {#if orig}
          <button type="button" class="link small" onclick={() => duplicateWithSameKey(orig)}>{t('engines.dupModel')}</button>
        {/if}
      {/if}
      <span class="grow"></span>
      {#if need}<span class="muted tiny">{need}</span>{/if}
      <button class="btn" onclick={close}>{t('common.cancel')}</button>
      <button class="btn pri" disabled={!!need || saving} onclick={save}>{f.isNew ? t('common.add') : t('common.save')}</button>
    </div>
  </aside>
{/if}

<style>
  .page.withside { padding-right: 460px; }
  .head { margin-bottom: 4px; }
  .head h2 { margin: 0; }
  h3 { font-size: 13px; margin: 0; }
  .small { font-size: 12px; } .tiny { font-size: 11px; }
  .lane { margin-top: 16px; max-width: 980px; }
  .lane-h { display: flex; align-items: baseline; gap: 8px; margin-bottom: 6px; }
  .eng { display: grid; grid-template-columns: 14px 22px minmax(120px, 1.2fr) minmax(0, 1.6fr) 130px 28px; gap: 10px; align-items: center; padding: 8px 10px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); cursor: pointer; }
  .eng:hover { border-color: color-mix(in srgb, var(--accent) 50%, var(--border)); }
  .eng.sel { border-color: var(--accent); background: var(--accent-bg); }
  .eng.dim .nm, .eng.dim .usage { opacity: .55; }
  .eng.over { box-shadow: 0 -2px 0 var(--accent); }
  .grip { color: var(--muted); cursor: grab; font-size: 12px; opacity: .6; }
  .ord { width: 20px; height: 20px; border-radius: 50%; background: var(--panel2); display: grid; place-items: center; font-size: 11px; color: var(--muted); }
  .nm { min-width: 0; } .nm b { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .st { display: flex; gap: 6px; align-items: center; min-width: 0; }
  .flow { height: 14px; margin-left: 43px; border-left: 1px dashed var(--border); font-size: 11px; color: var(--muted); padding-left: 8px; line-height: 14px; opacity: .8; }
  .usage { display: flex; flex-direction: column; gap: 3px; } .usage span { font-size: 11px; color: var(--muted); text-align: right; }
  .bar.full > i { background: var(--warn); }
  .pill { background: var(--panel2); color: var(--muted); font-size: 11px; }
  .pill.ok { background: var(--ok-bg); color: var(--ok); } .pill.warn { background: var(--warn-bg); color: var(--warn); }
  .pill.bad { background: var(--danger-bg); color: var(--danger); } .pill.info { background: var(--info-bg); color: var(--info); }
  .tiny-pill { font-size: 10px; padding: 0 6px; line-height: 16px; }
  .sw { width: 28px; height: 16px; border-radius: 99px; background: var(--ok); position: relative; border: 0; padding: 0; cursor: pointer; }
  .sw::after { content: ''; position: absolute; right: 2px; top: 2px; width: 12px; height: 12px; border-radius: 50%; background: #fff; }
  .sw.off { background: var(--border); } .sw.off::after { left: 2px; right: auto; }
  .link { border: 0; background: none; color: var(--accent); cursor: pointer; padding: 0; font: inherit; }
  .link:disabled { opacity: .5; cursor: default; }
  .link.muted { color: var(--muted); } .link.danger { color: var(--danger); }
  .empty-guide { max-width: 820px; margin: 28px auto 0; }
  .rec-bar { display: flex; flex-direction: column; gap: 4px; padding: 8px 10px; margin-bottom: 14px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); }
  .pick-group { margin-bottom: 18px; }
  .pick-head { margin-bottom: 8px; flex-wrap: wrap; }
  .pick-title { font-size: 13px; font-weight: 600; color: var(--text); }
  .choose { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 10px; }
  .drawer .choose { grid-template-columns: 1fr 1fr; }
  .opt { border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px; background: var(--panel); color: var(--text); display: flex; flex-direction: column; gap: 4px; cursor: pointer; text-align: left; font: inherit; transition: border-color .15s, background .15s; }
  .opt:hover { border-color: var(--accent); background: color-mix(in srgb, var(--accent-bg) 35%, var(--panel)); }
  .opt-top { display: flex; align-items: center; justify-content: space-between; gap: 6px; width: 100%; }
  .opt-foot { display: flex; align-items: center; justify-content: space-between; gap: 8px; width: 100%; margin-top: 2px; }
  .skip-row { margin-top: 20px; padding-top: 12px; border-top: 1px dashed var(--border); text-align: center; }
  .drawer { position: fixed; top: 41px; right: 0; bottom: 0; width: 440px; background: var(--panel); border-left: 1px solid var(--border); box-shadow: -10px 0 30px rgba(0, 0, 0, .25); padding: 16px; display: flex; flex-direction: column; gap: 12px; overflow: auto; z-index: 10; }
  .field label, .flabel { display: flex; align-items: center; font-size: 12px; color: var(--muted); margin-bottom: 4px; }
  .field .hint { font-size: 11px; color: var(--muted); margin-top: 4px; opacity: .9; }
  .field .hint a { color: var(--accent); }
  .opt-badge { margin-left: 6px; padding: 0 5px; border-radius: 4px; background: var(--panel2); font-size: 10px; color: var(--muted); }
  .chips { display: flex; flex-wrap: wrap; gap: 6px; }
  .q { display: inline-grid; place-items: center; width: 14px; height: 14px; border-radius: 50%; border: 1px solid var(--border); color: var(--muted); font-size: 10px; cursor: help; margin-left: 4px; }
  .check { color: var(--muted); }
  .ok-text { color: var(--ok) !important; opacity: 1 !important; }
  .warn-box { background: var(--warn-bg); color: var(--warn) !important; padding: 6px 8px; border-radius: 6px; opacity: 1 !important; }
  .err-box { background: var(--danger-bg); color: var(--text) !important; padding: 6px 8px; border-radius: 6px; opacity: 1 !important; }
  .combo-wrap { position: relative; }
  .combo-list { margin-top: 6px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); overflow: hidden; }
  .combo-head { padding: 6px 8px; background: var(--panel2); border-bottom: 1px solid var(--border); }
  .combo-scroll { max-height: 210px; overflow: auto; }
  .combo-item { display: flex; align-items: center; gap: 6px; padding: 4px 8px; border-bottom: 1px solid color-mix(in srgb, var(--border) 50%, transparent); }
  .combo-item:last-child { border-bottom: 0; }
  .combo-item.active { background: var(--accent-bg); }
  .combo-pick { flex: 1; min-width: 0; display: flex; align-items: center; gap: 6px; border: 0; background: none; padding: 2px 0; cursor: pointer; text-align: left; }
  .m-id { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .test { border: 1px solid var(--border); border-radius: 8px; padding: 8px; background: var(--panel2); }
  .res { margin-top: 6px; }
  .ok { color: var(--ok); } .bad { color: var(--danger); }
  .dim { color: var(--muted); opacity: .7; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; margin-top: 2px; }
  .builtin-banner { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 12px 14px; border: 1px solid color-mix(in srgb, var(--ok) 45%, var(--border)); border-radius: 10px; background: color-mix(in srgb, var(--ok) 8%, var(--panel)); margin-bottom: 14px; }
  .builtin-eng { grid-template-columns: 24px 1fr auto; cursor: default; border-style: dashed; opacity: .92; }
</style>
