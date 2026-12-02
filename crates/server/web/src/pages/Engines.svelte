<script lang="ts">
  import { api } from '../lib/api';
  import { app } from '../lib/app.svelte';
  import { num, type EngineRow } from '../lib/types';

  let data = $state<{ configured: boolean; path: string; month?: string; items: EngineRow[] } | null>(null);
  $effect(() => {
    void app.version;
    api.get<typeof data>('/api/engines').then((d) => (data = d));
  });
</script>

<div class="page">
  <h2>翻译引擎</h2>
  {#if !data}
    <div class="muted">读取中…</div>
  {:else if !data.configured}
    <div class="box">
      <p>还没有引擎配置。在命令行运行：</p>
      <pre class="mono">unilang engine init
unilang engine set-key microsoft</pre>
      <p class="muted">然后打开 <span class="mono">{data.path}</span>，把要用的引擎改成 <span class="mono">enabled = true</span>。密钥存进 Windows 凭据管理器，不写进配置文件。</p>
    </div>
  {:else}
    <p class="muted">配置文件：<span class="mono">{data.path}</span> · {data.month} 月用量。按配置里的顺序依次使用；某个引擎本月额度用完会自动换下一个。</p>
    <table class="grid">
      <thead><tr><th>引擎</th><th>类型</th><th>状态</th><th>本月用量</th><th></th></tr></thead>
      <tbody>
        {#each data.items as e}
          <tr>
            <td><b>{e.id}</b></td>
            <td>{e.llm ? '大模型（精修）' : '机翻'}</td>
            <td>
              {#if !e.enabled}<span class="muted">未启用</span>
              {:else if e.exhausted}<span class="warn">本月已用尽</span>
              {:else if !e.ready}<span class="error">不可用</span>
              {:else}<span class="ok">可用</span>{/if}
            </td>
            <td style="min-width:200px">
              {num(e.used)} 字符{#if e.limit} / {num(e.limit)}{/if}
              {#if e.limit}<div class="bar"><i style="width:{Math.min(100, (e.used * 100) / e.limit)}%"></i></div>{/if}
            </td>
            <td class="muted small">{e.problem ?? ''}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    <p class="muted small">改密钥：<span class="mono">unilang engine set-key &lt;名字&gt;</span>；试一句：<span class="mono">unilang engine test &lt;引擎&gt;</span>。</p>
  {/if}
</div>

<style>
  pre { background: var(--panel2); padding: 8px 10px; border-radius: 6px; }
  .ok { color: var(--ok); }
  .warn { color: var(--warn); }
  .small { font-size: 12px; }
</style>
