<script lang="ts">
  // 个人汉化包：自己玩游戏时，把启用的 mod 里缺中文的条目补上，打成一个包放在加载列表最后。
  import { api } from '../lib/api';
  import { app, submit, toast } from '../lib/app.svelte';
  import { t, tr } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import { when, wan, type Settings } from '../lib/types';

  type GameRow = { id: string; appid: number; game_dir: string | null };
  type GameMod = { order: number; name: string; core: boolean; workshop_id: number | null; root: string; langs: string[]; excluded: boolean };
  type Mods = { game_dir: string; running: string | null; pack_installed: boolean; mods: GameMod[] };
  type Plan = { name: string; order: number; mod_id: number | null; keys: number; covered: number; packed: number; missing: number; missing_chars: number; from: string | null; has_update: boolean };
  type Preview = {
    mods: Plan[]; skipped: { name: string; why: string }[]; pack: { entries: number; updated_at: number } | null;
    game_dir: string; running: string | null; mt_engines: number; mt_budget: number | null;
  };

  let games = $state<GameRow[]>([]);
  let game = $state<string | null>(null);
  let mods = $state<Mods | string | null>(null);
  let pv = $state<Preview | string | null>(null);
  let settings = $state<Settings | null>(null);
  let useMt = $state(true);
  let showHelp = $state(false);

  const gameName = (id: string) => app.overview?.games.find((g) => g.id === id)?.name ?? id;

  $effect(() => {
    api.get<{ items: GameRow[] }>('/api/games').then((r) => {
      games = r.items;
      if (!game) {
        const wsMatch = app.activeGame !== 'all' ? r.items.find((g) => g.id.toLowerCase() === app.activeGame) : undefined;
        game = (wsMatch ?? r.items.find((g) => g.game_dir) ?? r.items[0])?.id ?? null;
      }
    });
    api.get<Settings>('/api/settings').then((s) => (settings = s)).catch(() => {});
  });
  let lastWsGame = app.activeGame;
  $effect(() => {
    const g = app.activeGame;
    if (g !== lastWsGame) {
      lastWsGame = g;
      if (g !== 'all' && games.some((x) => x.id.toLowerCase() === g)) {
        game = g;
      }
    }
  });

  let gen = 0;
  async function load(id: string, withPreview: boolean) {
    const my = ++gen;
    try {
      const m = await api.get<Mods>(`/api/games/${id}/mods`);
      if (my === gen) mods = m;
    } catch (e) {
      if (my === gen) mods = (e as Error).message;
      return;
    }
    if (!withPreview) return;
    try {
      const p = await api.get<Preview>(`/api/games/${id}/play/preview`);
      if (my === gen) pv = p;
    } catch (e) {
      if (my === gen) pv = (e as Error).message;
    }
  }
  $effect(() => {
    const id = game;
    void app.version;
    if (!id) return;
    const g = games.find((x) => x.id === id);
    if (!g?.game_dir) {
      mods = t('play.notFoundInSteam');
      return;
    }
    load(id, true);
  });

  const m = $derived(typeof mods === 'object' ? mods : null);
  const p = $derived(typeof pv === 'object' ? pv : null);
  const running = $derived(p?.running ?? m?.running ?? null);
  const installed = $derived(!!p?.pack || !!m?.pack_installed);
  const rows = $derived((m?.mods ?? []).filter((x) => !x.core));
  const planOf = (x: GameMod) => p?.mods.find((q) => q.order === x.order);
  const skipWhy = (x: GameMod) => p?.skipped.find((s) => s.name === x.name)?.why;
  // 没有英文的纯汉化包：不进表，只在表下一行带过。
  const pureZh = $derived(p ? rows.filter((x) => !x.excluded && !planOf(x) && skipWhy(x) === '没有英文文本') : []);
  const tableRows = $derived(rows.filter((x) => !pureZh.includes(x)));

  const missing = $derived(p ? p.mods.reduce((a, q) => a + q.missing, 0) : 0);
  const missingChars = $derived(p ? p.mods.reduce((a, q) => a + q.missing_chars, 0) : 0);
  const packed = $derived(p ? p.mods.reduce((a, q) => a + q.packed, 0) : 0);
  const coveredMods = $derived(p ? p.mods.filter((q) => q.keys > 0 && q.missing === 0 && q.packed === 0).length : 0);
  const needMods = $derived(p ? p.mods.filter((q) => q.missing + q.packed > 0).length : 0);
  const noMt = $derived(!!p && p.mt_engines === 0);
  const budgetOk = $derived(!p || p.mt_budget === null || p.mt_budget >= missingChars);
  const auto = $derived(!!game && !!settings?.auto_play.includes(game));

  function fromText(q: Plan | undefined) {
    if (!q) return '';
    const parts: string[] = [];
    if (q.covered) parts.push(q.from ?? t('play.otherPack'));
    if (q.packed) parts.push(t('play.fromDb', { n: q.packed }));
    return parts.join(' + ') || '—';
  }

  async function setExcluded(x: GameMod, exclude: boolean) {
    if (!game) return;
    try {
      await api.put(`/api/games/${game}/exclude`, { root: x.root, exclude });
      x.excluded = exclude;
      load(game, true);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  function install() {
    if (!game) return;
    submit({ kind: 'play_sync', game, no_engines: !useMt || noMt });
  }
  function uninstall() {
    if (game && confirm(t('play.uninstallConfirm'))) submit({ kind: 'play_remove', game });
  }
  async function setAuto(on: boolean) {
    if (!settings || !game) return;
    const next = { ...settings, auto_play: on ? [...new Set([...settings.auto_play, game])] : settings.auto_play.filter((g) => g !== game) };
    try {
      settings = await api.put<Settings>('/api/settings', next);
    } catch (e) {
      toast((e as Error).message);
    }
  }

  const btnText = $derived(installed ? t('play.btnUpdate') : t('play.btnInstall'));
  const nothing = $derived(!!p && missing + packed === 0);
</script>

<div class="page play">
  <div class="row head">
    <h2>{t('play.title')}</h2>
    <span class="helpwrap">
      <button class="q" aria-expanded={showHelp} aria-label={t('play.whatIsThis')} onclick={() => (showHelp = !showHelp)}>?</button>
      {#if showHelp}
        <button class="scrim" aria-label={t('common.close')} onclick={() => (showHelp = false)}></button>
        <div class="pop" role="dialog">
          <b>{t('play.helpBold')}</b>{t('play.helpBody')}
          <br /><br />{t('play.helpAuthor')} <b>{t('play.helpAuthorPath')}</b>.
        </div>
      {/if}
    </span>
    <span class="grow"></span>
    {#if games.length > 1}
      <select class="input" style="width:170px" bind:value={game} aria-label={t('common.game')}>
        {#each games as g}<option value={g.id}>{gameName(g.id)}</option>{/each}
      </select>
    {:else if game}<span class="muted">{gameName(game)}</span>{/if}
  </div>

  {#if typeof mods === 'string'}
    <div class="error">{mods}</div>
  {:else if !m}
    <div class="muted">{t('common.loading')}</div>
  {:else}
    <div class="status">
      <div class="kv"><span>{t('play.status')}</span><span class="big" class:ok={installed}>{installed ? t('board.installed') : t('board.notInstalled')}</span></div>
      {#if installed && p?.pack}
        <div class="kv"><span>{t('play.inPack')}</span><b>{t('common.units', { n: p.pack.entries })}</b></div>
        <div class="kv"><span>{t('play.lastUpdated')}</span><b>{when(p.pack.updated_at)}</b></div>
      {:else}
        <div class="kv"><span>{t('play.enabledMods')}</span><b>{rows.length}</b></div>
      {/if}
      {#if p}
        <div class="kv"><span>{t('play.covered')}</span><b>{t('play.coveredCount', { n: coveredMods })}</b></div>
        <div class="kv"><span>{t('play.needFill')}</span><b class:warn={missing > 0}>{t('play.coveredCount', { n: needMods })}{missing ? ` · ${t('common.units', { n: missing })}` : ''}</b></div>
      {:else if typeof pv !== 'string'}
        <div class="kv"><span>{t('play.needFill')}</span><b class="muted">{t('common.calculating')}</b></div>
      {/if}
      <span class="grow"></span>
      <div class="side">
        {#if running}<span class="pill warn">{t('play.runningWarn', { act: installed ? t('play.actUpdate') : t('play.actInstall') })}</span>{/if}
        <span class="muted tiny" title={m.game_dir}>{t('play.gameDir', { dir: m.game_dir })}</span>
        <button class="ib sm box" onclick={() => game && submit({ kind: 'vanilla', game })} title={t('play.importVanillaTitle')} aria-label={t('play.importVanillaLabel')}><Icon name="download" size={13} /></button>
      </div>
    </div>

    <table class="grid">
      <thead><tr>
        <th style="width:34px" title={tr('取消勾选：这个 mod 不进汉化包', 'Uncheck to exclude this mod')}></th>
        <th>{t('play.colMod')}</th>
        <th title={t('play.colFromHint')}>{t('play.colFrom')}</th>
        <th class="num" title={t('play.colKeysHint')}>{t('play.colKeys')}</th>
        <th style="width:140px" title={t('play.colCoverageHint')}>{t('play.colCoverage')}</th>
        <th class="num" title={t('play.colMissingHint')}>{t('play.colMissing')}</th>
        <th></th>
      </tr></thead>
      <tbody>
        {#each tableRows as x (x.root)}
          {@const q = planOf(x)}
          <tr class:off={x.excluded}>
            <td><input type="checkbox" checked={!x.excluded} onchange={(e) => setExcluded(x, !(e.currentTarget as HTMLInputElement).checked)} aria-label={x.name} /></td>
            <td>{x.name}{#if q?.has_update}<span class="pill info">{t('modStatus.has_update')}</span>{/if}<div class="muted tiny">{x.workshop_id ? `${t('common.workshop')} ${x.workshop_id}` : t('common.local')}</div></td>
            {#if x.excluded}
              <td class="muted small" colspan="5">{t('play.excluded')}</td>
            {:else if q}
              <td class="small" class:muted={!q.packed}>{fromText(q)}</td>
              <td class="num">{q.keys}</td>
              <td><div class="mini" title={tr(`已有中文 ${q.covered} · 进包 ${q.packed} · 还缺 ${q.missing}`, `Covered ${q.covered} · Packed ${q.packed} · Missing ${q.missing}`)}>
                <i style="width:{(q.covered * 100) / Math.max(q.keys, 1)}%;background:var(--ok)"></i>
                <i style="width:{(q.packed * 100) / Math.max(q.keys, 1)}%;background:var(--accent)"></i>
                <i style="width:{(q.missing * 100) / Math.max(q.keys, 1)}%;background:var(--warn)"></i>
              </div></td>
              <td class="num" class:warn={q.missing > 0} class:ok={q.missing === 0}>{q.missing}</td>
              <td>{#if q.mod_id && q.missing > 0}<a class="ib sm" href={'#/mod/' + q.mod_id + '?f=untranslated'} title={tr('查看未翻译条目', 'View untranslated units')} aria-label={tr('查看条目', 'View units')}><Icon name="jump" size={13} /></a>{/if}</td>
            {:else if p}
              <td class="muted small" colspan="5">{skipWhy(x) ?? ''}</td>
            {:else}
              <td class="muted small" colspan="5">{typeof pv === 'string' ? '' : t('common.calculating')}</td>
            {/if}
          </tr>
        {:else}
          <tr><td colspan="7" class="muted">{t('play.noMods')}</td></tr>
        {/each}
      </tbody>
    </table>
    {#if pureZh.length}<div class="muted tiny note">{t('play.pureZhNote', { n: pureZh.length, names: pureZh.map((x) => x.name).join(', ') })}</div>{/if}
    {#if typeof pv === 'string'}<div class="error small note">{t('play.previewFailed', { err: pv })}</div>{/if}

    <div class="foot">
      {#if !p}
        <span class="small muted">{t('play.calcMissing')}</span>
      {:else if nothing}
        <span class="small">{installed ? t('play.allCoveredInstalled') : t('play.allCoveredNew')}</span>
      {:else if missing === 0}
        <span class="small">{t('play.packOnly', { n: packed })}</span>
      {:else if noMt || !useMt}
        <span class="small">{t('play.tmOnly', { n: missing })}{#if noMt} · <a href="#/engines">{t('play.addEngines')}</a> {t('play.addEnginesSuffix')}{/if}</span>
      {:else}
        <span class="small">{tr(`补 ${missing} 条：先用翻译记忆，剩下的机翻（最多约 ${wan(missingChars)} 字 · `, `Fill ${missing} units: TM first, then MT/LLM (~${missingChars} chars max · `)}<span class:warn={!budgetOk}>{budgetOk ? tr('本月额度够', 'Quota OK') : tr('本月额度可能不够', 'Quota may be low')}</span>)</span>
      {/if}
      <span class="grow"></span>
      {#if installed}
        <label class="small row chk" title={t('play.autoUpdateHint')}><input type="checkbox" checked={auto} onchange={(e) => setAuto((e.currentTarget as HTMLInputElement).checked)} />{t('play.autoUpdate')}</label>
      {/if}
      {#if p && missing > 0 && !noMt}
        <label class="small row chk"><input type="checkbox" bind:checked={useMt} />{t('play.useMt')}</label>
      {/if}
      {#if installed}<button class="btn ghost" disabled={!!running} onclick={uninstall}>{t('play.uninstall')}</button>{/if}
      <button class="btn pri" disabled={!!running || !p || (nothing && !installed)} title={running ? t('play.exitGameFirst') : undefined} onclick={install}>{btnText}</button>
    </div>
  {/if}
</div>

<style>
  .play { display: flex; flex-direction: column; }
  .head h2 { margin: 0; }
  .small { font-size: 12px; } .tiny { font-size: 11px; }
  .helpwrap { position: relative; }
  .q { width: 16px; height: 16px; border-radius: 50%; border: 1px solid var(--border); background: none; color: var(--muted); font-size: 10px; cursor: pointer; padding: 0; line-height: 14px; }
  .scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 9; cursor: default; }
  .pop { position: absolute; left: 0; top: 22px; z-index: 10; width: 320px; padding: 10px 12px; border: 1px solid var(--border); border-radius: 8px; background: var(--panel); color: var(--muted); box-shadow: 0 10px 30px rgba(0, 0, 0, .3); font-size: 12px; }
  .pop b { color: var(--text); }
  .status { display: flex; align-items: center; gap: 22px; padding: 12px 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); margin-top: 12px; }
  .kv { display: flex; flex-direction: column; } .kv span:first-child { font-size: 11px; color: var(--muted); }
  .big { font-size: 20px; font-weight: 700; }
  .side { display: flex; flex-direction: column; align-items: flex-end; gap: 3px; min-width: 0; max-width: 45%; }
  .side .tiny { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 100%; }
  .link { border: 0; background: none; color: var(--accent); cursor: pointer; padding: 0; }
  table { margin-top: 12px; }
  .num { text-align: right; font-variant-numeric: tabular-nums; }
  tr.off td { opacity: .5; }
  .mini { display: flex; height: 6px; width: 120px; border-radius: 99px; overflow: hidden; background: var(--panel2); }
  .mini i { display: block; height: 100%; }
  .pill { margin-left: 6px; background: var(--panel2); color: var(--muted); }
  .pill.warn { background: var(--warn-bg); color: var(--warn); margin: 0; }
  .pill.info { background: var(--info-bg); color: var(--info); }
  .note { margin-top: 6px; }
  .ok { color: var(--ok); } .warn { color: var(--warn); }
  .foot { position: sticky; bottom: -16px; margin: 14px -20px -16px; padding: 10px 20px; background: var(--panel); border-top: 1px solid var(--border); display: flex; align-items: center; gap: 12px; margin-top: auto; }
  .chk { gap: 4px; color: var(--muted); cursor: pointer; }
  .btn.ghost { border-color: transparent; background: none; color: var(--muted); }
  a { color: var(--accent); }
</style>
