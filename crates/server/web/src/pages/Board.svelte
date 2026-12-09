<script lang="ts">
  import { api, downloadModZip, pickPath, uploadModZip } from '../lib/api';
  import { app, go, submit, toast, trackAutoOpenJob } from '../lib/app.svelte';
  import { t, type MessageKey } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import StatusPill from '../lib/StatusPill.svelte';
  import StackBar, { SEGMENTS } from '../lib/StackBar.svelte';
  import AdvicePill from '../lib/AdvicePill.svelte';
  import Welcome from '../lib/Welcome.svelte';
  import TranslateButton from '../lib/TranslateButton.svelte';
  import { num, when, type EngineRow, type ModRow, type ModStatus } from '../lib/types';

  const columns: { titleKey: MessageKey; hintKey: MessageKey; statuses: ModStatus[] }[] = [
    { titleKey: 'board.colUpdate', hintKey: 'board.colUpdateHint', statuses: ['has_update'] },
    { titleKey: 'board.colInProgress', hintKey: 'board.colInProgressHint', statuses: ['new', 'in_progress'] },
    { titleKey: 'board.colReview', hintKey: 'board.colReviewHint', statuses: ['awaiting_review'] },
    { titleKey: 'board.colDone', hintKey: 'board.colDoneHint', statuses: ['complete', 'published'] },
    { titleKey: 'board.colRemoved', hintKey: 'board.colRemovedHint', statuses: ['removed'] },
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
  const activeGameId = $derived(
    selectedGame !== 'all'
      ? selectedGame
      : gameChoices.length === 1
        ? gameChoices[0].id
        : null,
  );
  const pending = $derived(mods.reduce((a, m) => a + m.counts.needs_review + m.counts.draft + m.doubt, 0));

  type RescanReport = {
    gameId: string;
    scannedMods: number;
    scannedUnits: number;
    flaggedUnits: number;
    tmPurged: number;
    byMod: { modId: number; modName: string; flagged: number }[];
  };
  let rescanning = $state(false);
  let rescanDlg = $state<RescanReport | null>(null);
  let queueingDoubt = $state(false);

  async function runGameRescan() {
    if (!activeGameId || rescanning) return;
    rescanning = true;
    try {
      const r = await api.post<Omit<RescanReport, 'gameId'>>('/api/qa/rescan', {
        game_id: activeGameId,
        purge_tm: true,
      });
      rescanDlg = { gameId: activeGameId, ...r };
    } catch (e) {
      toast((e as Error).message);
    } finally {
      rescanning = false;
    }
  }

  async function runRetranslateDoubt() {
    if (!rescanDlg || queueingDoubt) return;
    queueingDoubt = true;
    try {
      const r = await api.post<{ queuedMods: number; doubtUnits: number; jobIds: number[] }>(
        `/api/games/${encodeURIComponent(rescanDlg.gameId)}/retranslate-doubt`,
        {},
      );
      toast(t('board.retranslateQueued', { mods: r.queuedMods, units: r.doubtUnits }));
      rescanDlg = null;
    } catch (e) {
      toast((e as Error).message);
    } finally {
      queueingDoubt = false;
    }
  }

  let engines = $state<EngineRow[] | null>(null);
  let packs = $state<{ id: string; installed: boolean; error?: string }[]>([]);

  $effect(() => {
    void app.version;
    api.get<{ items: EngineRow[] }>('/api/engines').then((r) => (engines = r.items)).catch(() => (engines = []));
    api.get<{ items: { id: string; game_dir: string | null }[] }>('/api/games').then(async (r) => {
      packs = await Promise.all(
        r.items.map(async (g) => {
          if (!g.game_dir) return { id: g.id, installed: false, error: t('board.gameNotFound') };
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
      toast(t('board.zipDetected', { game: r.game_name }));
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
    if (confirm(t('board.exportConfirm', { name: m.name, root: m.root }))) {
      submit({ kind: 'export', mod_id: m.id });
    }
  }
</script>

<div class="board">
  <div class="strip">
    <div class="stat"><div class="muted">{t('board.statMods')}</div><div class="v">{mods.length}</div><div class="muted">{t('board.statTm', { n: num(app.overview?.tm_count ?? 0) })}</div></div>
    <div class="stat">
      <div class="muted">{t('board.statPending')}</div>
      <div class="v" class:warn={pending > 0}>{pending}</div>
      <div class="muted">{t('board.statPendingSub')}</div>
    </div>
    <div class="stat">
      <div class="muted">{t('board.statUsage')}</div>
      <div class="v">{num(used)}</div>
      <div class="muted">
        {#if engines === null}{t('common.loading')}{:else if engines.length === 0}{t('board.noEngine')}<a href="#/engines">{t('board.viewEngines')}</a>){:else}{engines.filter((e) => e.enabled).map((e) => e.id).join(', ') || t('board.noEnabledEngine')}{/if}
      </div>
    </div>
    <div class="stat">
      <div class="muted">{t('board.statPack')}</div>
      {#each packs as p}
        <div class="row"><span class="v sm" class:ok={p.installed}>{p.installed ? t('board.installed') : t('board.notInstalled')}</span><span class="muted">{p.id}{p.error ? ': ' + p.error : ''}</span></div>
      {:else}<div class="muted">—</div>{/each}
      <a href="#/play">{t('board.manage')}</a>
    </div>
  </div>

  <div class="toolbar row">
    <input type="file" accept=".zip" bind:this={zipInput} onchange={onZipPick} style="display:none" />
    <button class="ib pri" disabled={uploadingZip} onclick={() => zipInput?.click()} title={uploadingZip ? t('board.uploadingZip') : t('board.uploadZipTitle')} aria-label={t('board.uploadZip')}><Icon name="archive" size={15} /></button>
    {#if !app.serverMode}
      <button class="ib box" onclick={() => (showImport = !showImport)} title={t('board.importModTitle')} aria-label={t('board.importMod')}><Icon name="plus" size={15} /></button>
    {/if}
    <button class="ib box" onclick={() => submit({ kind: 'tm_rebuild' })} title={t('board.tmRebuildTitle')} aria-label={t('board.tmRebuild')}><Icon name="database" size={14} /></button>
    {#if activeGameId}
      <button class="btn sm" disabled={rescanning} onclick={runGameRescan} title={t('board.rescanTitle')}>
        {rescanning ? t('board.rescanning') : t('board.rescanBtn')}
      </button>
    {/if}
    {#if gameChoices.length > 1}
      <div class="game-filter" role="tablist" aria-label={t('board.filterByGame')}>
        <button
          class="gf-pill"
          class:active={selectedGame === 'all'}
          role="tab"
          aria-selected={selectedGame === 'all'}
          onclick={() => setGameFilter('all')}
        >{t('common.all')} <span class="gf-cnt">{allMods.length}</span></button>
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
        {#each SEGMENTS as s}<span style="--c:{s.color}">{t(s.labelKey)}</span>{/each}
      </div>
      <span class="muted">{t('board.totalSummary', { mods: mods.length, chars: num(totalChars) })}</span>
    {/if}
    <AdvicePill />
  </div>
  {#if showImport}
    <form class="import box row" onsubmit={(e) => { e.preventDefault(); doImport(); }}>
      <select class="input" style="width:150px" bind:value={impGame} aria-label={t('common.game')}>
        {#each app.overview?.games ?? [] as g}<option value={g.id}>{g.name}</option>{/each}
      </select>
      <input class="input grow" bind:value={impRoot} placeholder={t('board.modFolderPlaceholder')} aria-label={t('board.modFolderPlaceholder')} />
      <button class="ib box" type="button" onclick={async () => { const p = await pickPath('folder', { title: t('board.pickFolder') }); if (p) impRoot = p; }} title={t('board.pickFolder')} aria-label={t('board.browseFolder')}><Icon name="folder" size={15} /></button>
      <button class="ib pri" type="submit" disabled={!impRoot.trim()} title={t('board.importSubmit')} aria-label={t('board.importSubmit')}><Icon name="check" size={15} /></button>
      <button class="ib" type="button" onclick={() => (showImport = false)} title={t('common.cancel')} aria-label={t('common.cancel')}><Icon name="x" size={15} /></button>
    </form>
  {/if}

  {#if mods.length === 0}
    {#if !showImport}<Welcome onManual={() => (showImport = true)} />{/if}
  {:else}
    <div class="cols">
      {#each columns as c}
        {@const list = mods.filter((m) => c.statuses.includes(m.status))}
        <section class="col" aria-label={t(c.titleKey)}>
          <h3 title={t(c.hintKey)}>{t(c.titleKey)} <span class="muted">{list.length}</span></h3>
          {#each list as m (m.id)}
            <article class="card">
              <div class="row"><a class="n grow" href={'#/mod/' + m.id} title={m.root}>{m.name}</a><StatusPill status={m.status} /></div>
              <div class="muted small">{m.game_id}{m.workshop_id ? ` · ${t('common.workshop')} ${m.workshop_id}` : ''}</div>
              <StackBar counts={m.counts} />
              <div class="muted small">
                <span title={t('board.charsTooltip', { total: m.chars, todo: m.chars_todo })}>{t('common.units', { n: m.counts.untranslated + m.counts.draft + m.counts.translated + m.counts.reviewed + m.counts.final_ + m.counts.needs_review })} · {t('common.chars', { n: num(m.chars) })}</span>
                · <span title={t('board.translatedPctHint')}>{t('board.translatedPct', { pct: m.percent })}</span>
                {#if m.counts.needs_review}· <span class="warn">{t('board.needsReview', { n: m.counts.needs_review })}</span>{/if}
                {#if m.counts.draft}· {t('board.draft', { n: m.counts.draft })}{/if}
                {#if m.doubt}· <span class="danger">{t('board.doubt', { n: m.doubt })}</span>{/if}
              </div>
              {#if m.remote_time_updated && m.status === 'has_update'}<div class="muted small">{t('board.workshopUpdated', { time: when(m.remote_time_updated) })}</div>{/if}
              <div class="row acts">
                <button class="ib sm pri" onclick={() => go('#/mod/' + m.id)} title={t('board.openEditor')} aria-label={t('board.reviewAction')}><Icon name="edit" size={13} /></button>
                {#if hasUntranslated(m)}
                  <button class="ib sm box" onclick={() => submit({ kind: 'pretranslate', mod_id: m.id })} title={t('board.pretranslateTitle')} aria-label={t('board.pretranslate')}><Icon name="database" size={13} /></button>
                  <TranslateButton modId={m.id} />
                {/if}
                <button class="ib sm box" onclick={() => exportMod(m)} title={app.serverMode ? t('board.exportZipTitle') : t('board.exportDirTitle')} aria-label={t('board.export')}><Icon name="upload" size={13} /></button>
                {#if !app.serverMode}
                  <button class="ib sm box" onclick={() => downloadModZip(m.id).catch((e) => toast((e as Error).message))} title={t('board.exportZipTitle')} aria-label={t('board.downloadZip')}><Icon name="download" size={13} /></button>
                {/if}
              </div>
            </article>
          {:else}
            <div class="muted small pad">{t('common.none')}</div>
          {/each}
        </section>
      {/each}
    </div>
  {/if}

  {#if rescanDlg}
    <div class="rescan-wrap" role="presentation" onclick={() => (rescanDlg = null)}>
      <div class="rescan-dlg" role="dialog" aria-label={t('board.rescanModalTitle', { game: rescanDlg.gameId })} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
        <div class="row" style="margin-bottom:8px">
          <b class="grow">{t('board.rescanModalTitle', { game: gameNameMap.get(rescanDlg.gameId) ?? rescanDlg.gameId })}</b>
          <button class="btn sm" onclick={() => (rescanDlg = null)}>{t('common.close')}</button>
        </div>
        <div class="small" style="margin-bottom:10px">
          {t('board.rescanStats', {
            mods: rescanDlg.scannedMods,
            units: num(rescanDlg.scannedUnits),
            flagged: rescanDlg.flaggedUnits,
            tm: rescanDlg.tmPurged,
          })}
        </div>
        {#if rescanDlg.byMod.length > 0}
          <div class="rescan-list">
            {#each rescanDlg.byMod as item (item.modId)}
              <div class="row small rescan-row">
                <a class="grow" href={'#/mod/' + item.modId + '?f=doubt'} onclick={() => (rescanDlg = null)}>{item.modName}</a>
                <span class="danger">{t('board.doubt', { n: item.flagged })}</span>
              </div>
            {/each}
          </div>
        {:else}
          <div class="muted small" style="margin-bottom:10px">{t('board.rescanClean')}</div>
        {/if}
        <div class="row" style="justify-content:flex-end;gap:8px;margin-top:10px">
          <button class="btn sm" onclick={() => (rescanDlg = null)}>{t('common.close')}</button>
          {#if rescanDlg.flaggedUnits > 0}
            <button class="btn sm pri" disabled={queueingDoubt} onclick={runRetranslateDoubt}>
              {t('board.retranslateDoubtBtn', { n: rescanDlg.flaggedUnits })}
            </button>
          {/if}
        </div>
      </div>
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
  .rescan-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.28); display: grid; place-items: center; z-index: 30; }
  .rescan-dlg { width: min(560px, 92vw); max-height: 82vh; overflow: auto; background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 14px 16px; box-shadow: 0 12px 40px rgba(0, 0, 0, 0.32); }
  .rescan-list { display: flex; flex-direction: column; gap: 6px; max-height: 44vh; overflow: auto; padding: 6px 8px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg); }
  .rescan-row { justify-content: space-between; gap: 8px; }
  a { color: var(--accent); }
  @media (max-width: 1100px) { .cols { grid-template-columns: repeat(3, minmax(200px, 1fr)); } .strip { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
  @media (max-width: 768px) {
    .cols { grid-template-columns: 1fr; padding: 10px; }
    .strip { grid-template-columns: repeat(2, minmax(0, 1fr)); padding: 10px; gap: 8px; }
    .toolbar { padding: 8px 10px 0; flex-wrap: wrap; }
  }
</style>
