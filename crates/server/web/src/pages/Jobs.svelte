<script lang="ts">
  import { api } from '../lib/api';
  import { app, toast } from '../lib/app.svelte';
  import Icon from '../lib/Icon.svelte';
  import { when, type JobState } from '../lib/types';

  const LABEL: Record<JobState, string> = { queued: '排队中', running: '进行中', done: '完成', failed: '失败', cancelled: '已取消' };
  let open = $state<number | null>(null);
  let cancelling = $state<number | null>(null);

  async function cancelJob(id: number) {
    cancelling = id;
    try {
      await api.post(`/api/jobs/${id}/cancel`);
      toast('已发送取消请求（当前批次完成后会安全保存并退出）');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      cancelling = null;
    }
  }
</script>

<div class="page">
  <h2>任务<span class="q" title="后台任务按顺序执行，定时维护发起的任务标「自动」">?</span></h2>
  <table class="grid">
    <thead><tr><th>时间</th><th>任务</th><th>状态</th><th>结果</th></tr></thead>
    <tbody>
      {#each app.jobs as j (j.id)}
        <tr>
          <td class="muted nowrap">{when(j.created_at)}</td>
          <td>{j.label}{#if j.scheduled}<span class="pill auto">自动</span>{/if}</td>
          <td>
            <span class="pill s-{j.state}">{LABEL[j.state]}</span>
            {#if j.state === 'queued' || j.state === 'running'}
              <button class="ib sm danger" style="margin-left:4px" disabled={cancelling === j.id} onclick={() => cancelJob(j.id)} title="取消任务（当前批次完成后安全保存退出）" aria-label="取消任务"><Icon name="stop" size={12} /></button>
            {/if}
          </td>
          <td>
            {#if j.summary}
              {@const lines = j.summary.split('\n')}
              <div class="sum" class:error={j.state === 'failed'}>{open === j.id ? j.summary : lines[0]}</div>
              {#if lines.length > 1}<button class="ib sm" onclick={() => (open = open === j.id ? null : j.id)} title={open === j.id ? '收起详情' : `展开全部（${lines.length} 行）`} aria-label="展开收起"><Icon name={open === j.id ? 'chevron-up' : 'chevron-down'} size={13} /></button>{/if}
            {/if}
          </td>
        </tr>
      {:else}
        <tr><td colspan="4" class="empty">还没有任务。</td></tr>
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
</style>
