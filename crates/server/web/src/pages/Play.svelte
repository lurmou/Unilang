<script lang="ts">
  import { api } from '../lib/api';
  import { app, submit } from '../lib/app.svelte';

  interface GameMods {
    game_dir: string;
    running: string | null;
    pack_installed: boolean;
    mods: { order: number; name: string; core: boolean; workshop_id: number | null; root: string; langs: string[] }[];
  }
  let games = $state<{ id: string; appid: number; game_dir: string | null }[]>([]);
  let details = $state<Record<string, GameMods | string>>({});

  $effect(() => {
    void app.version;
    api.get<{ items: typeof games }>('/api/games').then(async (r) => {
      games = r.items;
      for (const g of r.items) {
        if (!g.game_dir) {
          details[g.id] = '在 Steam 库里没找到这个游戏';
          continue;
        }
        api.get<GameMods>(`/api/games/${g.id}/mods`).then((d) => (details[g.id] = d)).catch((e) => (details[g.id] = (e as Error).message));
      }
    });
  });

  const LANG: Record<string, string> = {
    en: '英', 'zh-Hans': '简中', 'zh-Hant': '繁中', ja: '日', ko: '韩', ru: '俄', german: '德', french: '法',
    polish: '波兰', turkish: '土耳其', 'brazilian portuguese': '巴葡', 'castilian spanish': '西', 'latinamerican spanish': '拉美西',
  };

  function remove(id: string) {
    if (confirm('卸载个人汉化包，并把它从加载列表移除？\n\n加载列表会先备份。')) submit({ kind: 'play_remove', game: id });
  }
</script>

<div class="page">
  <h2>个人汉化包</h2>
  <p class="muted lead">只汉化当前游戏里<b>启用</b>的 mod：已经有中文的条目（游戏本体、mod 自带、别人的汉化包）一律跳过，剩下的用翻译记忆和机翻补齐，打成一个「Unilang 自动汉化」包，放在加载列表最后。不改任何原 mod 的文件。</p>

  {#each games as g}
    {@const d = details[g.id]}
    <section class="box game">
      <div class="row">
        <h3 class="grow">{g.id}</h3>
        {#if typeof d === 'object'}
          {#if d.running}<span class="pill warn" title="游戏运行时不能写入">游戏运行中</span>{/if}
          <span class="pill" class:ok={d.pack_installed}>{d.pack_installed ? '汉化包已安装' : '未安装汉化包'}</span>
          <button class="btn" onclick={() => submit({ kind: 'vanilla', game: g.id })} title="把游戏本体的官方中文收进翻译记忆，物品、天赋等名称收进术语库">导入本体官译</button>
          <button class="btn pri" disabled={!!d.running} onclick={() => submit({ kind: 'play_sync', game: g.id })} title={d.running ? '先退出游戏' : '翻译缺少中文的条目并安装汉化包'}>更新汉化包</button>
          {#if d.pack_installed}<button class="btn danger" disabled={!!d.running} onclick={() => remove(g.id)}>卸载</button>{/if}
        {/if}
      </div>
      {#if typeof d === 'string'}
        <div class="error">{d}</div>
      {:else if d}
        <div class="muted small">{d.game_dir}</div>
        <table class="grid">
          <thead><tr><th>#</th><th>启用的 mod</th><th>文本语言</th><th>来源</th></tr></thead>
          <tbody>
            {#each d.mods as m}
              <tr>
                <td class="muted">{m.order}</td>
                <td>{m.name}{#if m.core}<span class="muted">（游戏本体）</span>{/if}</td>
                <td>
                  {#each m.langs as l}<span class="pill lang" class:zh={l === 'zh-Hans'}>{LANG[l] ?? l}</span> {/each}
                  {#if !m.langs.includes('zh-Hans') && !m.core}<span class="warn small">缺简中</span>{/if}
                </td>
                <td class="muted small">{m.workshop_id ? '创意工坊 ' + m.workshop_id : '本地'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        <p class="muted small">「缺简中」只看 mod 自己的文件；如果别的汉化包已经提供了中文，更新时会自动跳过这些条目。结果在<a href="#/jobs">任务</a>里查看。</p>
      {:else}
        <div class="muted">读取中…</div>
      {/if}
    </section>
  {:else}
    <div class="empty">读取中…</div>
  {/each}
</div>

<style>
  .lead { max-width: 820px; }
  .game { margin-bottom: 14px; }
  h3 { margin: 0; font-size: 15px; }
  .pill { background: var(--panel2); color: var(--muted); }
  .pill.ok { background: var(--ok-bg); color: var(--ok); }
  .pill.warn { background: var(--warn-bg); color: var(--warn); }
  .lang.zh { background: var(--ok-bg); color: var(--ok); }
  .warn { color: var(--warn); }
  .small { font-size: 12px; }
  table { margin-top: 8px; }
  a { color: var(--accent); }
</style>
