<script lang="ts">
  import { api } from '../lib/api';
  import { app, doLogout, toast } from '../lib/app.svelte';
  import { i18n, setLocale, t } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import type { Settings, TextRule } from '../lib/types';

  let s = $state<Settings | null>(null);
  let games = $state<string[]>([]);
  let saving = $state(false);
  let backingUp = $state(false);
  let exportingDiag = $state(false);
  let protectText = $state('');
  let showAdvanced = $state(false);

  const advCount = $derived.by(() => {
    const p = protectText.split('\n').map((x) => x.trim()).filter(Boolean).length;
    const pre = (s?.pre_replace ?? []).filter((r) => r.pattern.length > 0).length;
    const post = (s?.post_replace ?? []).filter((r) => r.pattern.length > 0).length;
    return p + pre + post;
  });

  $effect(() => {
    api.get<Settings>('/api/settings').then((v) => {
      s = {
        ...v,
        protect_patterns: v.protect_patterns ?? [],
        pre_replace: v.pre_replace ?? [],
        post_replace: v.post_replace ?? [],
      };
      protectText = (v.protect_patterns ?? []).join('\n');
    });
    api.get<{ items: { id: string }[] }>('/api/games').then((r) => (games = r.items.map((g) => g.id)));
  });

  function toggleGame(id: string, on: boolean) {
    if (!s) return;
    s.auto_play = on ? [...new Set([...s.auto_play, id])] : s.auto_play.filter((g) => g !== id);
  }

  function addProtectPreset(pat: string) {
    const lines = protectText.split('\n').map((x) => x.trim()).filter(Boolean);
    if (!lines.includes(pat)) {
      protectText = [...lines, pat].join('\n');
    }
  }

  function addRule(which: 'pre_replace' | 'post_replace', rule: TextRule = { pattern: '', replace: '', regex: false, enabled: true }) {
    if (!s) return;
    s[which] = [...(s[which] ?? []), rule];
  }

  function delRule(which: 'pre_replace' | 'post_replace', idx: number) {
    if (!s) return;
    s[which] = (s[which] ?? []).filter((_, i) => i !== idx);
  }

  async function save() {
    if (!s) return;
    saving = true;
    try {
      const payload: Settings = {
        ...s,
        protect_patterns: protectText.split('\n').map((x) => x.trim()).filter(Boolean),
        pre_replace: (s.pre_replace ?? []).filter((r) => r.pattern.length > 0),
        post_replace: (s.post_replace ?? []).filter((r) => r.pattern.length > 0),
      };
      const saved = await api.put<Settings>('/api/settings', payload);
      s = {
        ...saved,
        protect_patterns: saved.protect_patterns ?? [],
        pre_replace: saved.pre_replace ?? [],
        post_replace: saved.post_replace ?? [],
      };
      protectText = (saved.protect_patterns ?? []).join('\n');
      toast(t('settings.savedToast'));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      saving = false;
    }
  }

  async function runBackup() {
    backingUp = true;
    try {
      const r = await api.post<{ name: string; size_bytes: number }>('/api/system/backup');
      const kb = Math.max(1, Math.round(r.size_bytes / 1024));
      toast(t('settings.backupDone', { name: r.name, kb }));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      backingUp = false;
    }
  }

  async function exportDiagnostics() {
    exportingDiag = true;
    try {
      const diag = await api.get<Record<string, unknown>>('/api/system/diagnostics');
      const blob = new Blob([JSON.stringify(diag, null, 2)], { type: 'application/json;charset=utf-8' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `unilang-diagnostics-${new Date().toISOString().slice(0, 10)}.json`;
      a.click();
      URL.revokeObjectURL(url);
      toast(t('settings.diagDone'));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      exportingDiag = false;
    }
  }
</script>

<div class="page">
  <div class="page-head">
    <h2>{t('settings.title')}</h2>
    {#if s}
      <button class="btn pri" type="button" onclick={save} disabled={saving}>
        <Icon name="save" size={14} /> {saving ? t('common.saving') : t('settings.saveBtn')}
      </button>
    {/if}
  </div>
  {#if s}
    <form class="settings-grid" onsubmit={(e) => { e.preventDefault(); save(); }}>
      <div class="col">
        <section class="box card">
          <h3>{t('settings.langCard')}</h3>
          <p class="muted small hint">{t('settings.langHint')}</p>
          <div class="row" style="gap:8px">
            <button type="button" class="btn sm" class:pri={i18n.locale === 'zh'} onclick={() => setLocale('zh')}>简体中文</button>
            <button type="button" class="btn sm" class:pri={i18n.locale === 'en'} onclick={() => setLocale('en')}>English</button>
          </div>
        </section>

        <section class="box card">
          <h3>{t('settings.maintCard')}</h3>
          <label class="field">
            <span>{t('settings.maintInterval')}<span class="q" title={t('settings.maintIntervalHelp')}>?</span></span>
            <span class="row"><input class="input num" type="number" min="0" max="1440" bind:value={s.maintain_every_min} /> {t('settings.minutes')}</span>
          </label>
          <label class="row field-inline">
            <input type="checkbox" bind:checked={s.remote} />
            <span>{t('settings.queryWorkshop')}<span class="q" title={t('settings.queryWorkshopHelp')}>?</span></span>
          </label>
          <div class="field">
            <span>{t('settings.autoPlay')}<span class="q" title={t('settings.autoPlayHelp')}>?</span></span>
            <div class="row" style="gap:12px;flex-wrap:wrap">
              {#each games as g}
                <label class="row field-inline"><input type="checkbox" checked={s.auto_play.includes(g)} onchange={(e) => toggleGame(g, (e.currentTarget as HTMLInputElement).checked)} /> {g}</label>
              {/each}
            </div>
          </div>
        </section>

        <section class="box card">
          <h3>{t('settings.backupCard')}</h3>
          <p class="muted small hint">{t('settings.backupHint')}</p>
          <div class="row" style="gap:8px;flex-wrap:wrap">
            <button type="button" class="btn" disabled={backingUp} onclick={runBackup}>
              <Icon name="database" size={14} /> {backingUp ? t('settings.backingUp') : t('settings.backupBtn')}
            </button>
            <button type="button" class="btn" disabled={exportingDiag} onclick={exportDiagnostics}>
              <Icon name="bug" size={14} /> {exportingDiag ? t('settings.exportingDiag') : t('settings.diagBtn')}
            </button>
            {#if app.authRequired}
              <button
                type="button"
                class="btn danger"
                onclick={async () => {
                  if (!confirm(t('settings.logoutAllConfirm'))) return;
                  try {
                    await api.post('/api/auth/logout-all');
                    await doLogout();
                  } catch (e) {
                    toast((e as Error).message);
                  }
                }}
              >
                <Icon name="logout" size={14} /> {t('settings.logoutAll')}
              </button>
            {/if}
          </div>
        </section>
      </div>

      <div class="col">
        <section class="box card">
          <div class="row card-head">
            <div class="grow">
              <h3>{t('settings.advCard')}</h3>
              <p class="muted small hint">{t('settings.advHint')}</p>
            </div>
            <button type="button" class="btn small" onclick={() => (showAdvanced = !showAdvanced)}>
              {showAdvanced ? t('settings.collapse') : `${t('settings.expand')}${advCount > 0 ? ` (${advCount})` : ''}`}
            </button>
          </div>

          {#if showAdvanced}
            <div class="field sep">
              <span>{t('settings.protectTitle')}<span class="q" title={t('settings.protectHelp')}>?</span></span>
              <div class="row" style="gap:6px;flex-wrap:wrap">
                <button type="button" class="chip" onclick={() => addProtectPreset('\\[/?[a-zA-Z0-9_=#-]+\\]')}>+ BBCode [b]</button>
                <button type="button" class="chip" onclick={() => addProtectPreset('§[0-9a-fk-or]')}>{t('settings.presetColor')}</button>
                <button type="button" class="chip" onclick={() => addProtectPreset('@[a-zA-Z0-9_]+@')}>{t('settings.presetVar')}</button>
              </div>
              <textarea class="input mono small" rows="3" bind:value={protectText} placeholder={t('settings.protectPlaceholder')}></textarea>
            </div>

            <div class="field sep">
              <div class="row">
                <span class="grow" style="font-weight:600">{t('settings.preReplace')}<span class="q" title={t('settings.preReplaceHelp')}>?</span></span>
                <button type="button" class="ib sm box" onclick={() => addRule('pre_replace')} title={t('settings.addRule')} aria-label={t('settings.addRule')}><Icon name="plus" size={13} /></button>
              </div>
              {#each s.pre_replace ?? [] as r, idx}
                <div class="row rule-row">
                  <input type="checkbox" bind:checked={r.enabled} title={t('common.enabled')} />
                  <input class="input grow small mono" bind:value={r.pattern} placeholder={t('settings.find')} />
                  <span class="muted">→</span>
                  <input class="input grow small mono" bind:value={r.replace} placeholder={t('settings.replaceWith')} />
                  <label class="row small"><input type="checkbox" bind:checked={r.regex} /> {t('settings.regex')}</label>
                  <button type="button" class="ib sm danger" onclick={() => delRule('pre_replace', idx)} title={t('settings.deleteRule')} aria-label={t('common.delete')}><Icon name="trash" size={13} /></button>
                </div>
              {/each}
            </div>

            <div class="field sep">
              <div class="row">
                <span class="grow" style="font-weight:600">{t('settings.postReplace')}<span class="q" title={t('settings.postReplaceHelp')}>?</span></span>
                <button type="button" class="chip" onclick={() => addRule('post_replace', { pattern: '　', replace: ' ', regex: false, enabled: true })} title={t('settings.fullToHalfTitle')}>{t('settings.fullToHalf')}</button>
                <button type="button" class="ib sm box" onclick={() => addRule('post_replace')} title={t('settings.addRule')} aria-label={t('settings.addRule')}><Icon name="plus" size={13} /></button>
              </div>
              {#each s.post_replace ?? [] as r, idx}
                <div class="row rule-row">
                  <input type="checkbox" bind:checked={r.enabled} title={t('common.enabled')} />
                  <input class="input grow small mono" bind:value={r.pattern} placeholder={t('settings.find')} />
                  <span class="muted">→</span>
                  <input class="input grow small mono" bind:value={r.replace} placeholder={t('settings.replaceWith')} />
                  <label class="row small"><input type="checkbox" bind:checked={r.regex} /> {t('settings.regex')}</label>
                  <button type="button" class="ib sm danger" onclick={() => delRule('post_replace', idx)} title={t('settings.deleteRule')} aria-label={t('common.delete')}><Icon name="trash" size={13} /></button>
                </div>
              {/each}
            </div>
          {/if}
        </section>
      </div>
    </form>
  {:else}
    <div class="muted">{t('common.loading')}</div>
  {/if}
</div>

<style>
  .page-head { display: flex; align-items: center; justify-content: space-between; max-width: 1120px; margin-bottom: 14px; }
  .page-head h2 { margin: 0; }
  .settings-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(380px, 1fr));
    gap: 16px;
    max-width: 1120px;
    align-items: start;
  }
  .col { display: flex; flex-direction: column; gap: 16px; min-width: 0; }
  .card { display: flex; flex-direction: column; gap: 14px; }
  .card h3 { margin: 0; font-size: 15px; }
  .card-head { align-items: flex-start; gap: 10px; }
  .hint { margin: 4px 0 0; line-height: 1.5; }
  .field { display: flex; flex-direction: column; gap: 6px; }
  .field > span:first-child { font-weight: 600; }
  .sep { border-top: 1px solid var(--border); padding-top: 14px; }
  .field-inline { gap: 6px; }
  .rule-row { gap: 6px; align-items: center; }
  .num { width: 100px; }
  .small { font-size: 12px; }
  @media (max-width: 768px) {
    .settings-grid { grid-template-columns: 1fr; }
  }
</style>
