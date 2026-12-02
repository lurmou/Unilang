<script lang="ts">
  // 翻译引擎：全部在界面里配置。机翻、大模型各一列，按顺序使用；点一行在右侧编辑。
  import { api } from '../lib/api';
  import { app, toast } from '../lib/app.svelte';
  import { wan, type EngineRow, type EngineKind } from '../lib/types';
  import { PRESETS, LLM_SERVICES, KIND_NAME, isLocal, advise, nextReset, type Preset } from '../lib/engines';

  type Data = { configured: boolean; path: string; month: string; ollama: boolean; items: EngineRow[] };
  let data = $state<Data | null>(null);
  let loadErr = $state('');

  async function reload() {
    try {
      data = await api.get<Data>('/api/engines');
      loadErr = '';
    } catch (e) {
      loadErr = (e as Error).message;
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

  // ── 行状态 ──
  type Pill = { cls: string; text: string; tip?: string; fix?: boolean };
  function pill(e: EngineRow): Pill {
    if (!e.enabled) return { cls: '', text: '已关闭' };
    if (e.exhausted) return { cls: 'warn', text: `本月用完 · ${nextReset()}恢复`, tip: e.exhausted_note ?? undefined };
    if (e.kind === 'openai' && isLocal(e.base_url) && !data?.ollama) return { cls: '', text: '未连接', tip: 'Ollama 没在运行' };
    if (e.error) return { cls: 'bad', text: e.error.label, tip: advise(e.error.code, isLocal(e.base_url)) || e.error.detail, fix: true };
    if (e.limit && e.used / e.limit > 0.9) return { cls: 'warn', text: '快用完', tip: `本月还剩 ${wan(Math.max(e.limit - e.used, 0))} 字` };
    return { cls: 'ok', text: '可用' };
  }
  function sub(e: EngineRow) {
    if (e.kind === 'openai') return [e.model, isLocal(e.base_url) ? '本机' : hostOf(e.base_url)].filter(Boolean).join(' · ');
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
    key: string; secret: string; keyHint: string | null; secretHint: string | null;
  };
  let picking = $state(false);
  let form = $state<Form | null>(null);
  let sample = $state('Insert the Power Core into the reactor.');
  let testing = $state(false);
  let result = $state<{ ok: boolean; text?: string; ms?: number; code?: string; label?: string; detail?: string } | null>(null);
  let saving = $state(false);

  const presetOf = (e: EngineRow) =>
    e.kind === 'openai' ? (isLocal(e.base_url) ? PRESETS.find((p) => p.id === 'ollama') : PRESETS.find((p) => p.id === 'openai')) : PRESETS.find((p) => p.kind === e.kind);

  function edit(e: EngineRow) {
    picking = false;
    result = e.error ? { ok: false, code: e.error.code, label: e.error.label, detail: e.error.detail } : null;
    form = {
      id: e.id, kind: e.kind, isNew: false, preset: presetOf(e), enabled: e.enabled,
      limit: e.limit ? String(e.limit) : '', region: e.region ?? '', model: e.model ?? '', base_url: e.base_url ?? '',
      json_mode: e.json_mode ?? true, key: '', secret: '', keyHint: e.key_hint, secretHint: e.secret_hint,
    };
  }

  function freeId(base: string) {
    let id = base, n = 2;
    while (items.some((e) => e.id === id)) id = `${base}-${n++}`;
    return id;
  }

  function startNew(p: Preset) {
    picking = false;
    result = null;
    form = {
      id: freeId(p.id), kind: p.kind, isNew: true, preset: p, enabled: true,
      limit: p.monthly ? String(p.monthly) : '', region: p.region ?? '', model: p.model ?? '', base_url: p.base_url ?? '',
      json_mode: true, key: '', secret: '', keyHint: null, secretHint: null,
    };
  }

  function close() {
    form = null;
    picking = false;
    result = null;
  }

  function body(f: Form) {
    const b: Record<string, unknown> = { enabled: f.enabled, limit_set: true, monthly_chars: f.limit.trim() ? Number(f.limit) : null };
    if (f.isNew) b.kind = f.kind;
    if (needsRegion(f)) b.region = f.region;
    if (f.kind === 'openai') Object.assign(b, { model: f.model, base_url: f.base_url, json_mode: f.json_mode });
    if (f.key.trim()) b.key = f.key.trim();
    if (f.secret.trim()) b.secret = f.secret.trim();
    return b;
  }
  const needsRegion = (f: Form) => f.kind === 'microsoft' || f.kind === 'tencent';
  const needsSecret = (f: Form) => f.kind === 'tencent' || f.kind === 'baidu';
  const keyless = (f: Form) => f.kind === 'openai' && isLocal(f.base_url);
  const limitBad = (f: Form) => !!f.limit.trim() && !(Number(f.limit) >= 0);
  const missing = (f: Form) => {
    if (!/^[A-Za-z0-9_-]{1,40}$/.test(f.id)) return '名称只能用字母、数字、- 和 _';
    if (f.kind === 'openai' && (!f.base_url.trim() || !f.model.trim())) return '要填地址和模型';
    if (!keyless(f) && !f.key.trim() && !f.keyHint) return '要填' + (f.preset?.keyLabel ?? '密钥');
    if (needsSecret(f) && !f.secret.trim() && !f.secretHint) return '要填' + (f.preset?.secretLabel ?? '第二个密钥');
    if (limitBad(f)) return '上限要填数字';
    return '';
  };

  async function test() {
    if (!form) return;
    testing = true;
    result = null;
    try {
      const r = await api.post<{ ok: boolean; text?: string; ms?: number; error?: { code: string; label: string; detail: string } }>(
        '/api/engines/test', { id: form.id, text: sample, ...body(form) },
      );
      result = r.ok ? { ok: true, text: r.text, ms: r.ms } : { ok: false, ...r.error };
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
      toast(form.isNew ? `已添加 ${form.id}` : '已保存');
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
    if (!confirm(`删除引擎「${form.id}」？\n\n钥匙串里的密钥会保留，以后加回同名引擎可以直接用。`)) return;
    try {
      await api.del(`/api/engines/${form.id}`);
      close();
      reload();
    } catch (e) {
      toast((e as Error).message);
    }
  }

  function useService(label: string) {
    const s = LLM_SERVICES.find((x) => x.label === label);
    if (!form || !s) return;
    form.base_url = s.base_url;
    form.model = s.model;
  }
  const serviceOf = (base: string) => LLM_SERVICES.find((s) => s.base_url === base)?.label ?? '自定义';
  const helpOf = (f: Form) => (f.kind === 'openai' ? LLM_SERVICES.find((s) => s.base_url === f.base_url)?.help : f.preset?.help);

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Escape' && (form || picking)) close();
  }
</script>

<svelte:window onkeydown={onKey} />

<div class="page" class:withside={!!form || (picking && items.length > 0)}>
  <div class="row head">
    <h2>翻译引擎</h2>
    {#if items.length}<span class="muted small">{data?.month} 已用 {wan(usedTotal)} 字</span>{/if}
    <span class="grow"></span>
    {#if items.length}<button class="btn pri" onclick={() => { form = null; picking = true; }}>＋ 添加引擎</button>{/if}
  </div>

  {#if loadErr}
    <div class="error">{loadErr}</div>
  {:else if !data}
    <div class="muted">读取中…</div>
  {:else if items.length === 0}
    <!-- 第一次：空页面本身就是引导 -->
    <div class="empty-guide">
      <h3>添加一个翻译引擎</h3>
      <p class="muted small">没有引擎也能用：翻译记忆和本体官译照常填充，引擎用来补剩下的。</p>
      {@render picker()}
    </div>
  {:else}
    {@render lane('机翻', '从上往下用；额度用完或出错，剩下的条目交给下一个', mtList, '用完 ↓')}
    {#if llmList.length}
      {@render lane('大模型精修', '拿机翻结果统一术语、润色；第一个出错或用完，换下一个', llmList, '出错 ↓')}
    {:else}
      <div class="lane"><div class="lane-h"><h3>大模型精修</h3><span class="muted tiny">可选。没有时直接用机翻结果</span></div>
        <button class="btn sm" onclick={() => { form = null; picking = true; }}>＋ 添加大模型</button></div>
    {/if}
  {/if}
</div>

{#snippet lane(title: string, hint: string, list: EngineRow[], arrow: string)}
  <div class="lane">
    <div class="lane-h"><h3>{title}</h3><span class="muted tiny">{hint}</span></div>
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
        <span class="st"><span class="pill {p.cls}" title={p.tip}>{p.text}</span>{#if p.fix}<button class="link tiny" onclick={(ev) => { ev.stopPropagation(); edit(e); }}>重新填写</button>{/if}</span>
        <div class="usage" title="本月发送的字数（缓存命中的不算）">
          {#if e.kind === 'openai' && isLocal(e.base_url)}<span>不计费</span>
          {:else}
            <div class="bar" class:full={e.exhausted}><i style="width:{e.limit ? Math.min(100, (e.used * 100) / e.limit) : 0}%"></i></div>
            <span>{wan(e.used)} / {e.limit ? wan(e.limit) : '不限'}</span>
          {/if}
        </div>
        <button class="sw" class:off={!e.enabled} role="switch" aria-checked={e.enabled} aria-label="启用 {e.id}" title={e.enabled ? '点一下关闭' : '点一下启用'} onclick={(ev) => { ev.stopPropagation(); toggle(e); }}></button>
      </div>
    {/each}
  </div>
{/snippet}

{#snippet picker()}
  <div class="choose">
    {#each PRESETS as p}
      <button class="opt" class:on={form?.isNew && form.preset?.id === p.id} onclick={() => startNew(p)}>
        <span class="pill tag {p.tagCls}">{p.tag}</span><b>{p.name}</b>
        <span class="muted small">{p.blurb}</span><span class="muted tiny">{p.needs}{p.id === 'ollama' ? (data?.ollama ? ' · 已检测到' : ' · 没检测到') : ''}</span>
      </button>
    {/each}
  </div>
{/snippet}

{#if picking && items.length > 0 && !form}
  <aside class="drawer">
    <div class="row"><h3 class="grow">添加引擎</h3><button class="link muted" aria-label="关闭" onclick={close}>✕</button></div>
    {@render picker()}
  </aside>
{/if}

{#if form}
  {@const f = form}
  {@const need = missing(f)}
  <aside class="drawer">
    <div class="row">
      <h3 class="grow">{f.isNew ? '添加 ' + (f.preset?.name ?? KIND_NAME[f.kind]) : f.id}</h3>
      {#if f.isNew && items.length}<button class="link muted small" onclick={() => { form = null; picking = true; }}>← 换一个</button>{/if}
      <button class="link muted" aria-label="关闭" onclick={close}>✕</button>
    </div>

    <div class="field"><label for="e-id">名称</label>
      <input id="e-id" class="input" bind:value={form.id} disabled={!f.isNew} />
      {#if !f.isNew}<div class="hint">名称建好后不能改</div>{/if}</div>

    {#if f.kind === 'openai'}
      <div class="field"><label for="e-svc">服务</label>
        <select id="e-svc" class="input" value={serviceOf(f.base_url)} onchange={(e) => useService((e.currentTarget as HTMLSelectElement).value)}>
          {#each LLM_SERVICES as s}<option>{s.label}</option>{/each}<option>自定义</option>
        </select></div>
      <div class="field"><label for="e-url">地址<span class="q" title="OpenAI 兼容接口，通常以 /v1 结尾">?</span></label><input id="e-url" class="input mono" bind:value={form.base_url} /></div>
      <div class="field"><label for="e-model">模型</label><input id="e-model" class="input mono" bind:value={form.model} /></div>
    {/if}

    {#if !keyless(f)}
      <div class="field"><label for="e-key">{f.preset?.keyLabel ?? '密钥'}{#if f.preset?.keyHint}<span class="q" title={f.preset.keyHint}>?</span>{/if}</label>
        <input id="e-key" class="input mono" type="password" autocomplete="off" bind:value={form.key} placeholder={f.keyHint ? `已保存 ••••${f.keyHint}，留空不改` : '粘贴密钥'} />
        <div class="hint">{#if helpOf(f)}<a href={helpOf(f)} target="_blank" rel="noreferrer">去哪里拿</a> · {/if}存在 Windows 凭据管理器，不写进配置文件</div></div>
    {/if}
    {#if needsSecret(f)}
      <div class="field"><label for="e-sec">{f.preset?.secretLabel ?? '第二个密钥'}</label>
        <input id="e-sec" class="input mono" type="password" autocomplete="off" bind:value={form.secret} placeholder={f.secretHint ? `已保存 ••••${f.secretHint}，留空不改` : '粘贴密钥'} /></div>
    {/if}
    {#if needsRegion(f)}
      <div class="field"><label for="e-reg">地域<span class="q" title="要和你创建资源时选的地域一致">?</span></label>
        {#if f.preset?.regions}
          <select id="e-reg" class="input" bind:value={form.region}>
            {#each f.preset.regions as r}<option value={r.value}>{r.label}</option>{/each}
            {#if f.region && !f.preset.regions.some((r) => r.value === f.region)}<option value={f.region}>{f.region}</option>{/if}
          </select>
        {:else}<input id="e-reg" class="input" bind:value={form.region} />{/if}</div>
    {/if}
    {#if !keyless(f)}
      <div class="field"><label for="e-lim">每月上限<span class="q" title="到了就不再调用，交给下一个引擎。留空 = 不限">?</span></label>
        <div class="row"><input id="e-lim" class="input" style="width:140px" bind:value={form.limit} placeholder="不限" inputmode="numeric" /><span class="muted small">字{#if f.limit && Number(f.limit) >= 10000} · {wan(Number(f.limit))}{/if}</span></div></div>
    {/if}
    {#if f.kind === 'openai'}
      <label class="row small check"><input type="checkbox" bind:checked={form.json_mode} />要求返回 JSON<span class="q" title="部分本地模型不支持时关掉">?</span></label>
    {/if}

    <div class="test">
      <div class="row"><input class="input" bind:value={sample} aria-label="试译内容" /><button class="btn sm" disabled={testing} onclick={test}>{testing ? '…' : '试一句'}</button></div>
      {#if result}
        {#if result.ok}
          <div class="small res"><span class="ok">●</span> {result.text} <span class="muted tiny">· {((result.ms ?? 0) / 1000).toFixed(1)} 秒</span></div>
        {:else}
          <div class="small res"><span class="bad">● {result.label}</span>
            <div class="muted tiny">{advise(result.code ?? '', isLocal(f.base_url)) || result.detail}</div>
            {#if advise(result.code ?? '', isLocal(f.base_url))}<div class="tiny dim" title={result.detail}>{result.detail}</div>{/if}
          </div>
        {/if}
      {/if}
    </div>

    <span class="grow"></span>
    <div class="row">
      {#if !f.isNew}<button class="link small danger" onclick={remove}>删除</button>{/if}
      <span class="grow"></span>
      {#if need}<span class="muted tiny">{need}</span>{/if}
      <button class="btn" onclick={close}>取消</button>
      <button class="btn pri" disabled={!!need || saving} onclick={save}>{f.isNew ? '添加' : '保存'}</button>
    </div>
  </aside>
{/if}

<style>
  .page.withside { padding-right: 410px; }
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
  .sw { width: 28px; height: 16px; border-radius: 99px; background: var(--ok); position: relative; border: 0; padding: 0; cursor: pointer; }
  .sw::after { content: ''; position: absolute; right: 2px; top: 2px; width: 12px; height: 12px; border-radius: 50%; background: #fff; }
  .sw.off { background: var(--border); } .sw.off::after { left: 2px; right: auto; }
  .link { border: 0; background: none; color: var(--accent); cursor: pointer; padding: 0; font: inherit; }
  .link.muted { color: var(--muted); } .link.danger { color: var(--danger); }
  .empty-guide { max-width: 780px; margin: 36px auto 0; }
  .empty-guide p { margin: 4px 0 14px; }
  .choose { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: 10px; }
  .drawer .choose { grid-template-columns: 1fr 1fr; }
  .opt { border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px; background: var(--panel); color: var(--text); display: flex; flex-direction: column; gap: 3px; cursor: pointer; text-align: left; font: inherit; }
  .opt:hover, .opt.on { border-color: var(--accent); }
  .opt .tag { align-self: flex-start; }
  .drawer { position: fixed; top: 41px; right: 0; bottom: 0; width: 390px; background: var(--panel); border-left: 1px solid var(--border); box-shadow: -10px 0 30px rgba(0, 0, 0, .25); padding: 16px; display: flex; flex-direction: column; gap: 12px; overflow: auto; z-index: 10; }
  .field label { display: flex; align-items: center; font-size: 12px; color: var(--muted); margin-bottom: 3px; }
  .field .hint { font-size: 11px; color: var(--muted); margin-top: 3px; opacity: .85; }
  .field .hint a { color: var(--accent); }
  .q { display: inline-grid; place-items: center; width: 14px; height: 14px; border-radius: 50%; border: 1px solid var(--border); color: var(--muted); font-size: 10px; cursor: help; margin-left: 4px; }
  .check { color: var(--muted); }
  .test { border: 1px solid var(--border); border-radius: 8px; padding: 8px; background: var(--panel2); }
  .res { margin-top: 6px; }
  .ok { color: var(--ok); } .bad { color: var(--danger); } .dim { color: var(--muted); opacity: .7; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
