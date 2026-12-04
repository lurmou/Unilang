<script lang="ts">
  export interface AssistResponse {
    engine_id: string;
    model: string;
    explanation: string;
    suggestions: { style: string; text: string }[];
    prompt_tokens: number;
    completion_tokens: number;
  }

  let {
    mode,
    instruction = $bindable(''),
    loading = false,
    err = '',
    res = null,
    onRun,
    onAdopt,
    onClose,
  }: {
    mode: 'polish' | 'alternatives' | 'explain';
    instruction?: string;
    loading: boolean;
    err: string;
    res: AssistResponse | null;
    onRun: (m: 'polish' | 'alternatives' | 'explain') => void;
    onAdopt: (text: string) => void;
    onClose: () => void;
  } = $props();

  const PRESETS = ['压短精炼，适合 UI 显示', '更地道自然', '硬核军工/科幻口吻'];
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help prompt-dlg" role="dialog" aria-label="单条校对 AI 微助手" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">单条校对 AI 微助手</b>
      <button class="btn sm" onclick={onClose}>关闭</button>
    </div>
    <div class="row" style="gap:6px;margin-bottom:8px">
      <button class="btn sm" aria-pressed={mode === 'polish'} disabled={loading} onclick={() => onRun('polish')}>润色更自然</button>
      <button class="btn sm" aria-pressed={mode === 'alternatives'} disabled={loading} onclick={() => onRun('alternatives')}>换 3 种译法</button>
      <button class="btn sm" aria-pressed={mode === 'explain'} disabled={loading} onclick={() => onRun('explain')}>解释原文语境</button>
    </div>
    <form class="row" style="gap:6px;margin-bottom:6px" onsubmit={(e) => { e.preventDefault(); onRun(mode); }}>
      <input class="input grow" bind:value={instruction} placeholder="补充要求（可选），例如：压到 8 字以内 / 这是医疗器械而非武器…" />
      <button class="btn sm pri" type="submit" disabled={loading}>按要求重出</button>
    </form>
    <div class="row small" style="gap:6px;margin-bottom:10px;flex-wrap:wrap">
      <span class="muted">快捷要求：</span>
      {#each PRESETS as p}
        <button type="button" class="chip" disabled={loading} onclick={() => { instruction = p; onRun(mode); }}>{p}</button>
      {/each}
      {#if instruction.trim()}
        <button type="button" class="link small" onclick={() => (instruction = '')}>清空</button>
      {/if}
    </div>
    {#if loading}
      <div class="muted small" style="padding:12px 0">正在请求大模型分析…</div>
    {:else if err}
      <div class="error small">{err}</div>
    {:else if res}
      {#if res.explanation}
        <div class="small exp">{res.explanation}</div>
      {/if}
      <div class="col" style="gap:8px;max-height:48vh;overflow:auto">
        {#each res.suggestions as sg}
          <div class="sg">
            <div class="row small" style="margin-bottom:4px">
              {#if sg.style}<span class="pill">{sg.style}</span>{/if}
              <span class="grow"></span>
              <button class="btn sm pri" onclick={() => onAdopt(sg.text)}>采纳</button>
            </div>
            <div class="pre">{sg.text}</div>
          </div>
        {/each}
      </div>
      <div class="muted small" style="margin-top:8px">
        模型：{res.engine_id}{res.model ? ` · ${res.model}` : ''}
        {#if res.prompt_tokens || res.completion_tokens}
          · 消耗 {res.prompt_tokens + res.completion_tokens} tokens（{res.prompt_tokens}↑ / {res.completion_tokens}↓）
        {/if}
      </div>
    {/if}
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .prompt-dlg { width: min(760px, 92vw); max-height: 86vh; display: flex; flex-direction: column; }
  .exp { padding: 8px 10px; border-radius: 6px; background: var(--panel2); margin-bottom: 10px; white-space: pre-wrap; }
  .sg { padding: 8px 10px; border: 1px solid var(--border); border-radius: 6px; }
  .pre { white-space: pre-wrap; word-break: break-word; }
  .chip { border: 1px solid var(--border); background: var(--bg); color: var(--muted); border-radius: 99px; padding: 1px 8px; font-size: 11px; cursor: pointer; }
  .chip:hover { color: var(--accent); border-color: var(--accent); }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
</style>
