<script lang="ts">
  // 第一次打开（库里一个 mod 都没有）时占据看板中间：选游戏 → 选 mod → 开始。
  import { api } from './api';
  import { app, submit } from './app.svelte';

  let { onManual }: { onManual: () => void } = $props();

  type GameRow = { id: string; game_dir: string | null };
  type GameMod = { name: string; core: boolean; workshop_id: number | null; root: string; langs: string[] };

  let games = $state<GameRow[] | null>(null);
  let game = $state<string | null>(null);
  let list = $state<GameMod[] | null>(null);
  let err = $state('');
  let pick = $state(new Set<string>());
  let busy = $state(false);

  $effect(() => {
    api.get<{ items: GameRow[] }>('/api/games').then((r) => (games = r.items)).catch((e) => (err = (e as Error).message));
  });

  const name = (id: string) => app.overview?.games.find((g) => g.id === id)?.name ?? id;

  async function choose(id: string) {
    game = id;
    list = null;
    err = '';
    try {
      const r = await api.get<{ mods: GameMod[] }>(`/api/games/${id}/mods`);
      list = r.mods.filter((m) => !m.core);
      pick = new Set(list.map((m) => m.root));
    } catch (e) {
      err = (e as Error).message;
    }
  }

  function toggle(root: string) {
    const s = new Set(pick);
    if (s.has(root)) s.delete(root);
    else s.add(root);
    pick = s;
  }

  async function start() {
    if (!game) return;
    busy = true;
    for (const root of pick) await submit({ kind: 'import', game, root });
    busy = false;
  }
</script>

<div class="wiz">
  <h2>开始汉化</h2>
  <p class="muted">选一个游戏，Unilang 会找到你启用的 mod。</p>

  {#if !game}
    <div class="games">
      {#each games ?? [] as g}
        <button class="btn" class:pri={!!g.game_dir} disabled={!g.game_dir} title={g.game_dir ?? '没在 Steam 库里找到'} onclick={() => choose(g.id)}>
          {name(g.id)}{g.game_dir ? '（已找到）' : '（没找到）'}
        </button>
      {/each}
      <button class="btn" onclick={onManual}>手动选 mod 文件夹…</button>
    </div>
    {#if games === null && !err}<p class="muted small">正在找 Steam 里的游戏…</p>{/if}
  {:else}
    <div class="row head">
      <button class="btn sm" onclick={() => (game = null)}>← 换游戏</button>
      <b class="grow">{name(game)} · 已启用的 mod</b>
      {#if list}<span class="muted small">选了 {pick.size} / {list.length}</span>{/if}
    </div>
    {#if list === null && !err}
      <p class="muted small">读取中…</p>
    {:else if list && list.length === 0}
      <p class="muted small">没有启用的 mod。先在游戏里启用，或者手动选文件夹。</p>
    {:else if list}
      <div class="mods">
        {#each list as m (m.root)}
          <label class="m" title={m.root}>
            <input type="checkbox" checked={pick.has(m.root)} onchange={() => toggle(m.root)} />
            <span class="grow nm">{m.name}</span>
            <span class="muted small">{m.langs.join(' ')}</span>
          </label>
        {/each}
      </div>
      <div class="row end">
        <button class="btn" onclick={onManual}>手动选文件夹…</button>
        <button class="btn pri" disabled={!pick.size || busy} onclick={start}>开始（导入 {pick.size} 个）</button>
      </div>
    {/if}
  {/if}
  {#if err}<p class="error small">{err}</p>{/if}

  <div class="steps">
    <div class="step" class:on={!game}><b>1 选游戏</b><span class="muted small">从 Steam 库自动找</span></div>
    <div class="step" class:on={!!game}><b>2 选 mod</b><span class="muted small">勾选要汉化的</span></div>
    <div class="step"><b>3 开始</b><span class="muted small">导入并对照已有中文</span></div>
  </div>
</div>

<style>
  .wiz { max-width: 600px; margin: 60px auto; text-align: center; }
  h2 { margin: 0 0 4px; }
  .games { display: flex; gap: 8px; justify-content: center; flex-wrap: wrap; margin-top: 14px; }
  .head { margin-top: 14px; text-align: left; }
  .mods { margin-top: 8px; max-height: 320px; overflow: auto; border: 1px solid var(--border); border-radius: 8px; text-align: left; }
  .m { display: flex; gap: 8px; align-items: center; padding: 5px 10px; border-bottom: 1px solid var(--border); cursor: pointer; }
  .m:last-child { border-bottom: 0; }
  .nm { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .end { justify-content: flex-end; margin-top: 10px; }
  .steps { display: flex; gap: 10px; justify-content: center; margin: 22px 0 0; }
  .step { border: 1px solid var(--border); border-radius: 8px; padding: 8px 12px; width: 160px; text-align: left; display: flex; flex-direction: column; }
  .step.on { border-color: var(--accent); }
  .small { font-size: 12px; }
</style>
