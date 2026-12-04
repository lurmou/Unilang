<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import { activeJobs, app, doLogin, doLogout, go, start, submit, toast } from './lib/app.svelte';
  import Icon, { type IconName } from './lib/Icon.svelte';
  import { when } from './lib/types';
  import Board from './pages/Board.svelte';
  import Editor from './pages/Editor.svelte';
  import Play from './pages/Play.svelte';
  import Terms from './pages/Terms.svelte';
  import Engines from './pages/Engines.svelte';
  import Jobs from './pages/Jobs.svelte';
  import SettingsPage from './pages/Settings.svelte';

  onMount(() => {
    start().catch((e) => (app.error = (e as Error).message));
    const onDropFolders = async (ev: Event) => {
      const paths = (ev as CustomEvent<{ paths?: string[] }>).detail?.paths ?? [];
      for (const path of paths) {
        try {
          const d = await api.post<{ path: string; game_id: string; game_name: string; files: number }>(
            '/api/mods/detect-folder',
            { path },
          );
          toast(`已识别为 ${d.game_name}（${d.files} 个文本文件），开始导入…`);
          await submit({ kind: 'import', game: d.game_id, root: d.path }, { autoOpen: true });
        } catch (e) {
          toast((e as Error).message);
        }
      }
    };
    window.addEventListener('unilang:drop-folders', onDropFolders);
    return () => window.removeEventListener('unilang:drop-folders', onDropFolders);
  });

  const nav: readonly { page: string; hash: string; icon: IconName; label: string; title: string }[] = [
    { page: 'board', hash: '#/', icon: 'board', label: '看板', title: '看板：所有 Mod 状态' },
    { page: 'mod', hash: '#/mod', icon: 'edit', label: '编辑', title: '编辑：逐条审校译文' },
    { page: 'play', hash: '#/play', icon: 'play', label: '个人', title: '个人汉化包：只汉化当前启用的 Mod' },
    { page: 'terms', hash: '#/terms', icon: 'terms', label: '术语', title: '术语库' },
    { page: 'engines', hash: '#/engines', icon: 'engines', label: '引擎', title: '翻译引擎与用量' },
    { page: 'jobs', hash: '#/jobs', icon: 'jobs', label: '任务', title: '后台任务记录' },
    { page: 'settings', hash: '#/settings', icon: 'settings', label: '设置', title: '设置' },
  ];

  const visibleNav = $derived(app.serverMode ? nav.filter((n) => n.page !== 'play') : nav);

  const running = $derived(activeJobs());
  const updates = $derived(app.overview?.mods.filter((m) => m.status === 'has_update').length ?? 0);
  const current = $derived(app.route.id ? app.overview?.mods.find((m) => m.id === app.route.id) : undefined);

  let loginPwd = $state('');
  let loginErr = $state('');
  let loggingIn = $state(false);
  async function handleLogin(e: SubmitEvent) {
    e.preventDefault();
    if (!loginPwd.trim() || loggingIn) return;
    loggingIn = true;
    loginErr = '';
    try {
      await doLogin(loginPwd);
      loginPwd = '';
    } catch (err) {
      loginErr = (err as Error).message;
    } finally {
      loggingIn = false;
    }
  }

  // ── 本地客户端 ↔ 远端中转服务端多端同步（不登录照常离线使用）──
  type CloudSyncState = { logged_in: boolean; server_url: string; last_sync_at: number | null; last_summary: string };
  let syncOpen = $state(false);
  let syncSt = $state<CloudSyncState>({ logged_in: false, server_url: '', last_sync_at: null, last_summary: '' });
  let syncUrl = $state('');
  let syncPwd = $state('');
  let syncBusy = $state(false);
  let syncErr = $state('');

  async function loadSyncStatus() {
    if (app.serverMode) return;
    try {
      const s = await api.get<CloudSyncState>('/api/sync/status');
      syncSt = s;
      if (!syncUrl && s.server_url) syncUrl = s.server_url;
    } catch {}
  }

  $effect(() => {
    if (app.sessionReady && app.authenticated && !app.serverMode) {
      loadSyncStatus();
    }
  });

  async function handleSyncLogin(e: SubmitEvent) {
    e.preventDefault();
    if (!syncUrl.trim() || syncBusy) return;
    syncBusy = true;
    syncErr = '';
    try {
      await api.post('/api/sync/login', { server_url: syncUrl.trim(), password: syncPwd });
      syncPwd = '';
      await loadSyncStatus();
      await handleSyncNow();
    } catch (err) {
      syncErr = (err as Error).message;
    } finally {
      syncBusy = false;
    }
  }

  async function handleSyncNow() {
    if (syncBusy) return;
    syncBusy = true;
    syncErr = '';
    try {
      const r = await api.post<{ summary: string }>('/api/sync/now');
      await loadSyncStatus();
      toast('同步完成：' + r.summary);
    } catch (err) {
      syncErr = (err as Error).message;
      toast('同步失败：' + syncErr);
    } finally {
      syncBusy = false;
    }
  }

  async function handleSyncLogout() {
    syncBusy = true;
    syncErr = '';
    try {
      await api.post('/api/sync/logout');
      await loadSyncStatus();
      toast('已退出多端同步（本地数据不受影响）');
    } catch (err) {
      syncErr = (err as Error).message;
    } finally {
      syncBusy = false;
    }
  }
</script>

{#if app.sessionReady && app.authRequired && !app.authenticated}
  <div class="login-wrap">
    <form class="box login-card" onsubmit={handleLogin}>
      <div class="row" style="justify-content:center;gap:8px;margin-bottom:4px">
        <Icon name="lock" size={18} />
        <strong style="font-size:16px">Unilang</strong>
      </div>
      <input
        class="input"
        type="password"
        bind:value={loginPwd}
        placeholder="输入访问密码"
        aria-label="访问密码"
        autocomplete="current-password"
      />
      {#if loginErr}<div class="error" style="font-size:12px">{loginErr}</div>{/if}
      <button class="btn pri" type="submit" disabled={loggingIn || !loginPwd.trim()}>
        {loggingIn ? '登录中…' : '登录'}
      </button>
    </form>
  </div>
{:else}
<div class="shell">
  <header class="top">
    <strong class="brand">Unilang</strong>
    {#if current}<span class="muted crumb">· {current.game_id} / {current.name}</span>{/if}
    <span class="grow"></span>
    {#if !app.connected && app.sessionReady}<span class="pill off" title="正在重新连接后台服务">未连接</span>{/if}
    {#if updates > 0}
      <button class="pill upd" onclick={() => go('#/')} title="创意工坊或本地原文有变化">{updates} 更新</button>
    {/if}
    {#if running.length > 0}
      <button class="pill run" onclick={() => go('#/jobs')}>{running[0].label}{running.length > 1 ? ` +${running.length - 1}` : ''}…</button>
    {/if}
    <button class="ib box" onclick={() => submit({ kind: 'sync' })} title="检查本地原文和创意工坊更新" aria-label="检查更新"><Icon name="refresh" size={14} /></button>
    {#if !app.serverMode}
      <span class="sync-wrap">
        <button
          class="ib box"
          class:on={syncSt.logged_in}
          onclick={() => { syncOpen = !syncOpen; if (syncOpen) loadSyncStatus(); }}
          title={syncSt.logged_in ? `多端同步已连接（${syncSt.server_url}）` : '多端同步：登录中转服务端（本地使用无需登录）'}
          aria-label="多端同步"
          aria-expanded={syncOpen}
        ><Icon name="cloud" size={15} /></button>
        {#if syncOpen}
          <button class="sync-scrim" aria-label="关闭同步面板" onclick={() => (syncOpen = false)}></button>
          <div class="box sync-pop" role="dialog" aria-label="多端同步">
            <div class="row" style="margin-bottom:8px">
              <b class="grow" style="font-size:13px">多端同步<span class="q" title="仅用于多设备增量同步译文与术语；不登录也可完全离线使用本地工具">?</span></b>
              <button class="ib sm" onclick={() => (syncOpen = false)} title="关闭" aria-label="关闭"><Icon name="x" size={13} /></button>
            </div>
            {#if syncSt.logged_in}
              <div class="muted" style="font-size:12px;word-break:break-all;margin-bottom:6px">{syncSt.server_url}</div>
              {#if syncSt.last_sync_at}
                <div class="muted" style="font-size:11px;margin-bottom:4px">上次同步：{when(syncSt.last_sync_at)}</div>
              {/if}
              {#if syncSt.last_summary}
                <div class="muted" style="font-size:11px;margin-bottom:8px">{syncSt.last_summary}</div>
              {/if}
              {#if syncErr}<div class="error" style="font-size:12px;margin-bottom:6px">{syncErr}</div>{/if}
              <div class="row">
                <button class="btn sm pri grow" disabled={syncBusy} onclick={handleSyncNow}>{syncBusy ? '同步中…' : '立即同步'}</button>
                <button class="ib sm box danger" disabled={syncBusy} onclick={handleSyncLogout} title="退出同步登录（本地数据不变）" aria-label="退出同步"><Icon name="logout" size={13} /></button>
              </div>
            {:else}
              <form class="sync-form" onsubmit={handleSyncLogin}>
                <input class="input" bind:value={syncUrl} placeholder="服务端地址，如 https://unilang.example.com" aria-label="服务端地址" />
                <input class="input" type="password" bind:value={syncPwd} placeholder="访问密码（服务端未设密码可留空）" aria-label="访问密码" />
                {#if syncErr}<div class="error" style="font-size:12px">{syncErr}</div>{/if}
                <button class="btn sm pri" type="submit" disabled={syncBusy || !syncUrl.trim()}>{syncBusy ? '连接中…' : '登录并同步'}</button>
              </form>
            {/if}
          </div>
        {/if}
      </span>
    {/if}
    {#if app.authRequired}
      <button class="ib box" onclick={() => doLogout()} title="退出登录" aria-label="退出登录"><Icon name="logout" size={14} /></button>
    {/if}
  </header>

  <div class="body">
    <nav class="rail" aria-label="主导航">
      {#each visibleNav as n}
        <a href={n.hash} title={n.title} aria-label={n.label} aria-current={app.route.page === n.page ? 'page' : undefined}><Icon name={n.icon} size={18} /></a>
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
{/if}

<style>
  .login-wrap { height: 100%; display: grid; place-items: center; padding: 16px; background: var(--bg); }
  .login-card { width: 100%; max-width: 320px; display: flex; flex-direction: column; gap: 12px; padding: 20px; }
  .shell { height: 100%; height: 100dvh; display: flex; flex-direction: column; }
  .top { height: 42px; display: flex; align-items: center; gap: 8px; padding: 0 12px; padding-top: env(safe-area-inset-top); border-bottom: 1px solid var(--border); background: var(--panel); flex: none; }
  .brand { font-size: 15px; }
  .crumb { max-width: 40vw; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .top .pill { border: 0; cursor: pointer; }
  .upd { background: var(--warn-bg); color: var(--warn); }
  .run { background: var(--accent-bg); color: var(--accent); max-width: 360px; overflow: hidden; text-overflow: ellipsis; }
  .off { background: var(--danger-bg); color: var(--danger); }
  .body { flex: 1; display: flex; min-height: 0; }
  .rail { width: 48px; flex: none; border-right: 1px solid var(--border); background: var(--panel2); display: flex; flex-direction: column; align-items: center; padding: 8px 0; gap: 4px; }
  .rail a { width: 36px; height: 36px; border-radius: 8px; display: grid; place-items: center; color: var(--muted); text-decoration: none; }
  .rail a:hover { background: var(--panel); color: var(--text); }
  .rail a[aria-current='page'] { background: var(--accent-bg); color: var(--accent); font-weight: 600; }
  .main { flex: 1; min-width: 0; min-height: 0; }
  .toast { position: fixed; right: 16px; bottom: 16px; background: var(--text); color: var(--bg); padding: 8px 14px; border-radius: 8px; max-width: 420px; box-shadow: 0 4px 16px rgba(0, 0, 0, 0.2); z-index: 60; }
  .sync-wrap { position: relative; display: inline-flex; }
  .sync-scrim { position: fixed; inset: 0; background: transparent; border: 0; z-index: 39; cursor: default; }
  .sync-pop { position: absolute; right: 0; top: calc(100% + 6px); width: 290px; z-index: 40; box-shadow: 0 10px 30px rgba(0, 0, 0, .28); }
  .sync-form { display: flex; flex-direction: column; gap: 8px; }

  @media (max-width: 768px) {
    .top { padding: 0 10px; gap: 6px; }
    .crumb { max-width: 42vw; font-size: 12px; }
    .run { max-width: 120px; }
    .body { flex-direction: column; }
    .rail {
      order: 2;
      width: 100%;
      height: calc(52px + env(safe-area-inset-bottom));
      padding: 4px 8px calc(4px + env(safe-area-inset-bottom));
      border-right: 0;
      border-top: 1px solid var(--border);
      flex-direction: row;
      justify-content: space-around;
      background: var(--panel);
    }
    .rail a { width: 44px; height: 42px; }
    .toast { left: 12px; right: 12px; bottom: calc(62px + env(safe-area-inset-bottom)); max-width: none; text-align: center; }
  }
</style>
