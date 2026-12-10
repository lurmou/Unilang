// 与 crates/server/src/api.rs 的 JSON 一致。

export type UnitState = 'untranslated' | 'draft' | 'translated' | 'reviewed' | 'final' | 'needs_review' | 'obsolete';
export type ModStatus = 'new' | 'in_progress' | 'awaiting_review' | 'complete' | 'has_update' | 'published' | 'removed';

export interface Counts {
  untranslated: number; draft: number; translated: number; reviewed: number;
  final_: number; needs_review: number; obsolete: number;
}

export interface ModRow {
  id: number; game_id: string; name: string; root: string;
  counts: Counts; status: ModStatus; percent: number; doubt: number;
  chars: number; chars_todo: number;
  workshop_id: number | null; title: string | null;
  remote_time_updated: number | null; last_checked: number | null;
}

export type JobState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';
export interface JobProgress {
  done: number; total: number; detail: string;
}
export interface Job {
  id: number; label: string; kind: Record<string, unknown> & { kind: string };
  state: JobState; summary: string; progress?: JobProgress | null;
  created_at: number; finished_at: number | null; scheduled: boolean;
}

export interface Overview {
  mods: ModRow[]; tm_count: number; jobs_active: number; recent_jobs: Job[];
  games: { id: string; name: string }[];
}

export interface Unit {
  id: number; resource: string; key: string; source: string; text: string | null;
  state: UnitState; locked: boolean; doubt: boolean; origin: string | null; updated_at: number | null;
  baseline: string | null; diff: Diff | null; lint: number;
  /** 额外版本列：版本 → 译文。 */
  extra?: Record<string, string | null>;
}

/** 参考版本。ref：base（mod 自带）/ d:last（上次交稿）/ v:<id>（导入或快照）。 */
export interface Version {
  ref: string; name: string; kind: 'upstream' | 'delivery' | 'import' | 'snapshot';
  count: number; differs: number; source_path: string | null; at: number | null; stale: boolean;
}
export interface Versions {
  items: Version[];
  mine: { count: number; reviewed: number; resources: { id: number; source: string; target: string; working_path: string | null }[] };
}

export type Diff = 'same' | 'modified' | 'no_baseline' | 'baseline_only';

export interface Compare {
  same: number; modified: number; no_baseline: number; baseline_only: number; lint: number; with_baseline: number;
  resources: { id: number; source: string; target: string; working_path: string | null }[];
  last_delivery: { at: number; note: string | null } | null;
}

export interface Finding { kind: string; severity: 'error' | 'warning' | 'info'; detail: string }

export interface UnitDetail {
  unit: Unit; mod_id: number;
  note?: string | null;
  terms: { source: string; target: string; forbidden: string[]; note: string | null }[];
  tm: { score: number; source: string; target: string; quality: string; game: string; mod: string | null }[];
  history: { at: number; kind: string; actor: string; old: string | null; new: string | null }[];
  qa: Finding[];
  source_change: { old: string; new: string } | null;
  siblings: { id: number; mod_id: number; mod: string; key: string; text: string | null; locked: boolean }[];
  related?: { id: number; key: string; role: string; label: string; source: string; text: string | null; resource: string }[];
  neighbors?: { id: number; seq: number; key: string; source: string; text: string | null; dir: 'prev' | 'next' }[];
  versions: { ref: string; name: string; text: string }[];
  placeholders: string[];
}

export type EngineKind = 'microsoft' | 'deepl' | 'google' | 'tencent' | 'baidu' | 'openai';
export interface EngineError { code: string; label: string; advice?: string; detail: string }
export interface EngineRow {
  id: string; kind: EngineKind; llm: boolean; enabled: boolean; ready: boolean; problem: string | null;
  error: EngineError | null;
  used: number; limit: number | null; exhausted: boolean; exhausted_note: string | null;
  requests?: number; prompt_tokens?: number; completion_tokens?: number;
  region: string | null; model: string | null; base_url: string | null; json_mode: boolean | null;
  auth_header?: string | null;
  thinking?: string | null;
  system_prompt?: string | null;
  min_interval_ms?: number | null;
  max_batch?: number | null;
  key_hint: string | null; secret_hint: string | null;
}

export interface PromptPreview {
  engine_id: string | null;
  model: string | null;
  thinking: string | null;
  system_prompt: string;
  user_message: string;
  terms_count: number;
  examples_count: number;
  related_count?: number;
  placeholders_count: number;
  est_tokens: number;
}

export interface ModelInfo {
  id: string;
  owned_by?: string | null;
  reasoning: boolean;
}

export interface ProbeModelsResponse {
  ok: boolean;
  resolved_base_url?: string;
  normalized_from?: string | null;
  models?: ModelInfo[];
  total_raw?: number;
  filtered_out?: number;
  degraded?: boolean;
  warning?: string | null;
  error?: EngineError;
}

export interface PingResult {
  model: string;
  ok: boolean;
  ms?: number;
  error?: EngineError;
}

export interface PingModelsResponse {
  ok: boolean;
  resolved_base_url?: string;
  results?: PingResult[];
  error?: EngineError;
}

/** 用「万」显示字数：64万、1.2万、800。 */
export function wan(n: number): string {
  if (n < 10000) return String(n);
  const w = n / 10000;
  return (w >= 10 ? Math.round(w) : Math.round(w * 10) / 10) + ' 万';
}

export interface TextRule { pattern: string; replace: string; regex: boolean; enabled: boolean }
export interface Settings {
  maintain_every_min: number;
  remote: boolean;
  auto_play: string[];
  protect_patterns?: string[];
  pre_replace?: TextRule[];
  post_replace?: TextRule[];
}

export interface Term {
  id: number; scope: string; source: string; target: string; pos: string | null; note: string | null;
  forbidden: string[]; case_sensitive: boolean; approved: boolean;
}

export const UNIT_STATE: Record<UnitState, string> = {
  untranslated: '未翻译', draft: '草稿', translated: '已翻译', reviewed: '已校对',
  final: '定稿', needs_review: '需复核', obsolete: '已废弃',
};

export const MOD_STATUS: Record<ModStatus, { label: string; cls: string }> = {
  new: { label: '新收录', cls: 'new' },
  in_progress: { label: '翻译中', cls: 'prog' },
  awaiting_review: { label: '待校对', cls: 'rev' },
  complete: { label: '已完成', cls: 'pub' },
  has_update: { label: '有更新', cls: 'upd' },
  published: { label: '已发布', cls: 'pub' },
  removed: { label: '已删除', cls: 'del' },
};

export const ORIGIN: Record<string, string> = {
  human: '人工', import: '导入', tm: '翻译记忆', glossary: '术语直出', mt: '机翻', llm: '大模型',
};

export function when(ts: number | null | undefined): string {
  if (!ts) return '—';
  const d = new Date(ts * 1000);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export interface Advice {
  id: string; sig: string; level: 'warn' | 'info'; text: string;
  href: string | null; job: Record<string, unknown> | null;
}

export function num(n: number): string {
  return n >= 10000 ? (n / 1000).toFixed(0) + 'k' : String(n);
}
