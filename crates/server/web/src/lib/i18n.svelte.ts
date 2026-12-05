import { zh, type MessageKey } from './locales/zh';
import { en } from './locales/en';
import type { ModStatus, UnitState } from './types';

export type UiLocale = 'zh' | 'en';
export type { MessageKey };

const STORAGE_KEY = 'unilang.ui.lang';
const MESSAGES: Record<UiLocale, Record<MessageKey, string>> = { zh, en };

function detectInitialLocale(): UiLocale {
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    if (saved === 'zh' || saved === 'en') return saved;
    const nav = (navigator.language || '').toLowerCase();
    return nav.startsWith('zh') ? 'zh' : 'en';
  } catch {
    return 'zh';
  }
}

export const i18n = $state<{ locale: UiLocale }>({ locale: detectInitialLocale() });

function syncHtmlLang(lang: UiLocale) {
  try {
    document.documentElement.lang = lang === 'zh' ? 'zh-CN' : 'en';
  } catch {
    // ignore in non-DOM contexts
  }
}
syncHtmlLang(i18n.locale);

export function setLocale(lang: UiLocale) {
  i18n.locale = lang;
  syncHtmlLang(lang);
  try {
    localStorage.setItem(STORAGE_KEY, lang);
  } catch {
    // ignore storage errors
  }
}

export function toggleLocale() {
  setLocale(i18n.locale === 'zh' ? 'en' : 'zh');
}

export function t(key: MessageKey, params?: Record<string, string | number>): string {
  const raw = MESSAGES[i18n.locale][key] ?? MESSAGES.zh[key] ?? key;
  if (!params) return raw;
  return raw.replace(/\{(\w+)\}/g, (_, k: string) =>
    params[k] !== undefined ? String(params[k]) : `{${k}}`,
  );
}

/** Inline bilingual helper for long page-local hints and descriptions. */
export function tr(zhText: string, enText: string): string {
  return i18n.locale === 'en' ? enText : zhText;
}

export function modStatusLabel(status: ModStatus): string {
  const key = `modStatus.${status}` as MessageKey;
  return key in MESSAGES.zh ? t(key) : status;
}

export function unitStateLabel(state: UnitState): string {
  const key = `unitState.${state}` as MessageKey;
  return key in MESSAGES.zh ? t(key) : state;
}

export function originLabel(origin: string): string {
  const key = `origin.${origin}` as MessageKey;
  return key in MESSAGES.zh ? t(key) : origin;
}
