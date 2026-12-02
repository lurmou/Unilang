// 全局状态：概况、任务、路由、连接状态、提示消息。

import { api, subscribe } from './api';
import type { Job, Overview } from './types';

export const app = $state({
  overview: null as Overview | null,
  jobs: [] as Job[],
  connected: false,
  error: '',
  toast: '' as string,
  /** 每次服务说「数据变了」就加一，页面据此重新加载。 */
  version: 0,
  changedMod: null as number | null,
  route: parse(location.hash),
});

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

/** 提交后台任务。 */
export async function submit(kind: Record<string, unknown>) {
  try {
    const job = await api.post<Job>('/api/jobs', kind);
    toast('已加入任务：' + job.label);
    upsertJob(job);
  } catch (e) {
    toast('无法提交：' + (e as Error).message);
  }
}

function upsertJob(job: Job) {
  const i = app.jobs.findIndex((j) => j.id === job.id);
  if (i >= 0) app.jobs[i] = job;
  else app.jobs = [job, ...app.jobs];
}

export async function start() {
  await refresh();
  await loadJobs();
  await subscribe(
    (m) => {
      const msg = m as { type: string; job?: Job; mod_id?: number | null };
      if (msg.type === 'job' && msg.job) {
        const prev = app.jobs.find((j) => j.id === msg.job!.id);
        upsertJob(msg.job);
        if (prev && prev.state !== msg.job.state && (msg.job.state === 'done' || msg.job.state === 'failed') && !msg.job.scheduled) {
          toast((msg.job.state === 'done' ? '完成：' : '失败：') + msg.job.label);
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

export const activeJobs = () => app.jobs.filter((j) => j.state === 'queued' || j.state === 'running');
