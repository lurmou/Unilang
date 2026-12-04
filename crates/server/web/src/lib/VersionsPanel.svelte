<script lang="ts">
  // 版本面板：我的（当前，能改）+ 参考版本（只读）。导入、重新读取、改名、删除、设为当前。
  import { api, pickPath } from './api';
  import { toast } from './app.svelte';
  import Icon from './Icon.svelte';
  import { when, type Version, type Versions } from './types';

  let {
    modId, versions, cmpRef, cols, colorOf, onCompare, onToggleCol, onWorking, onUndo, onClose,
  }: {
    modId: number; versions: Versions | null; cmpRef: string; cols: string[]; colorOf: (r: string) => string;
    onCompare: (r: string) => void; onToggleCol: (r: string) => void;
    onWorking: (resource: number, path: string | null) => void;
    onUndo: (batch: number, label: string) => void; onClose: () => void;
  } = $props();

  const KIND: Record<Version['kind'], string> = { upstream: '自动', delivery: '快照', import: '导入', snapshot: '快照' };
  const SUB: Record<Version['kind'], string> = {
    upstream: 'mod 目录里的中文 · mod 更新时自动重读',
    delivery: '「导出给作者」时自动留的',
    import: '',
    snapshot: '「设为当前」前自动存的',
  };

  // ── 我的：改工作副本路径 ──
  let editPath = $state<number | null>(null);
  let pathText = $state('');

  // ── 导入 ──
  let adding = $state(false);
  let iPath = $state('');
  let iName = $state('');
  let pv = $state<{ recognized: number; matched: number; unknown: number; differs: number; files: string[]; name: string | null } | null>(null);
  let iErr = $state('');
  let busy = $state(false);
  let pvTimer: ReturnType<typeof setTimeout> | undefined;
  const clean = (p: string) => p.trim().replace(/^"+|"+$/g, '');
  $effect(() => {
    const p = clean(iPath);
    clearTimeout(pvTimer);
    pv = null;
    iErr = '';
    if (!p) return;
    pvTimer = setTimeout(async () => {
      try {
        const r = await api.post<NonNullable<typeof pv>>(`/api/mods/${modId}/versions/preview`, { path: p });
        if (clean(iPath) !== p) return;
        pv = r;
        if (!iName.trim() && r.name) iName = r.name;
      } catch (e) {
        if (clean(iPath) === p) iErr = (e as Error).message;
      }
    }, 400);
  });
  async function doImport() {
    if (!pv || !iName.trim()) return;
    busy = true;
    try {
      const r = await api.post<{ ref: string }>(`/api/mods/${modId}/versions`, { path: clean(iPath), name: iName.trim() });
      toast(`已导入「${iName.trim()}」`);
      if (!cols.includes(r.ref)) onToggleCol(r.ref);
      adding = false;
      iPath = iName = '';
    } catch (e) {
      iErr = (e as Error).message;
    } finally {
      busy = false;
    }
  }

  // ── 每个版本的操作 ──
  const vid = (r: string) => r.slice(2);
  let renaming = $state<string | null>(null);
  let renameText = $state('');
  let activating = $state<string | null>(null);
  let clearMissing = $state(false);
  let menu = $state<string | null>(null);

  async function reload(v: Version) {
    try {
      const r = await api.post<{ count: number }>(`/api/mods/${modId}/versions/${vid(v.ref)}/reload`);
      toast(`「${v.name}」重新读取：${r.count} 条`);
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function rename(v: Version) {
    try {
      await api.put(`/api/mods/${modId}/versions/${vid(v.ref)}`, { name: renameText });
      renaming = null;
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function remove(v: Version) {
    menu = null;
    if (!confirm(`删除版本「${v.name}」？\n\n只删 Unilang 里存的这份对照，不动原文件。`)) return;
    try {
      await api.del(`/api/mods/${modId}/versions/${vid(v.ref)}`);
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function activate(v: Version) {
    busy = true;
    try {
      const r = await api.post<{ changed: number; cleared: number; skipped: number; batch: number | null }>(
        `/api/mods/${modId}/versions/activate`, { ref: v.ref, clear_missing: clearMissing },
      );
      const extra = [r.cleared && `清空 ${r.cleared}`, r.skipped && `跳过 ${r.skipped}`].filter(Boolean).join('，');
      toast(`已换成「${v.name}」：改了 ${r.changed} 条${extra ? '，' + extra : ''}`);
      if (r.batch) onUndo(r.batch, `设为当前：${v.name}`);
      activating = null;
    } catch (e) {
      toast((e as Error).message);
    } finally {
      busy = false;
    }
  }
</script>

<div class="vp">
  <div class="row head">
    <b class="grow">版本</b>
    {#if !adding}<button class="ib sm pri" onclick={() => (adding = true)} title="导入参考版本" aria-label="导入版本"><Icon name="plus" size={13} /></button>{/if}
    <button class="ib sm" aria-label="关闭" title="关闭" onclick={onClose}><Icon name="x" size={13} /></button>
  </div>

  {#if adding}
    <div class="ver add">
      <div class="row">
        <input class="input grow" bind:value={iPath} placeholder="译文文件或文件夹路径" aria-label="导入路径" />
        <button class="ib sm box" type="button" onclick={async () => { const p = await pickPath('file', { title: '选择译文文件', extensions: ['xml', 'json'] }); if (p) iPath = p; }} title="选择译文文件" aria-label="选文件"><Icon name="file" size={13} /></button>
        <button class="ib sm box" type="button" onclick={async () => { const p = await pickPath('folder', { title: '选择汉化文件夹' }); if (p) iPath = p; }} title="选择汉化文件夹" aria-label="选目录"><Icon name="folder" size={13} /></button>
        <input class="input" style="width:140px" bind:value={iName} placeholder="名字" aria-label="版本名字" />
      </div>
      <div class="row small res">
        {#if iErr}<span class="bad">● {iErr}</span>
        {:else if pv}<span class="ok">●</span> 对上 <b>{pv.matched}</b> 条{#if pv.unknown} · {pv.unknown} 条 key 这个 mod 没有{/if} · 和我的不同 {pv.differs}
          <span class="muted tiny" title={pv.files.join('\n')}>（{pv.files.length} 个文件）</span>
        {:else if clean(iPath)}<span class="muted">读取中…</span>{/if}
        <span class="grow"></span>
        <button class="btn sm" onclick={() => { adding = false; iPath = iName = ''; }}>取消</button>
        <button class="btn sm pri" disabled={!pv || !iName.trim() || busy} onclick={doImport}>导入</button>
      </div>
    </div>
  {/if}

  <div class="list">
    <!-- 我的 -->
    <div class="ver cur">
      <i class="dot" style="background:var(--accent)"></i>
      <div class="grow">
        <div class="row"><b>我的</b><span class="pill cur">当前</span><span class="muted tiny">{versions?.mine.count ?? '…'} 条 · 校对 {versions?.mine.reviewed ?? 0}</span></div>
        {#each versions?.mine.resources ?? [] as r}
          {#if editPath === r.id}
            <div class="row">
              <input class="input grow" bind:value={pathText} placeholder="工作副本路径" aria-label="工作副本路径" />
              <button class="ib sm box" type="button" onclick={async () => { const p = await pickPath('file', { title: '选择工作副本文件', extensions: ['xml', 'json'] }); if (p) pathText = p; }} title="选择工作副本文件" aria-label="浏览"><Icon name="folder" size={13} /></button>
              <button class="ib sm pri" disabled={!clean(pathText)} onclick={() => { onWorking(r.id, clean(pathText)); editPath = null; }} title="保存工作副本路径（文件不存在时会从 mod 自带中文复制一份）" aria-label="设置"><Icon name="check" size={13} /></button>
              {#if r.working_path}<button class="ib sm danger" onclick={() => { onWorking(r.id, null); editPath = null; }} title="清除工作副本，改回直接读写 mod 目录" aria-label="不用工作副本"><Icon name="trash" size={13} /></button>{/if}
              <button class="ib sm" onclick={() => (editPath = null)} title="取消" aria-label="取消"><Icon name="x" size={13} /></button>
            </div>
          {:else}
            <div class="row tiny muted">
              <span class="path" title={r.working_path ?? r.target}>{r.working_path ? '文件：' + r.working_path : '直接用 mod 目录里的 ' + r.target}</span>
              <button class="ib sm" onclick={() => { editPath = r.id; pathText = r.working_path ?? ''; }} title="修改工作副本路径" aria-label="改路径"><Icon name="pencil" size={12} /></button>
            </div>
          {/if}
        {/each}
      </div>
    </div>

    {#each versions?.items ?? [] as v (v.ref)}
      <div class="ver" class:on={v.ref === cmpRef}>
        <i class="dot" style="background:{colorOf(v.ref)}"></i>
        <div class="grow">
          <div class="row">
            {#if renaming === v.ref}
              <input class="input" style="width:160px" bind:value={renameText} aria-label="新名字" onkeydown={(e) => { if (e.key === 'Enter') rename(v); if (e.key === 'Escape') renaming = null; }} />
              <button class="btn sm" onclick={() => rename(v)}>保存</button>
            {:else}
              <b>{v.name}</b><span class="pill">{KIND[v.kind]}</span>
              {#if v.ref === cmpRef}<span class="pill on" title="列表里的「不同」「我新增」「我缺」相对它">对照中</span>{/if}
            {/if}
            <span class="grow"></span>
            <span class="acts">
              {#if v.ref !== cmpRef}<button class="ib sm" onclick={() => onCompare(v.ref)} title="设为对照基准" aria-label="对照"><Icon name="compare" size={13} /></button>{/if}
              {#if v.ref !== cmpRef}<button class="ib sm" class:on={cols.includes(v.ref)} onclick={() => onToggleCol(v.ref)} title={cols.includes(v.ref) ? '在列表中隐藏此版本列' : '在列表中显示此版本列'} aria-label="切换列显示"><Icon name={cols.includes(v.ref) ? 'eye' : 'eye-off'} size={13} /></button>{/if}
              {#if v.kind === 'import'}<button class="ib sm" onclick={() => reload(v)} title="从磁盘重新读取该版本文件" aria-label="重新读取"><Icon name="refresh" size={13} /></button>{/if}
              <button class="ib sm" onclick={() => { activating = activating === v.ref ? null : v.ref; clearMissing = false; }} title="将此版本设为我的当前译文" aria-label="设为当前"><Icon name="check" size={13} /></button>
              {#if v.ref.startsWith('v:')}
                <span class="mwrap">
                  <button class="ib sm" aria-label="更多" title="更多操作" onclick={() => (menu = menu === v.ref ? null : v.ref)}><Icon name="more" size={13} /></button>
                  {#if menu === v.ref}
                    <button class="scrim" aria-label="关闭" onclick={() => (menu = null)}></button>
                    <div class="menu">
                      <button class="link" onclick={() => { menu = null; renaming = v.ref; renameText = v.name; }}>改名</button>
                      <button class="link danger" onclick={() => remove(v)}>删除</button>
                    </div>
                  {/if}
                </span>
              {/if}
            </span>
          </div>
          <div class="tiny muted">
            {#if v.source_path}<span class="path" title={v.source_path}>{v.source_path}</span>{/if}
            {[v.source_path ? '' : SUB[v.kind], v.at ? when(v.at) : ''].filter(Boolean).join(' · ')}
          </div>
          <div class="tiny muted">{v.count} 条 · 和我的不同 {v.differs}{#if v.stale} · <button class="link tiny warn" onclick={() => reload(v)}>文件已变，点这里重新读取</button>{/if}</div>

          {#if activating === v.ref}
            <div class="act small">
              <div>将先自动备份当前译文（可撤销）</div>
              <div class="row">
                <span class="muted">它没有的条目：</span>
                <label class="row"><input type="radio" name="cm-{v.ref}" checked={!clearMissing} onchange={() => (clearMissing = false)} />保留我的</label>
                <label class="row"><input type="radio" name="cm-{v.ref}" checked={clearMissing} onchange={() => (clearMissing = true)} />清空</label>
                <span class="grow"></span>
                <button class="btn sm" onclick={() => (activating = null)}>取消</button>
                <button class="btn sm pri" disabled={busy} onclick={() => activate(v)}>设为当前</button>
              </div>
            </div>
          {/if}
        </div>
      </div>
    {:else}
      {#if versions && !adding}<div class="muted tiny empty">暂无其他版本</div>{/if}
    {/each}
  </div>
</div>

<style>
  .vp { padding: 10px; border-bottom: 1px solid var(--border); background: var(--panel2); display: flex; flex-direction: column; gap: 8px; max-height: 46vh; overflow: auto; }
  .head b { font-size: 13px; }
  .small { font-size: 12px; } .tiny { font-size: 11px; }
  .list { display: flex; flex-direction: column; gap: 6px; }
  .ver { display: flex; gap: 8px; align-items: flex-start; border: 1px solid var(--border); border-radius: 8px; padding: 6px 10px; background: var(--panel); }
  .ver.cur { border-color: var(--accent); background: var(--accent-bg); }
  .ver.on { border-color: color-mix(in srgb, var(--accent) 45%, var(--border)); }
  .ver.add { flex-direction: column; align-items: stretch; gap: 6px; }
  .dot { width: 8px; height: 8px; border-radius: 2px; margin-top: 5px; flex: none; }
  .pill { font-size: 11px; padding: 0 7px; border-radius: 99px; background: var(--panel2); color: var(--muted); line-height: 18px; }
  .pill.cur { background: var(--accent); color: var(--accent-fg); }
  .pill.on { background: var(--accent-bg); color: var(--accent); }
  .acts { display: flex; gap: 10px; font-size: 12px; }
  .link { border: 0; background: none; color: var(--accent); cursor: pointer; padding: 0; font: inherit; white-space: nowrap; }
  .link.muted { color: var(--muted); } .link.danger { color: var(--danger); } .link.warn { color: var(--warn); }
  .path { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 100%; display: inline-block; vertical-align: bottom; }
  .row .path { max-width: 70%; }
  .act { margin-top: 6px; padding: 6px 8px; border-radius: 6px; background: var(--panel2); display: flex; flex-direction: column; gap: 4px; }
  .act label { gap: 3px; cursor: pointer; }
  .res { min-height: 22px; }
  .ok { color: var(--ok); } .bad { color: var(--danger); }
  .mwrap { position: relative; }
  .scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 19; cursor: default; }
  .menu { position: absolute; right: 0; top: 18px; z-index: 20; background: var(--panel); border: 1px solid var(--border); border-radius: 6px; padding: 6px 10px; display: flex; flex-direction: column; gap: 6px; box-shadow: 0 8px 24px rgba(0, 0, 0, .3); }
  .empty { padding: 2px 2px 4px; }
</style>
