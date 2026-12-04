<script lang="ts">
  let {
    meta,
    keys,
    recordingKey,
    formatCombo,
    onToggleRecord,
    onReset,
    onClose,
  }: {
    meta: { id: string; label: string }[];
    keys: Record<string, string>;
    recordingKey: string | null;
    formatCombo: (combo: string) => string;
    onToggleRecord: (id: string) => void;
    onReset: () => void;
    onClose: () => void;
  } = $props();
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help key-dlg" role="dialog" aria-label="快捷键设置" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">快捷键设置（点击按键即可自定义）</b>
      <button class="link small" onclick={onReset}>恢复默认</button>
      <button class="link small" onclick={onClose}>关闭</button>
    </div>
    <table>
      <tbody>
        {#each meta as m (m.id)}
          <tr>
            <td>{m.label}</td>
            <td style="text-align:right">
              <button
                class="kbd-btn"
                class:rec={recordingKey === m.id}
                onclick={() => onToggleRecord(m.id)}
                title="点击后按下新快捷键（Esc 取消）"
              >{recordingKey === m.id ? '请按下按键…' : formatCombo(keys[m.id])}</button>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
    <div class="muted small" style="margin-top:8px; border-top:1px solid var(--border); padding-top:6px">
      固定快捷键：<span class="kbd">Ctrl+1~9</span> 采用候选 · <span class="kbd">Ctrl+Shift+1~9</span> 插入占位符 · <span class="kbd">↑ ↓</span> 切换条目（输入框内加 Alt） · <span class="kbd">Ctrl+F</span> 搜索 · <span class="kbd">Esc</span> 撤销修改
    </div>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .help td { padding: 3px 8px; font-size: 12px; }
  .key-dlg { width: min(460px, 92vw); }
  .key-dlg table { width: 100%; border-collapse: collapse; }
  .key-dlg td { padding: 5px 4px; border-bottom: 1px solid color-mix(in srgb, var(--border) 60%, transparent); }
  .kbd-btn { font: 11px ui-monospace, Consolas, monospace; border: 1px solid var(--border); border-bottom-width: 2px; border-radius: 5px; padding: 2px 8px; background: var(--panel2); color: var(--text); cursor: pointer; }
  .kbd-btn:hover { border-color: var(--accent); color: var(--accent); }
  .kbd-btn.rec { border-color: var(--accent); background: var(--accent-bg); color: var(--accent); font-weight: 600; }
  .kbd { font-family: ui-monospace, Consolas, monospace; font-size: 11px; padding: 1px 4px; border: 1px solid var(--border); border-radius: 4px; background: var(--bg); }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
