<script lang="ts">
  import { api } from '../lib/api';
  import { app, toast } from '../lib/app.svelte';
  import { t, type MessageKey } from '../lib/i18n.svelte';
  import Icon from '../lib/Icon.svelte';
  import { when, type JobState } from '../lib/types';

  const LABEL_KEY: Record<JobState, MessageKey> = {
    queued: 'jobs.queued',
    running: 'jobs.running',
    done: 'jobs.done',
    failed: 'jobs.failed',
    cancelled: 'jobs.cancelled',
  };
  let open = $state<number | null>(null);
  let cancelling = $state<number | null>(null);

  async function cancelJob(id: number) {
    cancelling = id;
    try {
      await api.post(`/api/jobs/${id}/cancel`);
      toast(t('jobs.cancelSent'));
    } catch (e) {
      toast((e as Error).message);
    } finally {
      cancelling = null;
    }
  }
</script>

<div class="page">
  <h2>{t('jobs.title')}<span class="q" title={t('jobs.help')}>?</span></h2>
  <table class="grid">
    <thead><tr><th>{t('jobs.colTime')}</th><th>{t('jobs.colJob')}</th><th>{t('jobs.colState')}</th><th>{t('jobs.colResult')}</th></tr></thead>
    <tbody>
      {#each app.jobs as j (j.id)}
        <tr>
          <td class="muted nowrap">{when(j.created_at)}</td>
          <td>{j.label}{#if j.scheduled}<span class="pill auto">{t('jobs.auto')}</span>{/if}</td>
          <td>
            <span class="pill s-{j.state}">{t(LABEL_KEY[j.state])}</span>
            {#if j.state === 'queued' || j.state === 'running'}
              <button class="ib sm danger" style="margin-left:4px" disabled={cancelling === j.id} onclick={() => cancelJob(j.id)} title={t('jobs.cancelTitle')} aria-label={t('jobs.cancelLabel')}><Icon name="stop" size={12} /></button>
            {/if}
          </td>
          <td>
            {#if j.state === 'running' && j.progress}
              {@const pct = j.progress.total > 0 ? Math.min(100, Math.round((j.progress.done / j.progress.total) * 100)) : 0}
              <div class="prog-wrap">
                {#if j.progress.total > 0}
                  <div class="prog-bar"><div class="prog-fill" style="width:{pct}%"></div></div>
                  <span class="prog-pct">{pct}%</span>
                {/if}
                <span class="muted prog-detail">{j.progress.detail}</span>
              </div>
            {:else if j.summary}
              {@const lines = j.summary.split('\n')}
              <div class="sum" class:error={j.state === 'failed'}>{open === j.id ? j.summary : lines[0]}</div>
              {#if lines.length > 1}<button class="ib sm" onclick={() => (open = open === j.id ? null : j.id)} title={open === j.id ? t('jobs.collapse') : t('jobs.expand', { n: lines.length })} aria-label={t('jobs.toggleExpand')}><Icon name={open === j.id ? 'chevron-up' : 'chevron-down'} size={13} /></button>{/if}
            {/if}
          </td>
        </tr>
      {:else}
        <tr><td colspan="4" class="empty">{t('jobs.empty')}</td></tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  .nowrap { white-space: nowrap; }
  .sum { white-space: pre-wrap; word-break: break-word; }
  .pill { background: var(--panel2); color: var(--muted); }
  .auto { margin-left: 6px; }
  .s-running, .s-queued { background: var(--accent-bg); color: var(--accent); }
  .s-done { background: var(--ok-bg); color: var(--ok); }
  .s-failed { background: var(--danger-bg); color: var(--danger); }
  .s-cancelled { background: var(--warn-bg); color: var(--warn); }
  .prog-wrap { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .prog-bar { width: 120px; height: 6px; border-radius: 999px; background: var(--panel2); overflow: hidden; flex-shrink: 0; }
  .prog-fill { height: 100%; background: var(--accent); transition: width .2s ease; }
  .prog-pct { font-size: 12px; font-variant-numeric: tabular-nums; color: var(--accent); min-width: 32px; }
  .prog-detail { font-size: 12px; }
</style>
