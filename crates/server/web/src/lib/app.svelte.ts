// 全局状态：概况、任务、路由、连接状态、提示消息。

import { api, initSession, loginApi, logoutApi, subscribe } from './api';
import { t } from './i18n.svelte';
import type { Job, Overview } from './types';

function readInitialWorkspaceGame(): string {
  try {
    const searchGame = new URLSearchParams(window.location.search).get('game');
    if (searchGame) return searchGame.trim().toLowerCase();
    const hash = window.location.hash || '';
    const qIdx = hash.indexOf('?');
    if (qIdx >= 0) {
      const hashGame = new URLSearchParams(hash.slice(qIdx + 1)).get('game');
      if (hashGame) return hashGame.trim().toLowerCase();
    }
    return localStorage.getItem('unilang.workspace.game') || localStorage.getItem('unilang.board.game') || 'all';
  } catch {
    return 'all';
  }
}

export const app = $state({
  overview: null as Overview | null,
  jobs: [] as Job[],
  connected: false,
  error: '',
  toast: '' as string,
  /** 每次服务说「数据变了」就加一，页面据此重新加载。 */
  version: 0,
  changedMod: null as number | null,
  /** 当前激活的游戏工作台：'all' 表示全部游戏，否则为小写 game_id（如 'kenshi'）。 */
  activeGame: readInitialWorkspaceGame(),
  route: parse(location.hash),
  sessionReady: false,
  authRequired: false,
  authenticated: true,
  serverMode: false,
  canPickPath: true,
});

export function setActiveGame(gameId: string) {
  const next = (gameId || 'all').trim().toLowerCase() || 'all';
  app.activeGame = next;
  try {
    localStorage.setItem('unilang.workspace.game', next);
    localStorage.setItem('unilang.board.game', next);
  } catch {
    // ignore storage errors
  }
}

export function workspaceGames(): { id: string; label: string; count: number }[] {
  const allMods = app.overview?.mods ?? [];
  const nameMap = new Map<string, string>();
  for (const g of app.overview?.games ?? []) {
    nameMap.set(g.id.toLowerCase(), g.name);
  }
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
      label: nameMap.get(id) ?? id,
      count,
    }));
}

export function workspaceMods() {
  const allMods = app.overview?.mods ?? [];
  if (app.activeGame === 'all') return allMods;
  return allMods.filter((m) => (m.game_id || '').toLowerCase() === app.activeGame);
}

export function activeGameLabel(): string {
  if (app.activeGame === 'all') return '';
  return app.overview?.games.find((g) => g.id.toLowerCase() === app.activeGame)?.name ?? app.activeGame;
}

export interface Route {
  page: 'board' | 'mod' | 'play' | 'terms' | 'engines' | 'jobs' | 'settings';
  id?: number;
  /** `#/mod/2?f=needs_review`：打开时先套用这个筛选。 */
  filter?: string;
}

function parse(h: string): Route {
  const [path, qs = ''] = h.replace(/^#\/?/, '').split('?');
  const parts = path.split('/');
  const p = parts[0] || 'board';
  if (p === 'mod') {
    const id = Number(parts[1]);
    const filter = new URLSearchParams(qs).get('f') ?? undefined;
    return { page: 'mod', id: Number.isFinite(id) && id > 0 ? id : undefined, filter };
  }
  if (['board', 'play', 'terms', 'engines', 'jobs', 'settings'].includes(p)) return { page: p as Route['page'] };
  return { page: 'board' };
}

export function go(hash: string) {
  location.hash = hash;
}

window.addEventListener('hashchange', () => {
  app.route = parse(location.hash);
});

let toastTimer: ReturnType<typeof setTimeout> | undefined;
export function toast(msg: string) {
  app.toast = msg;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (app.toast = ''), 4000);
}

export async function refresh() {
  try {
    app.overview = await api.get<Overview>('/api/overview');
    if (
      app.activeGame !== 'all' &&
      app.overview.mods.length > 0 &&
      !app.overview.mods.some((m) => (m.game_id || '').toLowerCase() === app.activeGame)
    ) {
      setActiveGame('all');
    }
    app.error = '';
  } catch (e) {
    app.error = (e as Error).message;
  }
}

async function loadJobs() {
  try {
    app.jobs = (await api.get<{ items: Job[] }>('/api/jobs')).items;
  } catch {
    /* 下次事件再试 */
  }
}

let refreshTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleRefresh() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(refresh, 300);
}

const autoOpenImportJobs = new Set<number>();

/** 提交后台任务；`autoOpen` 为 true 时，导入完成后自动跳转到该 Mod 编辑页。 */
export async function submit(kind: Record<string, unknown>, opts?: { autoOpen?: boolean }) {
  try {
    const job = await api.post<Job>('/api/jobs', kind);
    if (opts?.autoOpen) autoOpenImportJobs.add(job.id);
    toast(t('app.jobQueued', { label: job.label }));
    upsertJob(job);
    return job;
  } catch (e) {
    toast(t('app.jobSubmitFailed', { err: (e as Error).message }));
    return null;
  }
}

function upsertJob(job: Job) {
  const i = app.jobs.findIndex((j) => j.id === job.id);
  if (i >= 0) app.jobs[i] = job;
  else app.jobs = [job, ...app.jobs];
}

let unsub: (() => void) | null = null;

async function connectAuthed() {
  await refresh();
  await loadJobs();
  unsub?.();
  unsub = await subscribe(
    (m) => {
      const msg = m as { type: string; job?: Job; mod_id?: number | null };
      if (msg.type === 'job' && msg.job) {
        const prev = app.jobs.find((j) => j.id === msg.job!.id);
        upsertJob(msg.job);
        if (prev && prev.state !== msg.job.state && (msg.job.state === 'done' || msg.job.state === 'failed') && !msg.job.scheduled) {
          toast(msg.job.state === 'done' ? t('app.jobDone', { label: msg.job.label }) : t('app.jobFailed', { label: msg.job.label }));
        }
        if (msg.job.state === 'done' && autoOpenImportJobs.has(msg.job.id)) {
          autoOpenImportJobs.delete(msg.job.id);
          const root = (msg.job.kind as { root?: string }).root;
          refresh().then(() => {
            const target = root
              ? app.overview?.mods.find((m) => m.root.toLowerCase() === root.toLowerCase())
              : app.changedMod
                ? app.overview?.mods.find((m) => m.id === app.changedMod)
                : undefined;
            if (target) go('#/mod/' + target.id);
          });
        } else if (msg.job.state === 'failed' || msg.job.state === 'cancelled') {
          autoOpenImportJobs.delete(msg.job.id);
        }
      } else if (msg.type === 'changed') {
        app.changedMod = msg.mod_id ?? null;
        app.version++;
        scheduleRefresh();
      }
    },
    (c) => {
      const was = app.connected;
      app.connected = c;
      if (c && !was) {
        refresh();
        loadJobs();
      }
    },
  );
}

export async function start() {
  const info = await initSession();
  app.authRequired = info.auth_required;
  app.authenticated = info.authenticated;
  app.serverMode = info.server_mode;
  app.canPickPath = info.can_pick_path;
  app.sessionReady = true;
  if (info.auth_required && !info.authenticated) return;
  await connectAuthed();
}

export async function doLogin(password: string) {
  await loginApi(password);
  app.authenticated = true;
  app.error = '';
  await connectAuthed();
}

export async function doLogout() {
  unsub?.();
  unsub = null;
  await logoutApi();
  app.authenticated = false;
  app.connected = false;
  app.overview = null;
  app.jobs = [];
}

export function trackAutoOpenJob(jobId: number) {
  autoOpenImportJobs.add(jobId);
}

export const activeJobs = () => app.jobs.filter((j) => j.state === 'queued' || j.state === 'running');
