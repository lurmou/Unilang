<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from './lib/api';
  import { activeJobs, app, doLogin, doLogout, go, setActiveGame, start, submit, toast, workspaceGames, workspaceMods } from './lib/app.svelte';
  import { i18n, t, tr, toggleLocale, type MessageKey } from './lib/i18n.svelte';
  import Icon, { type IconName } from './lib/Icon.svelte';
  import FeedbackModal from './lib/FeedbackModal.svelte';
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
          toast(t('app.dropDetected', { game: d.game_name, files: d.files }));
          await submit({ kind: 'import', game: d.game_id, root: d.path }, { autoOpen: true });
        } catch (e) {
          toast((e as Error).message);
        }
      }
    };
    window.addEventListener('unilang:drop-folders', onDropFolders);
    const onFeedbackHotkey = (ev: KeyboardEvent) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.shiftKey && ev.key.toLowerCase() === 'f') {
        ev.preventDefault();
        feedbackOpen = !feedbackOpen;
      }
    };
    window.addEventListener('keydown', onFeedbackHotkey);
    return () => {
      window.removeEventListener('unilang:drop-folders', onDropFolders);
      window.removeEventListener('keydown', onFeedbackHotkey);
    };
  });

  const nav: readonly { page: string; hash: string; icon: IconName; labelKey: MessageKey; titleKey: MessageKey }[] = [
    { page: 'board', hash: '#/', icon: 'board', labelKey: 'nav.board', titleKey: 'nav.boardTitle' },
    { page: 'mod', hash: '#/mod', icon: 'edit', labelKey: 'nav.editor', titleKey: 'nav.editorTitle' },
    { page: 'play', hash: '#/play', icon: 'play', labelKey: 'nav.play', titleKey: 'nav.playTitle' },
    { page: 'terms', hash: '#/terms', icon: 'terms', labelKey: 'nav.terms', titleKey: 'nav.termsTitle' },
    { page: 'engines', hash: '#/engines', icon: 'engines', labelKey: 'nav.engines', titleKey: 'nav.enginesTitle' },
    { page: 'jobs', hash: '#/jobs', icon: 'jobs', labelKey: 'nav.jobs', titleKey: 'nav.jobsTitle' },
    { page: 'settings', hash: '#/settings', icon: 'settings', labelKey: 'nav.settings', titleKey: 'nav.settingsTitle' },
  ];

  const visibleNav = $derived(app.serverMode ? nav.filter((n) => n.page !== 'play') : nav);

  const running = $derived(activeJobs());
  const wsGames = $derived(workspaceGames());
  const updates = $derived(workspaceMods().filter((m) => m.status === 'has_update').length);
  const current = $derived(app.route.id ? app.overview?.mods.find((m) => m.id === app.route.id) : undefined);

  function switchWorkspace(gameId: string) {
    setActiveGame(gameId);
    if (
      app.route.page === 'mod' &&
      current &&
      gameId !== 'all' &&
      (current.game_id || '').toLowerCase() !== gameId
    ) {
      go('#/mod');
    }
  }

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
  let feedbackOpen = $state(false);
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
      toast(t('app.syncDone', { summary: r.summary }));
    } catch (err) {
      syncErr = (err as Error).message;
      toast(t('app.syncFailed', { err: syncErr }));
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
      toast(t('app.syncLoggedOut'));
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
        placeholder={t('app.passwordPlaceholder')}
        aria-label={t('app.passwordLabel')}
        autocomplete="current-password"
      />
      {#if loginErr}<div class="error" style="font-size:12px">{loginErr}</div>{/if}
      <button class="btn pri" type="submit" disabled={loggingIn || !loginPwd.trim()}>
        {loggingIn ? t('app.loggingIn') : t('app.login')}
      </button>
    </form>
  </div>
{:else}
<div class="shell">
  <header class="top">
    <strong class="brand">Unilang</strong>
    {#if wsGames.length > 1}
      <select
        class="ws-sel"
        class:active={app.activeGame !== 'all'}
        value={app.activeGame}
        onchange={(e) => switchWorkspace((e.currentTarget as HTMLSelectElement).value)}
        title={t('board.filterByGame')}
        aria-label={t('board.filterByGame')}
      >
        <option value="all">{tr('全部工作台', 'All Games')} ({app.overview?.mods.length ?? 0})</option>
        {#each wsGames as g (g.id)}
          <option value={g.id}>{g.label} ({g.count})</option>
        {/each}
      </select>
    {/if}
    {#if current}<span class="muted crumb">· {current.game_id} / {current.name}</span>{/if}
    <span class="grow"></span>
    {#if !app.connected && app.sessionReady}<span class="pill off" title={t('app.reconnecting')}>{t('app.disconnected')}</span>{/if}
    {#if updates > 0}
      <button class="pill upd" onclick={() => go('#/')} title={t('app.updatesHint')}>{t('app.updatesCount', { n: updates })}</button>
    {/if}
    {#if running.length > 0}
      {@const curJob = running[0]}
      {@const curPct = curJob.progress && curJob.progress.total > 0 ? Math.min(100, Math.round((curJob.progress.done / curJob.progress.total) * 100)) : null}
      <button class="pill run" onclick={() => go('#/jobs')} title={curJob.progress?.detail ?? curJob.label}>
        {curJob.label}{#if curPct !== null}{' · ' + curPct + '%'}{/if}{running.length > 1 ? ` +${running.length - 1}` : '…'}
      </button>
    {/if}
    <button class="lang-btn" onclick={toggleLocale} title={t('app.switchLangTitle')} aria-label={t('app.switchLangTitle')}>
      {i18n.locale === 'zh' ? 'EN' : '中'}
    </button>
    <button class="ib box" onclick={() => (feedbackOpen = true)} title={t('feedback.openBtn')} aria-label={t('feedback.openBtn')}><Icon name="bug" size={14} /></button>
    <button class="ib box" onclick={() => submit({ kind: 'sync' })} title={t('app.checkUpdatesHint')} aria-label={t('app.checkUpdates')}><Icon name="refresh" size={14} /></button>
    {#if !app.serverMode}
      <span class="sync-wrap">
        <button
          class="ib box"
          class:on={syncSt.logged_in}
          onclick={() => { syncOpen = !syncOpen; if (syncOpen) loadSyncStatus(); }}
          title={syncSt.logged_in ? t('app.syncConnected', { url: syncSt.server_url }) : t('app.syncDisconnected')}
          aria-label={t('app.sync')}
          aria-expanded={syncOpen}
        ><Icon name="cloud" size={15} /></button>
        {#if syncOpen}
          <button class="sync-scrim" aria-label={t('app.syncClose')} onclick={() => (syncOpen = false)}></button>
          <div class="box sync-pop" role="dialog" aria-label={t('app.sync')}>
            <div class="row" style="margin-bottom:8px">
              <b class="grow" style="font-size:13px">{t('app.sync')}<span class="q" title={t('app.syncHelp')}>?</span></b>
              <button class="ib sm" onclick={() => (syncOpen = false)} title={t('common.close')} aria-label={t('common.close')}><Icon name="x" size={13} /></button>
            </div>
            {#if syncSt.logged_in}
              <div class="muted" style="font-size:12px;word-break:break-all;margin-bottom:6px">{syncSt.server_url}</div>
              {#if syncSt.last_sync_at}
                <div class="muted" style="font-size:11px;margin-bottom:4px">{t('app.syncLast', { time: when(syncSt.last_sync_at) })}</div>
              {/if}
              {#if syncSt.last_summary}
                <div class="muted" style="font-size:11px;margin-bottom:8px">{syncSt.last_summary}</div>
              {/if}
              {#if syncErr}<div class="error" style="font-size:12px;margin-bottom:6px">{syncErr}</div>{/if}
              <div class="row">
                <button class="btn sm pri grow" disabled={syncBusy} onclick={handleSyncNow}>{syncBusy ? t('app.syncing') : t('app.syncNow')}</button>
                <button class="ib sm box danger" disabled={syncBusy} onclick={handleSyncLogout} title={t('app.syncLogoutTitle')} aria-label={t('app.syncLogout')}><Icon name="logout" size={13} /></button>
              </div>
            {:else}
              <form class="sync-form" onsubmit={handleSyncLogin}>
                <input class="input" bind:value={syncUrl} placeholder={t('app.syncUrlPlaceholder')} aria-label={t('app.syncUrlLabel')} />
                <input class="input" type="password" bind:value={syncPwd} placeholder={t('app.syncPwdPlaceholder')} aria-label={t('app.passwordLabel')} />
                {#if syncErr}<div class="error" style="font-size:12px">{syncErr}</div>{/if}
                <button class="btn sm pri" type="submit" disabled={syncBusy || !syncUrl.trim()}>{syncBusy ? t('app.syncConnecting') : t('app.syncLoginBtn')}</button>
              </form>
            {/if}
          </div>
        {/if}
      </span>
    {/if}
    {#if app.authRequired}
      <button class="ib box" onclick={() => doLogout()} title={t('app.logout')} aria-label={t('app.logout')}><Icon name="logout" size={14} /></button>
    {/if}
  </header>

  <div class="body">
    <nav class="rail" aria-label={t('nav.main')}>
      {#each visibleNav as n}
        <a href={n.hash} title={t(n.titleKey)} aria-label={t(n.labelKey)} aria-current={app.route.page === n.page ? 'page' : undefined}><Icon name={n.icon} size={18} /></a>
      {/each}
    </nav>
    <main class="main">
      {#if app.error && !app.overview}
        <div class="empty error">{app.error}<br /><span class="muted">{t('app.serverDownHint')}</span></div>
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

  <FeedbackModal bind:open={feedbackOpen} />
  {#if app.toast}<div class="toast" role="status">{app.toast}</div>{/if}
</div>
{/if}

<style>
  .login-wrap { height: 100%; display: grid; place-items: center; padding: 16px; background: var(--bg); }
  .login-card { width: 100%; max-width: 320px; display: flex; flex-direction: column; gap: 12px; padding: 20px; }
  .shell { height: 100%; height: 100dvh; display: flex; flex-direction: column; }
  .top { height: 42px; display: flex; align-items: center; gap: 8px; padding: 0 12px; padding-top: env(safe-area-inset-top); border-bottom: 1px solid var(--border); background: var(--panel); flex: none; }
  .brand { font-size: 15px; }
  .ws-sel { height: 26px; padding: 0 8px; border-radius: 6px; border: 1px solid var(--border); background: var(--panel2); color: var(--muted); font-size: 12px; cursor: pointer; max-width: 170px; }
  .ws-sel:hover { color: var(--text); border-color: var(--accent); }
  .ws-sel.active { background: var(--accent-bg); color: var(--accent); border-color: var(--accent); font-weight: 600; }
  .crumb { max-width: 40vw; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .top .pill { border: 0; cursor: pointer; }
  .lang-btn { height: 26px; min-width: 30px; padding: 0 7px; border-radius: 6px; border: 1px solid var(--border); background: var(--panel2); color: var(--muted); font-size: 11px; font-weight: 600; cursor: pointer; }
  .lang-btn:hover { color: var(--text); border-color: var(--accent); }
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
