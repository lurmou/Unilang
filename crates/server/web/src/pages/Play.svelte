<script lang="ts">
  // 个人汉化包：自己玩游戏时，把启用的 mod 里缺中文的条目补上，打成一个包放在加载列表最后。
  import { api } from '../lib/api';
  import { app, submit, toast } from '../lib/app.svelte';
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
      if (!game) game = (r.items.find((g) => g.game_dir) ?? r.items[0])?.id ?? null;
    });
    api.get<Settings>('/api/settings').then((s) => (settings = s)).catch(() => {});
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
      mods = '在 Steam 库里没找到这个游戏';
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
    if (q.covered) parts.push(q.from ?? '其他包');
    if (q.packed) parts.push(`库里已译 ${q.packed} 条`);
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
    if (game && confirm('卸载个人汉化包，并从加载列表移除？\n\n加载列表会先备份。以后可以随时重新安装。')) submit({ kind: 'play_remove', game });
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

  const btnText = $derived(installed ? '更新汉化包' : '安装汉化包');
  const nothing = $derived(!!p && missing + packed === 0);
</script>

<div class="page play">
  <div class="row head">
    <h2>个人汉化包</h2>
    <span class="helpwrap">
      <button class="q" aria-expanded={showHelp} aria-label="这是什么" onclick={() => (showHelp = !showHelp)}>?</button>
      {#if showHelp}
        <button class="scrim" aria-label="关闭" onclick={() => (showHelp = false)}></button>
        <div class="pop" role="dialog">
          <b>给自己玩游戏用的。</b>把你启用的 mod 里还没中文的条目补上，打成一个「Unilang 自动汉化」包，放在加载列表最后。不改任何原 mod 文件，随时可卸载。
          <br /><br />给作者交稿请用 <b>编辑 → 导出给作者</b>。
        </div>
      {/if}
    </span>
    <span class="grow"></span>
    {#if games.length > 1}
      <select class="input" style="width:170px" bind:value={game} aria-label="游戏">
        {#each games as g}<option value={g.id}>{gameName(g.id)}</option>{/each}
      </select>
    {:else if game}<span class="muted">{gameName(game)}</span>{/if}
  </div>

  {#if typeof mods === 'string'}
    <div class="error">{mods}</div>
  {:else if !m}
    <div class="muted">读取中…</div>
  {:else}
    <div class="status">
      <div class="kv"><span>状态</span><span class="big" class:ok={installed}>{installed ? '已安装' : '未安装'}</span></div>
      {#if installed && p?.pack}
        <div class="kv"><span>包里</span><b>{p.pack.entries} 条</b></div>
        <div class="kv"><span>上次更新</span><b>{when(p.pack.updated_at)}</b></div>
      {:else}
        <div class="kv"><span>启用的 mod</span><b>{rows.length}</b></div>
      {/if}
      {#if p}
        <div class="kv"><span>已有中文</span><b>{coveredMods} 个</b></div>
        <div class="kv"><span>需要补</span><b class:warn={missing > 0}>{needMods} 个{missing ? ` · ${missing} 条` : ''}</b></div>
      {:else if typeof pv !== 'string'}
        <div class="kv"><span>需要补</span><b class="muted">计算中…</b></div>
      {/if}
      <span class="grow"></span>
      <div class="side">
        {#if running}<span class="pill warn">游戏运行中 · 退出后才能{installed ? '更新' : '安装'}</span>{/if}
        <span class="muted tiny" title={m.game_dir}>游戏目录 {m.game_dir}</span>
        <button class="ib sm box" onclick={() => game && submit({ kind: 'vanilla', game })} title="导入游戏本体官方中文到翻译记忆与术语库" aria-label="导入本体官译"><Icon name="download" size={13} /></button>
      </div>
    </div>

    <table class="grid">
      <thead><tr>
        <th style="width:34px" title="取消勾选：这个 mod 不进汉化包"></th>
        <th>启用的 mod</th>
        <th title="已经提供中文的包；Unilang 不会覆盖它">中文从哪来</th>
        <th class="num" title="mod 的英文条目数">条目</th>
        <th style="width:140px" title="绿：已有中文　蓝：库里已译，会进包　黄：还缺">覆盖</th>
        <th class="num" title="安装时用翻译记忆和机翻补">还缺</th>
        <th></th>
      </tr></thead>
      <tbody>
        {#each tableRows as x (x.root)}
          {@const q = planOf(x)}
          <tr class:off={x.excluded}>
            <td><input type="checkbox" checked={!x.excluded} onchange={(e) => setExcluded(x, !(e.currentTarget as HTMLInputElement).checked)} aria-label="汉化 {x.name}" /></td>
            <td>{x.name}{#if q?.has_update}<span class="pill info">有更新</span>{/if}<div class="muted tiny">{x.workshop_id ? '创意工坊 ' + x.workshop_id : '本地'}</div></td>
            {#if x.excluded}
              <td class="muted small" colspan="5">不汉化</td>
            {:else if q}
              <td class="small" class:muted={!q.packed}>{fromText(q)}</td>
              <td class="num">{q.keys}</td>
              <td><div class="mini" title="已有中文 {q.covered} · 进包 {q.packed} · 还缺 {q.missing}">
                <i style="width:{(q.covered * 100) / Math.max(q.keys, 1)}%;background:var(--ok)"></i>
                <i style="width:{(q.packed * 100) / Math.max(q.keys, 1)}%;background:var(--accent)"></i>
                <i style="width:{(q.missing * 100) / Math.max(q.keys, 1)}%;background:var(--warn)"></i>
              </div></td>
              <td class="num" class:warn={q.missing > 0} class:ok={q.missing === 0}>{q.missing}</td>
              <td>{#if q.mod_id && q.missing > 0}<a class="ib sm" href={'#/mod/' + q.mod_id + '?f=untranslated'} title="查看未翻译条目" aria-label="查看条目"><Icon name="jump" size={13} /></a>{/if}</td>
            {:else if p}
              <td class="muted small" colspan="5">{skipWhy(x) ?? ''}</td>
            {:else}
              <td class="muted small" colspan="5">{typeof pv === 'string' ? '' : '计算中…'}</td>
            {/if}
          </tr>
        {:else}
          <tr><td colspan="7" class="muted">游戏里没有启用 mod。</td></tr>
        {/each}
      </tbody>
    </table>
    {#if pureZh.length}<div class="muted tiny note">另有 {pureZh.length} 个纯汉化包（{pureZh.map((x) => x.name).join('、')}）没有英文，不需要处理。</div>{/if}
    {#if typeof pv === 'string'}<div class="error small note">预览失败：{pv}</div>{/if}

    <div class="foot">
      {#if !p}
        <span class="small muted">正在计算要补多少…</span>
      {:else if nothing}
        <span class="small">都有中文了{installed ? '，汉化包里没有要更新的' : '，不需要汉化包'}</span>
      {:else if missing === 0}
        <span class="small">把库里已译的 <b>{packed}</b> 条打进包，不用机翻</span>
      {:else if noMt || !useMt}
        <span class="small">补 <b>{missing}</b> 条：只用翻译记忆{#if noMt} · <a href="#/engines">添加机翻引擎</a>可以补得更全{/if}</span>
      {:else}
        <span class="small">补 <b>{missing}</b> 条：先用翻译记忆，剩下的机翻（最多约 {wan(missingChars)} 字 · <span class:warn={!budgetOk}>{budgetOk ? '本月额度够' : '本月额度可能不够'}</span>）</span>
      {/if}
      <span class="grow"></span>
      {#if installed}
        <label class="small row chk" title="后台定时检查 mod 更新后自动补；游戏运行时会跳过"><input type="checkbox" checked={auto} onchange={(e) => setAuto((e.currentTarget as HTMLInputElement).checked)} />自动更新</label>
      {/if}
      {#if p && missing > 0 && !noMt}
        <label class="small row chk"><input type="checkbox" bind:checked={useMt} />用机翻</label>
      {/if}
      {#if installed}<button class="btn ghost" disabled={!!running} onclick={uninstall}>卸载</button>{/if}
      <button class="btn pri" disabled={!!running || !p || (nothing && !installed)} title={running ? '先退出游戏' : undefined} onclick={install}>{btnText}</button>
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
