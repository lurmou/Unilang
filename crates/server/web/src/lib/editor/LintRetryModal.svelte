<script lang="ts">
  import { t, tr } from '../i18n.svelte';
  export interface LintKindGroup {
    kind: string;
    label: string;
    count: number;
  }

  let {
    kinds,
    pick,
    llms,
    llm = $bindable(''),
    idsCount,
    onToggle,
    onConfirm,
    onClose,
  }: {
    kinds: LintKindGroup[];
    pick: Set<string>;
    llms: { id: string; model: string | null; enabled: boolean }[];
    llm: string;
    idsCount: number;
    onToggle: (kind: string) => void;
    onConfirm: () => void;
    onClose: () => void;
  } = $props();
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help" role="dialog" aria-label={t('editor.lintRetryTitle')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">{t('editor.lintRetryTitle')}</b>
      <button class="btn sm" onclick={onClose}>{t('common.close')}</button>
    </div>
    <div class="col" style="gap:6px;margin-bottom:12px">
      {#each kinds as g}
        <label class="row small krow">
          <span class="row" style="gap:6px">
            <input type="checkbox" checked={pick.has(g.kind)} onchange={() => onToggle(g.kind)} />
            <span>{g.label}</span>
            <span class="muted">({g.kind})</span>
          </span>
          <b>{t('common.units', { n: g.count })}</b>
        </label>
      {/each}
    </div>
    {#if llms.length > 0}
      <label class="col small" style="gap:4px;margin-bottom:12px">
        <span class="muted">{t('editor.lintSelectModel')}</span>
        <select class="input" bind:value={llm}>
          <option value="">{t('editor.lintDefaultModel')}</option>
          {#each llms as e}
            <option value={e.id}>{e.id}{e.model ? ` · ${e.model}` : ''}{e.enabled ? '' : tr('（未启用）', ' (disabled)')}</option>
          {/each}
        </select>
      </label>
    {/if}
    <div class="row" style="justify-content:flex-end;gap:8px">
      <button class="btn sm" onclick={onClose}>{t('common.cancel')}</button>
      <button class="btn sm pri" disabled={!idsCount} onclick={onConfirm}>{t('editor.lintRetryBtn', { n: idsCount })}</button>
    </div>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .krow { justify-content: space-between; padding: 4px 8px; border: 1px solid var(--border); border-radius: 6px; cursor: pointer; }
</style>
