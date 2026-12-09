<script lang="ts">
  // 「机翻」按钮：点开先看预估（条数、字符、各引擎本月剩余），选给大模型的上下文，再开始。
  import { api } from './api';
  import { submit } from './app.svelte';
  import { t } from './i18n.svelte';
  import { num } from './types';

  let {
    modId, only, label, cls = 'btn sm', up = false, hasBrief = false, briefStatus, onEditBrief, done,
  }: { modId: number; only?: number[]; label?: string; cls?: string; up?: boolean; hasBrief?: boolean; briefStatus?: 'custom' | 'builtin' | 'none'; onEditBrief?: () => void; done?: () => void } = $props();
  const effectiveBriefStatus = $derived(briefStatus ?? (hasBrief ? 'custom' : 'none'));
  const btnLabel = $derived(label ?? t('tbtn.defaultLabel'));

  type Est = { units: number; chars: number; engines: { id: string; llm: boolean; used: number; limit: number | null; exhausted: boolean }[]; notes: string[] };

  const KEY = 'unilang.ctx';
  const saved = JSON.parse(localStorage.getItem(KEY) || '{}') as Record<string, boolean>;
  let ctx = $state({ terms: saved.terms ?? true, examples: saved.examples ?? true, neighbors: saved.neighbors ?? true, related: saved.related ?? false, dedup: saved.dedup ?? true });
  let open = $state(false);
  let est = $state<Est | null>(null);
  let err = $state('');

  async function toggle() {
    open = !open;
    if (!open) return;
    est = null;
    err = '';
    try {
      est = await api.post<Est>(`/api/mods/${modId}/translate/estimate`, { only });
    } catch (e) {
      err = (e as Error).message;
    }
  }

  const hasLlm = $derived(!!est?.engines.some((e) => e.llm));
  const usable = $derived(!!est && est.units > 0 && est.engines.some((e) => !e.exhausted));

  function left(e: Est['engines'][number]) {
    if (e.exhausted) return t('tbtn.exhausted');
    if (e.limit == null) return t('tbtn.usedMonth', { n: num(e.used) });
    const rest = Math.max(e.limit - e.used, 0);
    return t('tbtn.remaining', { rest: num(rest), limit: num(e.limit) }) + (est && rest < est.chars ? t('tbtn.willFallback') : '');
  }

  function go() {
    localStorage.setItem(KEY, JSON.stringify(ctx));
    submit({ kind: 'translate', mod_id: modId, only, no_terms: !ctx.terms, no_examples: !ctx.examples, no_neighbors: !ctx.neighbors, with_related: ctx.related, no_dedup: !ctx.dedup });
    open = false;
    done?.();
  }
</script>

<span class="wrap">
  <button class={cls} aria-expanded={open} onclick={toggle} title={t('tbtn.title')}>{btnLabel}</button>
  {#if open}
    <button class="scrim" aria-label={t('common.close')} onclick={() => (open = false)}></button>
    <div class="pop" class:up role="dialog" aria-label={t('tbtn.dialog')}>
      {#if err}
        <div class="error">{err}</div>
      {:else if !est}
        <div class="muted">{t('common.calculating')}</div>
      {:else}
        <div><b>{t('tbtn.summary', { units: est.units, chars: num(est.chars) })}</b> <span class="muted" title={t('tbtn.atMostHint')}>{t('tbtn.atMost')}</span></div>
        {#each est.engines as e}
          <div class="eng"><span>{e.llm ? t('engines.laneLlm') : t('engines.laneMt')} {e.id}</span><span class="muted" class:warn={e.exhausted}>{left(e)}</span></div>
        {:else}
          <div class="warn">{t('tbtn.noEngine')}<a href="#/engines">{t('tbtn.goSettings')}</a>)</div>
        {/each}
        {#each est.notes as n}<div class="muted small">{n}</div>{/each}
        {#if hasLlm}
          <div class="ctx" title={t('tbtn.llmContextHint')}>
            <span class="muted">{t('tbtn.llmContext')}</span>
            <label><input type="checkbox" bind:checked={ctx.terms} />{t('tbtn.ctxTerms')}</label>
            <label><input type="checkbox" bind:checked={ctx.examples} />{t('tbtn.ctxExamples')}</label>
            <label><input type="checkbox" bind:checked={ctx.neighbors} />{t('tbtn.ctxNeighbors')}</label>
            <label title={t('tbtn.ctxRelatedHint')}><input type="checkbox" bind:checked={ctx.related} />{t('tbtn.ctxRelated')}</label>
            <label title={t('tbtn.ctxDedupHint')}><input type="checkbox" bind:checked={ctx.dedup} />{t('tbtn.ctxDedup')}</label>
            {#if onEditBrief}
              <button type="button" class="link small" onclick={() => { open = false; onEditBrief(); }} title={t('tbtn.briefHint')}>{effectiveBriefStatus === 'custom' ? t('tbtn.briefSet') : effectiveBriefStatus === 'builtin' ? t('tbtn.briefBuiltin') : t('tbtn.briefAdd')}</button>
            {/if}
          </div>
        {/if}
        <div class="row end">
          <span class="grow"></span>
          <button class="btn sm pri" disabled={!usable} onclick={go}>{t('tbtn.start')}</button>
        </div>
      {/if}
    </div>
  {/if}
</span>

<style>
  .wrap { position: relative; display: inline-block; }
  .scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 19; cursor: default; }
  .pop { position: absolute; right: 0; top: calc(100% + 6px); z-index: 20; width: 330px; padding: 10px 12px; display: flex; flex-direction: column; gap: 6px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); color: var(--text); box-shadow: 0 8px 28px rgba(0, 0, 0, .25); font-size: 12px; white-space: normal; text-align: left; }
  .pop.up { top: auto; bottom: calc(100% + 8px); }
  .eng { display: flex; justify-content: space-between; gap: 8px; }
  .ctx { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; border-top: 1px solid var(--border); padding-top: 6px; }
  .ctx label { display: inline-flex; gap: 3px; align-items: center; cursor: pointer; }
  .end { margin-top: 2px; }
  .warn { color: var(--warn); }
  .small { font-size: 11px; }
  .link { background: none; border: 0; padding: 0; color: var(--accent); cursor: pointer; text-decoration: underline; }
  a { color: var(--accent); }
</style>
