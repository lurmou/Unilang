<script lang="ts">
  import { t, tr } from '../i18n.svelte';
  export interface QuickTermDraft {
    source: string;
    target: string;
    forbidden: string;
    scope: string;
  }

  let {
    dlg = $bindable(),
    mod,
    saving = false,
    onClose,
    onSave,
  }: {
    dlg: QuickTermDraft;
    mod: { id: number; name: string; game_id: string } | null;
    saving?: boolean;
    onClose: () => void;
    onSave: () => void;
  } = $props();
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help term-dlg" role="dialog" aria-label={t('editor.quickTermTitle')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <form class="term-form" onsubmit={(e) => { e.preventDefault(); onSave(); }}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">{t('editor.quickTermTitle')}</b>
        <button type="button" class="link" onclick={onClose}>{t('common.close')}</button>
      </div>
      <div class="tfield">
        <label for="qt-scope" class="muted small">{t('terms.scopeLabel')}</label>
        <select id="qt-scope" class="input" bind:value={dlg.scope}>
          {#if mod}<option value={'game:' + mod.game_id}>{tr(`游戏：${mod.game_id}（推荐）`, `Game: ${mod.game_id} (Recommended)`)}</option>{/if}
          {#if mod}<option value={'mod:' + mod.id}>{tr(`仅当前 Mod：${mod.name}`, `This Mod only: ${mod.name}`)}</option>{/if}
          <option value="global">{t('terms.scopeGlobal')}</option>
        </select>
      </div>
      <div class="tfield">
        <label for="qt-src" class="muted small">{t('common.source')}</label>
        <input id="qt-src" class="input" bind:value={dlg.source} required />
      </div>
      <div class="tfield">
        <label for="qt-tgt" class="muted small">{t('editor.quickTermTarget')}</label>
        <input id="qt-tgt" class="input" bind:value={dlg.target} required />
      </div>
      <div class="tfield">
        <label for="qt-forbid" class="muted small">{t('terms.forbidLabel')}</label>
        <input id="qt-forbid" class="input" bind:value={dlg.forbidden} placeholder={t('terms.forbidPlaceholder')} />
      </div>
      <div class="row" style="margin-top:10px; justify-content:flex-end">
        <button type="button" class="btn sm" onclick={onClose}>{t('common.cancel')}</button>
        <button type="submit" class="btn sm pri" disabled={saving || !dlg.source.trim() || !dlg.target.trim()}>{saving ? t('common.saving') : t('terms.saveTitle')}</button>
      </div>
    </form>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .term-dlg { width: min(420px, 92vw); }
  .term-form { display: flex; flex-direction: column; gap: 6px; }
  .tfield { display: flex; flex-direction: column; gap: 3px; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
