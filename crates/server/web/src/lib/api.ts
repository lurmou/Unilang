// 与后台服务通信：先从同源 /api/session 取会话与令牌，之后每个请求带 Bearer 令牌或 HttpOnly Cookie。

export interface SessionInfo {
  token?: string;
  auth_required: boolean;
  authenticated: boolean;
  server_mode: boolean;
  can_pick_path: boolean;
}

let token: string | null = null;
let sessionInfo: SessionInfo | null = null;

export async function initSession(): Promise<SessionInfo> {
  const r = await fetch('/api/session', { credentials: 'same-origin' });
  if (!r.ok) throw new Error('无法连接后台服务（' + r.status + '）');
  const info = (await r.json()) as SessionInfo;
  sessionInfo = info;
  token = info.authenticated && info.token ? info.token : null;
  return info;
}

export async function loginApi(password: string): Promise<void> {
  const r = await fetch('/api/auth/login', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ password }),
  });
  const data = (await r.json().catch(() => ({}))) as { token?: string; error?: string };
  if (!r.ok) throw new Error(data.error ?? '登录失败（' + r.status + '）');
  token = data.token ?? null;
  if (sessionInfo) sessionInfo = { ...sessionInfo, authenticated: true, token: data.token };
}

export async function logoutApi(): Promise<void> {
  await fetch('/api/auth/logout', { method: 'POST', credentials: 'same-origin' }).catch(() => {});
  token = null;
  if (sessionInfo) sessionInfo = { ...sessionInfo, authenticated: false, token: undefined };
}

async function session(): Promise<string> {
  if (token) return token;
  const info = await initSession();
  if (!info.authenticated || !info.token) throw new ApiError('请先登录', { code: 'UNAUTHORIZED', status: 401 });
  return info.token;
}

export class ApiError extends Error {
  code?: string;
  retryable?: boolean;
  status?: number;
  constructor(message: string, opts?: { code?: string; retryable?: boolean; status?: number }) {
    super(message);
    this.code = opts?.code;
    this.retryable = opts?.retryable;
    this.status = opts?.status;
  }
}

function formatError(raw: string, code?: string): string {
  if (code === 'RATE_LIMITED' && !raw.includes('稍后')) return `${raw}（接口限流，可稍后重试）`;
  if (code === 'TIMEOUT' && !raw.includes('超时')) return `${raw}（请求超时，请检查网络或重试）`;
  if (code === 'FILE_LOCKED' && !raw.includes('关闭')) return `${raw}（文件正被占用，请关闭相关程序后重试）`;
  return raw;
}

async function call<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const t = await session();
  const r = await fetch(path, {
    method,
    credentials: 'same-origin',
    headers: { Authorization: 'Bearer ' + t, ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}) },
    body: body !== undefined ? JSON.stringify(body) : undefined,
    signal,
  });
  const data = (await r.json().catch(() => ({}))) as { error?: string; code?: string; retryable?: boolean };
  if (!r.ok) {
    const msg = formatError(data.error ?? '请求失败（' + r.status + '）', data.code);
    throw new ApiError(msg, { code: data.code, retryable: data.retryable, status: r.status });
  }
  return data as T;
}

export const api = {
  get: <T>(p: string, signal?: AbortSignal) => call<T>('GET', p, undefined, signal),
  post: <T>(p: string, b: unknown = {}, signal?: AbortSignal) => call<T>('POST', p, b, signal),
  put: <T>(p: string, b: unknown) => call<T>('PUT', p, b),
  del: <T>(p: string) => call<T>('DELETE', p),
};

/** 调起本机原生文件/文件夹选择弹窗（桌面端与本机浏览器）。 */
export async function pickPath(
  kind: 'folder' | 'file' = 'folder',
  opts?: { title?: string; extensions?: string[] },
): Promise<string | null> {
  const r = await api.post<{ path: string | null }>('/api/system/pick-path', {
    kind,
    title: opts?.title,
    extensions: opts?.extensions ?? [],
  });
  return r.path;
}

/** 通过浏览器上传 Mod .zip 压缩包并提交导入任务。 */
export async function uploadModZip(
  file: File,
  opts?: { game?: string; name?: string },
): Promise<{ job: { id: number; label: string }; game_id: string; game_name: string; root: string }> {
  const t = await session();
  const fd = new FormData();
  fd.append('file', file);
  if (opts?.game) fd.append('game', opts.game);
  if (opts?.name) fd.append('name', opts.name);
  const r = await fetch('/api/mods/import-zip', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { Authorization: 'Bearer ' + t },
    body: fd,
  });
  const data = (await r.json().catch(() => ({}))) as { error?: string };
  if (!r.ok) throw new Error(data.error ?? '上传失败（' + r.status + '）');
  return data as { job: { id: number; label: string }; game_id: string; game_name: string; root: string };
}

/** 下载 Mod 译文 ZIP 压缩包。 */
export async function downloadModZip(modId: number, keepNewlines = false): Promise<void> {
  const t = await session();
  const url = `/api/mods/${modId}/export-zip?token=${encodeURIComponent(t)}&keep_newlines=${keepNewlines ? 'true' : 'false'}`;
  const a = document.createElement('a');
  a.href = url;
  a.download = '';
  document.body.appendChild(a);
  a.click();
  a.remove();
}

/** 订阅服务事件，断线后自动重连。返回取消函数。 */
export async function subscribe(onMessage: (data: unknown) => void, onState: (connected: boolean) => void): Promise<() => void> {
  const t = await session();
  let es: EventSource | null = null;
  let closed = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  const open = () => {
    es = new EventSource('/api/events?token=' + encodeURIComponent(t));
    es.onopen = () => onState(true);
    es.onmessage = (e) => {
      try {
        onMessage(JSON.parse(e.data));
      } catch {
        /* 忽略坏消息 */
      }
    };
    es.onerror = () => {
      onState(false);
      es?.close();
      if (!closed) retry = setTimeout(open, 3000);
    };
  };
  open();
  return () => {
    closed = true;
    clearTimeout(retry);
    es?.close();
  };
}
