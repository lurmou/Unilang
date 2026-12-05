<script lang="ts">
  import { t, tr } from '../i18n.svelte';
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

  const PRESETS = $derived([
    tr('压短精炼，适合 UI 显示', 'Shorter & concise for UI'),
    tr('更地道自然', 'More natural & idiomatic'),
    tr('硬核军工/科幻口吻', 'Gritty sci-fi / tactical tone'),
  ]);
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help prompt-dlg" role="dialog" aria-label={t('editor.assistTitle')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">{t('editor.assistTitle')}</b>
      <button class="btn sm" onclick={onClose}>{t('common.close')}</button>
    </div>
    <div class="row" style="gap:6px;margin-bottom:8px">
      <button class="btn sm" aria-pressed={mode === 'polish'} disabled={loading} onclick={() => onRun('polish')}>{t('editor.assistPolish')}</button>
      <button class="btn sm" aria-pressed={mode === 'alternatives'} disabled={loading} onclick={() => onRun('alternatives')}>{t('editor.assistAlt')}</button>
      <button class="btn sm" aria-pressed={mode === 'explain'} disabled={loading} onclick={() => onRun('explain')}>{t('editor.assistExplain')}</button>
    </div>
    <form class="row" style="gap:6px;margin-bottom:6px" onsubmit={(e) => { e.preventDefault(); onRun(mode); }}>
      <input class="input grow" bind:value={instruction} placeholder={t('editor.assistPlaceholder')} />
      <button class="btn sm pri" type="submit" disabled={loading}>{t('editor.assistRerun')}</button>
    </form>
    <div class="row small" style="gap:6px;margin-bottom:10px;flex-wrap:wrap">
      <span class="muted">{t('editor.assistQuick')}</span>
      {#each PRESETS as p}
        <button type="button" class="chip" disabled={loading} onclick={() => { instruction = p; onRun(mode); }}>{p}</button>
      {/each}
      {#if instruction.trim()}
        <button type="button" class="link small" onclick={() => (instruction = '')}>{t('common.clear')}</button>
      {/if}
    </div>
    {#if loading}
      <div class="muted small" style="padding:12px 0">{t('editor.assistLoading')}</div>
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
              <button class="btn sm pri" onclick={() => onAdopt(sg.text)}>{t('common.adopt')}</button>
            </div>
            <div class="pre">{sg.text}</div>
          </div>
        {/each}
      </div>
      <div class="muted small" style="margin-top:8px">
        {t('engines.model')}: {res.engine_id}{res.model ? ` · ${res.model}` : ''}
        {#if res.prompt_tokens || res.completion_tokens}
          · {res.prompt_tokens + res.completion_tokens} tokens ({res.prompt_tokens}↑ / {res.completion_tokens}↓)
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
