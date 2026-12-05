<script lang="ts">
  import { api } from '../lib/api';
  import { app, doLogout, toast } from '../lib/app.svelte';
  import Icon from '../lib/Icon.svelte';
  import type { Settings, TextRule } from '../lib/types';

  let s = $state<Settings | null>(null);
  let games = $state<string[]>([]);
  let saving = $state(false);
  let backingUp = $state(false);
  let exportingDiag = $state(false);
  let protectText = $state('');
  let showAdvanced = $state(false);

  const advCount = $derived.by(() => {
    const p = protectText.split('\n').map((x) => x.trim()).filter(Boolean).length;
    const pre = (s?.pre_replace ?? []).filter((r) => r.pattern.length > 0).length;
    const post = (s?.post_replace ?? []).filter((r) => r.pattern.length > 0).length;
    return p + pre + post;
  });

  $effect(() => {
    api.get<Settings>('/api/settings').then((v) => {
      s = {
        ...v,
        protect_patterns: v.protect_patterns ?? [],
        pre_replace: v.pre_replace ?? [],
        post_replace: v.post_replace ?? [],
      };
      protectText = (v.protect_patterns ?? []).join('\n');
    });
    api.get<{ items: { id: string }[] }>('/api/games').then((r) => (games = r.items.map((g) => g.id)));
  });

  function toggleGame(id: string, on: boolean) {
    if (!s) return;
    s.auto_play = on ? [...new Set([...s.auto_play, id])] : s.auto_play.filter((g) => g !== id);
  }

  function addProtectPreset(pat: string) {
    const lines = protectText.split('\n').map((x) => x.trim()).filter(Boolean);
    if (!lines.includes(pat)) {
      protectText = [...lines, pat].join('\n');
    }
  }

  function addRule(which: 'pre_replace' | 'post_replace', rule: TextRule = { pattern: '', replace: '', regex: false, enabled: true }) {
    if (!s) return;
    s[which] = [...(s[which] ?? []), rule];
  }

  function delRule(which: 'pre_replace' | 'post_replace', idx: number) {
    if (!s) return;
    s[which] = (s[which] ?? []).filter((_, i) => i !== idx);
  }

  async function save() {
    if (!s) return;
    saving = true;
    try {
      const payload: Settings = {
        ...s,
        protect_patterns: protectText.split('\n').map((x) => x.trim()).filter(Boolean),
        pre_replace: (s.pre_replace ?? []).filter((r) => r.pattern.length > 0),
        post_replace: (s.post_replace ?? []).filter((r) => r.pattern.length > 0),
      };
      const saved = await api.put<Settings>('/api/settings', payload);
      s = {
        ...saved,
        protect_patterns: saved.protect_patterns ?? [],
        pre_replace: saved.pre_replace ?? [],
        post_replace: saved.post_replace ?? [],
      };
      protectText = (saved.protect_patterns ?? []).join('\n');
      toast('设置已保存');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      saving = false;
    }
  }

  async function runBackup() {
    backingUp = true;
    try {
      const r = await api.post<{ name: string; size_bytes: number }>('/api/system/backup');
      const kb = Math.max(1, Math.round(r.size_bytes / 1024));
      toast(`已生成数据库快照：${r.name}（${kb} KB）`);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      backingUp = false;
    }
  }

  async function exportDiagnostics() {
    exportingDiag = true;
    try {
      const diag = await api.get<Record<string, unknown>>('/api/system/diagnostics');
      const blob = new Blob([JSON.stringify(diag, null, 2)], { type: 'application/json;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `unilang-diagnostics-${new Date().toISOString().slice(0, 10)}.json`;
      a.click();
      URL.revokeObjectURL(url);
      toast('已导出脱敏诊断包');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      exportingDiag = false;
    }
  }
</script>

<div class="page">
  <div class="page-head">
    <h2>设置</h2>
    {#if s}
      <button class="btn pri" type="button" onclick={save} disabled={saving}>
        <Icon name="save" size={14} /> {saving ? '保存中…' : '保存设置'}
      </button>
    {/if}
  </div>
  {#if s}
    <form class="settings-grid" onsubmit={(e) => { e.preventDefault(); save(); }}>
      <div class="col">
        <section class="box card">
          <h3>自动维护与个人模式</h3>
          <label class="field">
            <span>自动维护间隔<span class="q" title="每隔设定分钟数检查所有 Mod 的原文与创意工坊更新；填 0 关闭，仅在后台服务运行时生效">?</span></span>
            <span class="row"><input class="input num" type="number" min="0" max="1440" bind:value={s.maintain_every_min} /> 分钟</span>
          </label>
          <label class="row field-inline">
            <input type="checkbox" bind:checked={s.remote} />
            <span>查询 Steam 创意工坊<span class="q" title="直接调用 Steam 公开接口检查工坊更新时间与简介，无需账号或 API 密钥">?</span></span>
          </label>
          <div class="field">
            <span>维护后自动更新个人汉化包<span class="q" title="每轮维护后自动更新对应游戏的个人汉化包；游戏运行时会自动跳过，下一轮再试">?</span></span>
            <div class="row" style="gap:12px;flex-wrap:wrap">
              {#each games as g}
                <label class="row field-inline"><input type="checkbox" checked={s.auto_play.includes(g)} onchange={(e) => toggleGame(g, (e.currentTarget as HTMLInputElement).checked)} /> {g}</label>
              {/each}
            </div>
          </div>
        </section>

        <section class="box card">
          <h3>数据备份与诊断</h3>
          <p class="muted small hint">数据库在版本升级前会自动留快照；也可随时手动备份，或导出不含密钥的诊断包用于排障。</p>
          <div class="row" style="gap:8px;flex-wrap:wrap">
            <button type="button" class="btn" disabled={backingUp} onclick={runBackup}>
              <Icon name="database" size={14} /> {backingUp ? '备份中…' : '立即备份数据库'}
            </button>
            <button type="button" class="btn" disabled={exportingDiag} onclick={exportDiagnostics}>
              <Icon name="bug" size={14} /> {exportingDiag ? '导出中…' : '导出诊断包'}
            </button>
            {#if app.authRequired}
              <button
                type="button"
                class="btn danger"
                onclick={async () => {
                  if (!confirm('将立即下线所有已登录设备（含当前设备），确认继续？')) return;
                  try {
                    await api.post('/api/auth/logout-all');
                    await doLogout();
                  } catch (e) {
                    toast((e as Error).message);
                  }
                }}
              >
                <Icon name="logout" size={14} /> 强制下线所有设备
              </button>
            {/if}
          </div>
        </section>
      </div>

      <div class="col">
        <section class="box card">
          <div class="row card-head">
            <div class="grow">
              <h3>高级文本规则</h3>
              <p class="muted small hint">内置游戏已自动保护官方占位符，正常使用无需填写；仅在遇到特殊 Mod 自定义标记或需要全局清洗时配置。</p>
            </div>
            <button type="button" class="btn small" onclick={() => (showAdvanced = !showAdvanced)}>
              {showAdvanced ? '收起' : `展开${advCount > 0 ? ` (${advCount})` : ''}`}
            </button>
          </div>

          {#if showAdvanced}
            <div class="field sep">
              <span>自定义文本保护<span class="q" title="每行一条正则表达式。送翻前会与游戏内置占位符一起掩码保护，译后原样无损还原">?</span></span>
              <div class="row" style="gap:6px;flex-wrap:wrap">
                <button type="button" class="chip" onclick={() => addProtectPreset('\\[/?[a-zA-Z0-9_=#-]+\\]')}>+ BBCode [b]</button>
                <button type="button" class="chip" onclick={() => addProtectPreset('§[0-9a-fk-or]')}>+ 颜色码 §a</button>
                <button type="button" class="chip" onclick={() => addProtectPreset('@[a-zA-Z0-9_]+@')}>+ 变量 @var@</button>
              </div>
              <textarea class="input mono small" rows="3" bind:value={protectText} placeholder="每行一条正则，如 \[/?color[^\]]*\]"></textarea>
            </div>

            <div class="field sep">
              <div class="row">
                <span class="grow" style="font-weight:600">译前替换规则<span class="q" title="送翻前对原文执行查找替换，可用于清洗特殊符号或统一固定写法">?</span></span>
                <button type="button" class="ib sm box" onclick={() => addRule('pre_replace')} title="添加译前替换规则" aria-label="添加规则"><Icon name="plus" size={13} /></button>
              </div>
              {#each s.pre_replace ?? [] as r, idx}
                <div class="row rule-row">
                  <input type="checkbox" bind:checked={r.enabled} title="启用" />
                  <input class="input grow small mono" bind:value={r.pattern} placeholder="查找" />
                  <span class="muted">→</span>
                  <input class="input grow small mono" bind:value={r.replace} placeholder="替换为" />
                  <label class="row small"><input type="checkbox" bind:checked={r.regex} /> 正则</label>
                  <button type="button" class="ib sm danger" onclick={() => delRule('pre_replace', idx)} title="删除规则" aria-label="删除"><Icon name="trash" size={13} /></button>
                </div>
              {/each}
            </div>

            <div class="field sep">
              <div class="row">
                <span class="grow" style="font-weight:600">译后替换规则<span class="q" title="还原占位符后、写库前对译文执行查找替换，可用于清洗全角空格或标点">?</span></span>
                <button type="button" class="chip" onclick={() => addRule('post_replace', { pattern: '　', replace: ' ', regex: false, enabled: true })} title="快速添加全角空格转半角空格规则">+ 全角转半角</button>
                <button type="button" class="ib sm box" onclick={() => addRule('post_replace')} title="添加译后替换规则" aria-label="添加规则"><Icon name="plus" size={13} /></button>
              </div>
              {#each s.post_replace ?? [] as r, idx}
                <div class="row rule-row">
                  <input type="checkbox" bind:checked={r.enabled} title="启用" />
                  <input class="input grow small mono" bind:value={r.pattern} placeholder="查找" />
                  <span class="muted">→</span>
                  <input class="input grow small mono" bind:value={r.replace} placeholder="替换为" />
                  <label class="row small"><input type="checkbox" bind:checked={r.regex} /> 正则</label>
                  <button type="button" class="ib sm danger" onclick={() => delRule('post_replace', idx)} title="删除规则" aria-label="删除"><Icon name="trash" size={13} /></button>
                </div>
              {/each}
            </div>
          {/if}
        </section>
      </div>
    </form>
  {:else}
    <div class="muted">读取中…</div>
  {/if}
</div>

<style>
  .page-head { display: flex; align-items: center; justify-content: space-between; max-width: 1120px; margin-bottom: 14px; }
  .page-head h2 { margin: 0; }
  .settings-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(380px, 1fr));
    gap: 16px;
    max-width: 1120px;
    align-items: start;
  }
  .col { display: flex; flex-direction: column; gap: 16px; min-width: 0; }
  .card { display: flex; flex-direction: column; gap: 14px; }
  .card h3 { margin: 0; font-size: 15px; }
  .card-head { align-items: flex-start; gap: 10px; }
  .hint { margin: 4px 0 0; line-height: 1.5; }
  .field { display: flex; flex-direction: column; gap: 6px; }
  .field > span:first-child { font-weight: 600; }
  .sep { border-top: 1px solid var(--border); padding-top: 14px; }
  .field-inline { gap: 6px; }
  .rule-row { gap: 6px; align-items: center; }
  .num { width: 100px; }
  .small { font-size: 12px; }
  @media (max-width: 768px) {
    .settings-grid { grid-template-columns: 1fr; }
  }
</style>
