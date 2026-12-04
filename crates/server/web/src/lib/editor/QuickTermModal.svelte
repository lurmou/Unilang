<script lang="ts">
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
  <div class="help term-dlg" role="dialog" aria-label="快速加入术语库" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <form class="term-form" onsubmit={(e) => { e.preventDefault(); onSave(); }}>
      <div class="row" style="margin-bottom:8px">
        <b class="grow">快速加入术语库</b>
        <button type="button" class="link" onclick={onClose}>关闭</button>
      </div>
      <div class="tfield">
        <label for="qt-scope" class="muted small">作用域</label>
        <select id="qt-scope" class="input" bind:value={dlg.scope}>
          {#if mod}<option value={'game:' + mod.game_id}>游戏：{mod.game_id}（推荐）</option>{/if}
          {#if mod}<option value={'mod:' + mod.id}>仅当前 Mod：{mod.name}</option>{/if}
          <option value="global">全局（所有游戏）</option>
        </select>
      </div>
      <div class="tfield">
        <label for="qt-src" class="muted small">原文</label>
        <input id="qt-src" class="input" bind:value={dlg.source} required />
      </div>
      <div class="tfield">
        <label for="qt-tgt" class="muted small">译名</label>
        <input id="qt-tgt" class="input" bind:value={dlg.target} required />
      </div>
      <div class="tfield">
        <label for="qt-forbid" class="muted small">禁用译法</label>
        <input id="qt-forbid" class="input" bind:value={dlg.forbidden} placeholder="可选，顿号分隔" />
      </div>
      <div class="row" style="margin-top:10px; justify-content:flex-end">
        <button type="button" class="btn sm" onclick={onClose}>取消</button>
        <button type="submit" class="btn sm pri" disabled={saving || !dlg.source.trim() || !dlg.target.trim()}>{saving ? '保存中…' : '保存术语'}</button>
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
