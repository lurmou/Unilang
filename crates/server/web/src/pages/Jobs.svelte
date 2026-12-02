<script lang="ts">
  import { app } from '../lib/app.svelte';
  import { when, type JobState } from '../lib/types';

  const LABEL: Record<JobState, string> = { queued: '排队中', running: '进行中', done: '完成', failed: '失败' };
  let open = $state<number | null>(null);
</script>

<div class="page">
  <h2>任务</h2>
  <p class="muted">后台任务一个接一个执行。定时维护发起的任务标「自动」。</p>
  <table class="grid">
    <thead><tr><th>时间</th><th>任务</th><th>状态</th><th>结果</th></tr></thead>
    <tbody>
      {#each app.jobs as j (j.id)}
        <tr>
          <td class="muted nowrap">{when(j.created_at)}</td>
          <td>{j.label}{#if j.scheduled}<span class="pill auto">自动</span>{/if}</td>
          <td><span class="pill s-{j.state}">{LABEL[j.state]}</span></td>
          <td>
            {#if j.summary}
              {@const lines = j.summary.split('\n')}
              <div class="sum" class:error={j.state === 'failed'}>{open === j.id ? j.summary : lines[0]}</div>
              {#if lines.length > 1}<button class="btn sm" onclick={() => (open = open === j.id ? null : j.id)}>{open === j.id ? '收起' : `展开（${lines.length} 行）`}</button>{/if}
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
</style>
