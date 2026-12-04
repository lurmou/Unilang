<script lang="ts">
  // 「机翻」按钮：点开先看预估（条数、字符、各引擎本月剩余），选给大模型的上下文，再开始。
  import { api } from './api';
  import { submit } from './app.svelte';
  import { num } from './types';

  let {
    modId, only, label = '机翻', cls = 'btn sm', up = false, hasBrief = false, onEditBrief, done,
  }: { modId: number; only?: number[]; label?: string; cls?: string; up?: boolean; hasBrief?: boolean; onEditBrief?: () => void; done?: () => void } = $props();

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
    if (e.exhausted) return '本月额度用完';
    if (e.limit == null) return `本月已用 ${num(e.used)}`;
    const rest = Math.max(e.limit - e.used, 0);
    return `剩 ${num(rest)} / ${num(e.limit)}` + (est && rest < est.chars ? '（不够，会切到下一个）' : '');
  }

  function go() {
    localStorage.setItem(KEY, JSON.stringify(ctx));
    submit({ kind: 'translate', mod_id: modId, only, no_terms: !ctx.terms, no_examples: !ctx.examples, no_neighbors: !ctx.neighbors, with_related: ctx.related, no_dedup: !ctx.dedup });
    open = false;
    done?.();
  }
</script>

<span class="wrap">
  <button class={cls} aria-expanded={open} onclick={toggle} title="先看预估再开始">{label}</button>
  {#if open}
    <button class="scrim" aria-label="关闭" onclick={() => (open = false)}></button>
    <div class="pop" class:up role="dialog" aria-label="机翻预估">
      {#if err}
        <div class="error">{err}</div>
      {:else if !est}
        <div class="muted">计算中…</div>
      {:else}
        <div><b>{est.units}</b> 条 · <b>{num(est.chars)}</b> 字符 <span class="muted" title="缓存里有的不会再发送，实际可能更少">（最多）</span></div>
        {#each est.engines as e}
          <div class="eng"><span>{e.llm ? '大模型' : '机翻'} {e.id}</span><span class="muted" class:warn={e.exhausted}>{left(e)}</span></div>
        {:else}
          <div class="warn">没有可用的引擎（<a href="#/engines">去设置</a>）</div>
        {/each}
        {#each est.notes as n}<div class="muted small">{n}</div>{/each}
        {#if hasLlm}
          <div class="ctx" title="给大模型看的参考；关掉能省输入字数，但译文可能不一致">
            <span class="muted">大模型参考：</span>
            <label><input type="checkbox" bind:checked={ctx.terms} />术语</label>
            <label><input type="checkbox" bind:checked={ctx.examples} />相似译文</label>
            <label><input type="checkbox" bind:checked={ctx.neighbors} />前后条目</label>
            <label title="仅对适配器声明了实体关联的游戏（如潜渊症）生效：把同实体描述/名称截断后作为只读参考发给大模型，默认关闭以防 Token 膨胀"><input type="checkbox" bind:checked={ctx.related} />同实体描述</label>
            <label title="开启时，同批完全相同的原文只翻一次并回填以省 Token；关闭时每条按各自上下文独立翻译"><input type="checkbox" bind:checked={ctx.dedup} />合并同原文</label>
            {#if onEditBrief}
              <button type="button" class="link small" onclick={() => { open = false; onEditBrief(); }} title="设置游戏官方简介与 Mod 工坊背景，帮助 AI 拿准画风">{hasBrief ? '背景:已设' : '＋背景设定'}</button>
            {/if}
          </div>
        {/if}
        <div class="row end">
          <span class="grow"></span>
          <button class="btn sm pri" disabled={!usable} onclick={go}>开始</button>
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
