<script lang="ts">
  export interface ConcordanceItem {
    source: string;
    target: string;
    origin: string;
    mod_name: string | null;
    key: string | null;
  }

  let {
    query = $bindable(''),
    loading = false,
    items = [],
    onSearch,
    onInsert,
    onAdopt,
    onClose,
  }: {
    query: string;
    loading: boolean;
    items: ConcordanceItem[];
    onSearch: () => void;
    onInsert: (text: string) => void;
    onAdopt: (text: string) => void;
    onClose: () => void;
  } = $props();
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help prompt-dlg" role="dialog" aria-label="语料库反查" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">语料库反查（Concordance）</b>
      <button class="btn sm" onclick={onClose}>关闭</button>
    </div>
    <form class="row" style="gap:6px;margin-bottom:10px" onsubmit={(e) => { e.preventDefault(); onSearch(); }}>
      <input class="input grow" bind:value={query} placeholder="输入英文或中文短语，检索当前项目与 TM 历史例句…" />
      <button class="btn sm pri" type="submit" disabled={loading}>{loading ? '检索中…' : '搜索'}</button>
    </form>
    <div class="col" style="gap:6px;max-height:52vh;overflow:auto">
      {#if loading}
        <div class="muted small">正在检索项目与翻译记忆…</div>
      {:else if !items.length}
        <div class="muted small">{query ? '无匹配结果' : '输入关键词搜索'}</div>
      {:else}
        {#each items as h}
          <div class="hit">
            <div class="row small" style="gap:6px;margin-bottom:4px">
              <span class="pill">{h.origin === 'current_mod' ? '本 Mod' : h.origin === 'tm' ? 'TM' : '其他 Mod'}</span>
              {#if h.mod_name}<span class="muted">{h.mod_name}</span>{/if}
              {#if h.key}<span class="mono muted">{h.key}</span>{/if}
              <span class="grow"></span>
              <button class="link small" onclick={() => onInsert(h.target)}>插入</button>
              <button class="link small" onclick={() => onAdopt(h.target)}>采纳</button>
            </div>
            <div class="small muted pre">{h.source}</div>
            <div class="small pre" style="margin-top:3px">{h.target}</div>
          </div>
        {/each}
      {/if}
    </div>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .prompt-dlg { width: min(760px, 92vw); max-height: 86vh; display: flex; flex-direction: column; }
  .hit { padding: 8px 10px; border: 1px solid var(--border); border-radius: 6px; background: var(--panel2); }
  .pre { white-space: pre-wrap; word-break: break-word; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
