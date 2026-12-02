// 与后台服务通信：先从同源 /api/session 取令牌，之后每个请求带 Bearer 令牌。

let token: string | null = null;

async function session(): Promise<string> {
  if (token) return token;
  const r = await fetch('/api/session');
  if (!r.ok) throw new Error('无法连接后台服务（' + r.status + '）');
  token = ((await r.json()) as { token: string }).token;
  return token;
}

export class ApiError extends Error {}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  const t = await session();
  const r = await fetch(path, {
    method,
    headers: { Authorization: 'Bearer ' + t, ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}) },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  const data = await r.json().catch(() => ({}));
  if (!r.ok) throw new ApiError((data as { error?: string }).error ?? '请求失败（' + r.status + '）');
  return data as T;
}

export const api = {
  get: <T>(p: string) => call<T>('GET', p),
  post: <T>(p: string, b: unknown = {}) => call<T>('POST', p, b),
  put: <T>(p: string, b: unknown) => call<T>('PUT', p, b),
  del: <T>(p: string) => call<T>('DELETE', p),
};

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
