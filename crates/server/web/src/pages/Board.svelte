<script lang="ts">
  import { api, downloadModZip, pickPath, uploadModZip } from '../lib/api';
  import { app, go, submit, toast, trackAutoOpenJob } from '../lib/app.svelte';
  import Icon from '../lib/Icon.svelte';
  import StatusPill from '../lib/StatusPill.svelte';
  import StackBar, { SEGMENTS } from '../lib/StackBar.svelte';
  import AdvicePill from '../lib/AdvicePill.svelte';
  import Welcome from '../lib/Welcome.svelte';
  import TranslateButton from '../lib/TranslateButton.svelte';
  import { num, when, type EngineRow, type ModRow, type ModStatus } from '../lib/types';

  const columns: { title: string; hint: string; statuses: ModStatus[] }[] = [
    { title: '有更新', hint: '原文变了或创意工坊有新版本', statuses: ['has_update'] },
    { title: '翻译中', hint: '还有没翻译的条目', statuses: ['new', 'in_progress'] },
    { title: '待校对', hint: '全部有译文，还有草稿或未校对', statuses: ['awaiting_review'] },
    { title: '完成', hint: '全部校对或已打包发布', statuses: ['complete', 'published'] },
    { title: '已删除', hint: '创意工坊上找不到了', statuses: ['removed'] },
  ];

  const allMods = $derived(app.overview?.mods ?? []);

  function readInitialGameFilter(): string {
    try {
      const searchGame = new URLSearchParams(window.location.search).get('game');
      if (searchGame) return searchGame.trim().toLowerCase();
      const hash = window.location.hash || '';
      const qIdx = hash.indexOf('?');
      if (qIdx >= 0) {
        const hashGame = new URLSearchParams(hash.slice(qIdx + 1)).get('game');
        if (hashGame) return hashGame.trim().toLowerCase();
      }
      return localStorage.getItem('unilang.board.game') || 'all';
    } catch {
      return 'all';
    }
  }

  let selectedGame = $state<string>(readInitialGameFilter());

  function setGameFilter(gameId: string) {
    selectedGame = gameId;
    try {
      localStorage.setItem('unilang.board.game', gameId);
    } catch {
      // ignore storage errors
    }
  }

  const gameNameMap = $derived.by(() => {
    const map = new Map<string, string>();
    for (const g of app.overview?.games ?? []) {
      map.set(g.id.toLowerCase(), g.name);
    }
    return map;
  });

  const gameChoices = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const m of allMods) {
      const id = (m.game_id || '').toLowerCase();
      if (!id) continue;
      counts.set(id, (counts.get(id) ?? 0) + 1);
    }
    return Array.from(counts.entries())
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .map(([id, count]) => ({
        id,
        label: gameNameMap.get(id) ?? id,
        count,
      }));
  });

  // If persisted game no longer has any mods, fall back to 'all'.
  $effect(() => {
    if (
      selectedGame !== 'all' &&
      allMods.length > 0 &&
      !gameChoices.some((g) => g.id === selectedGame)
    ) {
      selectedGame = 'all';
    }
  });

  const mods = $derived(
    selectedGame === 'all'
      ? allMods
      : allMods.filter((m) => (m.game_id || '').toLowerCase() === selectedGame),
  );
  const pending = $derived(mods.reduce((a, m) => a + m.counts.needs_review + m.counts.draft + m.doubt, 0));

  let engines = $state<EngineRow[] | null>(null);
  let packs = $state<{ id: string; installed: boolean; error?: string }[]>([]);

  $effect(() => {
    void app.version;
    api.get<{ items: EngineRow[] }>('/api/engines').then((r) => (engines = r.items)).catch(() => (engines = []));
    api.get<{ items: { id: string; game_dir: string | null }[] }>('/api/games').then(async (r) => {
      packs = await Promise.all(
        r.items.map(async (g) => {
          if (!g.game_dir) return { id: g.id, installed: false, error: '没找到游戏' };
          try {
            const d = await api.get<{ pack_installed: boolean }>(`/api/games/${g.id}/mods`);
            return { id: g.id, installed: d.pack_installed };
          } catch (e) {
            return { id: g.id, installed: false, error: (e as Error).message };
          }
        }),
      );
    });
  });

  const totalChars = $derived(mods.reduce((a, m) => a + m.chars, 0));
  const used = $derived((engines ?? []).reduce((a, e) => a + e.used, 0));

  function hasUntranslated(m: ModRow) {
    return m.counts.untranslated + m.counts.needs_review > 0;
  }

  // 收录 mod
  let showImport = $state(false);
  let impGame = $state('barotrauma');
  let impRoot = $state('');
  async function doImport() {
    if (!impRoot.trim()) return;
    await submit({ kind: 'import', game: impGame, root: impRoot.trim() });
    showImport = false;
    impRoot = '';
  }

  let uploadingZip = $state(false);
  let zipInput = $state<HTMLInputElement | null>(null);
  async function onZipPick(ev: Event) {
    const input = ev.currentTarget as HTMLInputElement;
    const f = input.files?.[0];
    input.value = '';
    if (!f) return;
    uploadingZip = true;
    try {
      const r = await uploadModZip(f);
      trackAutoOpenJob(r.job.id);
      toast(`已识别为 ${r.game_name}，开始导入…`);
    } catch (e) {
      toast((e as Error).message);
    } finally {
      uploadingZip = false;
    }
  }

  function exportMod(m: ModRow) {
    if (app.serverMode) {
      downloadModZip(m.id).catch((e) => toast((e as Error).message));
      return;
    }
    if (confirm(`把译文写回「${m.name}」的 mod 目录？\n\n${m.root}\n\n只改译文文件；原文文件不动。`)) {
      submit({ kind: 'export', mod_id: m.id });
    }
  }
</script>

<div class="board">
  <div class="strip">
    <div class="stat"><div class="muted">收录的 mod</div><div class="v">{mods.length}</div><div class="muted">TM {num(app.overview?.tm_count ?? 0)} 条</div></div>
    <div class="stat">
      <div class="muted">待人工处理</div>
      <div class="v" class:warn={pending > 0}>{pending}</div>
      <div class="muted">需复核、草稿、有疑问</div>
    </div>
    <div class="stat">
      <div class="muted">本月机翻用量</div>
      <div class="v">{num(used)}</div>
      <div class="muted">
        {#if engines === null}读取中…{:else if engines.length === 0}还没有配置引擎（<a href="#/engines">查看</a>）{:else}{engines.filter((e) => e.enabled).map((e) => e.id).join('、') || '没有启用的引擎'}{/if}
      </div>
    </div>
    <div class="stat">
      <div class="muted">个人汉化包</div>
      {#each packs as p}
        <div class="row"><span class="v sm" class:ok={p.installed}>{p.installed ? '已安装' : '未安装'}</span><span class="muted">{p.id}{p.error ? '：' + p.error : ''}</span></div>
      {:else}<div class="muted">—</div>{/each}
      <a href="#/play">管理</a>
    </div>
  </div>

  <div class="toolbar row">
    <input type="file" accept=".zip" bind:this={zipInput} onchange={onZipPick} style="display:none" />
    <button class="ib pri" disabled={uploadingZip} onclick={() => zipInput?.click()} title={uploadingZip ? '上传解压中…' : '上传 Mod 压缩包 (.zip) 导入'} aria-label="上传 ZIP 导入"><Icon name="archive" size={15} /></button>
    {#if !app.serverMode}
      <button class="ib box" onclick={() => (showImport = !showImport)} title="从本机路径手动收录 Mod" aria-label="收录 mod"><Icon name="plus" size={15} /></button>
    {/if}
    <button class="ib box" onclick={() => submit({ kind: 'tm_rebuild' })} title="重建翻译记忆：把库里所有现成译文收进 TM" aria-label="重建翻译记忆"><Icon name="database" size={14} /></button>
    {#if gameChoices.length > 1}
      <div class="game-filter" role="tablist" aria-label="按游戏筛选">
        <button
          class="gf-pill"
          class:active={selectedGame === 'all'}
          role="tab"
          aria-selected={selectedGame === 'all'}
          onclick={() => setGameFilter('all')}
        >全部 <span class="gf-cnt">{allMods.length}</span></button>
        {#each gameChoices as g (g.id)}
          <button
            class="gf-pill"
            class:active={selectedGame === g.id}
            role="tab"
            aria-selected={selectedGame === g.id}
            onclick={() => setGameFilter(g.id)}
          >{g.label} <span class="gf-cnt">{g.count}</span></button>
        {/each}
      </div>
    {/if}
    <span class="grow"></span>
    {#if mods.length}
      <div class="legend" aria-hidden="true">
        {#each SEGMENTS as s}<span style="--c:{s.color}">{s.label}</span>{/each}
      </div>
      <span class="muted">共 {mods.length} 个 mod · {num(totalChars)} 字符</span>
    {/if}
    <AdvicePill />
  </div>
  {#if showImport}
    <form class="import box row" onsubmit={(e) => { e.preventDefault(); doImport(); }}>
      <select class="input" style="width:150px" bind:value={impGame} aria-label="游戏">
        {#each app.overview?.games ?? [] as g}<option value={g.id}>{g.name}</option>{/each}
      </select>
      <input class="input grow" bind:value={impRoot} placeholder="mod 文件夹路径" aria-label="mod 文件夹路径" />
      <button class="ib box" type="button" onclick={async () => { const p = await pickPath('folder', { title: '选择 Mod 文件夹' }); if (p) impRoot = p; }} title="选择 Mod 文件夹" aria-label="浏览文件夹"><Icon name="folder" size={15} /></button>
      <button class="ib pri" type="submit" disabled={!impRoot.trim()} title="收录 Mod" aria-label="收录"><Icon name="check" size={15} /></button>
      <button class="ib" type="button" onclick={() => (showImport = false)} title="取消" aria-label="取消"><Icon name="x" size={15} /></button>
    </form>
  {/if}

  {#if mods.length === 0}
    {#if !showImport}<Welcome onManual={() => (showImport = true)} />{/if}
  {:else}
    <div class="cols">
      {#each columns as c}
        {@const list = mods.filter((m) => c.statuses.includes(m.status))}
        <section class="col" aria-label={c.title}>
          <h3 title={c.hint}>{c.title} <span class="muted">{list.length}</span></h3>
          {#each list as m (m.id)}
            <article class="card">
              <div class="row"><a class="n grow" href={'#/mod/' + m.id} title={m.root}>{m.name}</a><StatusPill status={m.status} /></div>
              <div class="muted small">{m.game_id}{m.workshop_id ? ' · 创意工坊 ' + m.workshop_id : ''}</div>
              <StackBar counts={m.counts} />
              <div class="muted small">
                <span title="原文共 {m.chars} 字符，还要翻 {m.chars_todo} 字符">{m.counts.untranslated + m.counts.draft + m.counts.translated + m.counts.reviewed + m.counts.final_ + m.counts.needs_review} 条 · {num(m.chars)} 字符</span>
                · <span title="有译文 = 除「未翻译」以外的全部，含草稿和需复核">有译文 {m.percent}%</span>
                {#if m.counts.needs_review}· <span class="warn">需复核 {m.counts.needs_review}</span>{/if}
                {#if m.counts.draft}· 草稿 {m.counts.draft}{/if}
                {#if m.doubt}· <span class="danger">有疑问 {m.doubt}</span>{/if}
              </div>
              {#if m.remote_time_updated && m.status === 'has_update'}<div class="muted small">创意工坊更新于 {when(m.remote_time_updated)}</div>{/if}
              <div class="row acts">
                <button class="ib sm pri" onclick={() => go('#/mod/' + m.id)} title="打开审校" aria-label="审校"><Icon name="edit" size={13} /></button>
                {#if hasUntranslated(m)}
                  <button class="ib sm box" onclick={() => submit({ kind: 'pretranslate', mod_id: m.id })} title="记忆填充：用翻译记忆里完全相同的原文填草稿，不花额度" aria-label="记忆填充"><Icon name="database" size={13} /></button>
                  <TranslateButton modId={m.id} />
                {/if}
                <button class="ib sm box" onclick={() => exportMod(m)} title={app.serverMode ? '打包下载中文译文 (.zip)' : '导出译文到 Mod 目录'} aria-label="导出"><Icon name="upload" size={13} /></button>
                {#if !app.serverMode}
                  <button class="ib sm box" onclick={() => downloadModZip(m.id).catch((e) => toast((e as Error).message))} title="打包下载中文译文 (.zip)" aria-label="下载 ZIP"><Icon name="download" size={13} /></button>
                {/if}
              </div>
            </article>
          {:else}
            <div class="muted small pad">（无）</div>
          {/each}
        </section>
      {/each}
    </div>
  {/if}
</div>

<style>
  .board { height: 100%; display: flex; flex-direction: column; overflow: auto; }
  .strip { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 10px; padding: 12px 14px; border-bottom: 1px solid var(--border); background: var(--panel); }
  .stat { border: 1px solid var(--border); border-radius: 8px; padding: 10px 12px; min-width: 0; }
  .v { font-size: 22px; font-weight: 700; }
  .v.sm { font-size: 15px; }
  .warn { color: var(--warn); }
  .ok { color: var(--ok); }
  .danger { color: var(--danger); }
  .toolbar { padding: 10px 14px 0; gap: 8px; }
  .game-filter { display: inline-flex; align-items: center; gap: 4px; flex-wrap: wrap; margin-left: 4px; }
  .gf-pill { display: inline-flex; align-items: center; gap: 5px; height: 28px; padding: 0 10px; border-radius: 999px; border: 1px solid var(--border); background: var(--panel); color: var(--muted); font-size: 12px; cursor: pointer; transition: background 0.12s, color 0.12s, border-color 0.12s; }
  .gf-pill:hover { color: var(--text); border-color: var(--accent); }
  .gf-pill.active { background: var(--accent); color: #fff; border-color: var(--accent); font-weight: 600; }
  .gf-cnt { opacity: 0.78; font-size: 11px; }
  .legend { display: flex; gap: 10px; font-size: 12px; color: var(--muted); }
  .legend span::before { content: ''; display: inline-block; width: 8px; height: 8px; border-radius: 2px; margin-right: 4px; background: var(--c); border: 1px solid var(--border); }
  @media (max-width: 1300px) { .legend { display: none; } }
  .import { margin: 10px 14px 0; }
  .cols { flex: 1; display: grid; grid-template-columns: repeat(5, minmax(200px, 1fr)); gap: 10px; padding: 12px 14px; align-items: start; }
  .col { background: var(--panel2); border-radius: 8px; padding: 8px; display: flex; flex-direction: column; gap: 8px; min-width: 0; }
  .col h3 { margin: 2px 4px; font-size: 12px; display: flex; justify-content: space-between; cursor: help; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 9px; display: flex; flex-direction: column; gap: 6px; min-width: 0; }
  .n { font-weight: 600; color: var(--text); text-decoration: none; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .n:hover { color: var(--accent); }
  .small { font-size: 12px; }
  .acts { flex-wrap: wrap; gap: 6px; }
  .pad { padding: 4px; }
  a { color: var(--accent); }
  @media (max-width: 1100px) { .cols { grid-template-columns: repeat(3, minmax(200px, 1fr)); } .strip { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
  @media (max-width: 768px) {
    .cols { grid-template-columns: 1fr; padding: 10px; }
    .strip { grid-template-columns: repeat(2, minmax(0, 1fr)); padding: 10px; gap: 8px; }
    .toolbar { padding: 8px 10px 0; flex-wrap: wrap; }
  }
</style>
