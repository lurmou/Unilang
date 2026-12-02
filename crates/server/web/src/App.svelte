<script lang="ts">
  import { onMount } from 'svelte';
  import { activeJobs, app, go, start, submit } from './lib/app.svelte';
  import Board from './pages/Board.svelte';
  import Editor from './pages/Editor.svelte';
  import Play from './pages/Play.svelte';
  import Terms from './pages/Terms.svelte';
  import Engines from './pages/Engines.svelte';
  import Jobs from './pages/Jobs.svelte';
  import SettingsPage from './pages/Settings.svelte';

  onMount(() => {
    start().catch((e) => (app.error = (e as Error).message));
  });

  const nav = [
    { page: 'board', hash: '#/', label: '看板', title: '所有 mod 的状态' },
    { page: 'mod', hash: '#/mod', label: '编辑', title: '逐条审校译文' },
    { page: 'play', hash: '#/play', label: '个人', title: '个人汉化包：只汉化当前启用的 mod' },
    { page: 'terms', hash: '#/terms', label: '术语', title: '术语库' },
    { page: 'engines', hash: '#/engines', label: '引擎', title: '翻译引擎与用量' },
    { page: 'jobs', hash: '#/jobs', label: '任务', title: '后台任务记录' },
    { page: 'settings', hash: '#/settings', label: '设置', title: '自动维护设置' },
  ] as const;

  const running = $derived(activeJobs());
  const updates = $derived(app.overview?.mods.filter((m) => m.status === 'has_update').length ?? 0);
  const current = $derived(app.route.id ? app.overview?.mods.find((m) => m.id === app.route.id) : undefined);
</script>

<div class="shell">
  <header class="top">
    <strong class="brand">Unilang</strong>
    {#if current}<span class="muted crumb">· {current.game_id} / {current.name}</span>{/if}
    <span class="grow"></span>
    {#if !app.connected}<span class="pill off" title="正在重新连接后台服务">未连接</span>{/if}
    {#if updates > 0}
      <button class="pill upd" onclick={() => go('#/')} title="创意工坊或本地原文有变化">{updates} 个 mod 有更新</button>
    {/if}
    {#if running.length > 0}
      <button class="pill run" onclick={() => go('#/jobs')}>{running[0].label}{running.length > 1 ? ` 等 ${running.length} 个任务` : ''}…</button>
    {/if}
    <button class="btn sm" onclick={() => submit({ kind: 'sync' })} title="检查本地原文和创意工坊有没有更新">检查更新</button>
  </header>

  <div class="body">
    <nav class="rail" aria-label="主导航">
      {#each nav as n}
        <a href={n.hash} title={n.title} aria-current={app.route.page === n.page ? 'page' : undefined}>{n.label}</a>
      {/each}
    </nav>
    <main class="main">
      {#if app.error && !app.overview}
        <div class="empty error">{app.error}<br /><span class="muted">确认后台服务（unilang serve）在运行，然后刷新页面。</span></div>
      {:else if app.route.page === 'board'}
        <Board />
      {:else if app.route.page === 'mod'}
        <Editor modId={app.route.id} />
      {:else if app.route.page === 'play'}
        <Play />
      {:else if app.route.page === 'terms'}
        <Terms />
      {:else if app.route.page === 'engines'}
        <Engines />
      {:else if app.route.page === 'jobs'}
        <Jobs />
      {:else}
        <SettingsPage />
      {/if}
    </main>
  </div>

  {#if app.toast}<div class="toast" role="status">{app.toast}</div>{/if}
</div>

<style>
  .shell { height: 100%; display: flex; flex-direction: column; }
  .top { height: 42px; display: flex; align-items: center; gap: 8px; padding: 0 14px; border-bottom: 1px solid var(--border); background: var(--panel); flex: none; }
  .brand { font-size: 15px; }
  .crumb { max-width: 40vw; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .top .pill { border: 0; cursor: pointer; }
  .upd { background: var(--warn-bg); color: var(--warn); }
  .run { background: var(--accent-bg); color: var(--accent); max-width: 360px; overflow: hidden; text-overflow: ellipsis; }
  .off { background: var(--danger-bg); color: var(--danger); }
  .body { flex: 1; display: flex; min-height: 0; }
  .rail { width: 58px; flex: none; border-right: 1px solid var(--border); background: var(--panel2); display: flex; flex-direction: column; align-items: center; padding: 8px 0; gap: 4px; }
  .rail a { width: 44px; height: 40px; border-radius: 8px; display: grid; place-items: center; color: var(--muted); text-decoration: none; font-size: 12px; }
  .rail a:hover { background: var(--panel); color: var(--text); }
  .rail a[aria-current='page'] { background: var(--accent-bg); color: var(--accent); font-weight: 600; }
  .main { flex: 1; min-width: 0; min-height: 0; }
  .toast { position: fixed; right: 16px; bottom: 16px; background: var(--text); color: var(--bg); padding: 8px 14px; border-radius: 8px; max-width: 420px; box-shadow: 0 4px 16px rgba(0, 0, 0, 0.2); }
</style>
