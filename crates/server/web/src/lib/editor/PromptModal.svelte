<script lang="ts">
  import type { PromptPreview } from '../types';

  let {
    prompt,
    onCopy,
    onEditBrief,
    onClose,
  }: {
    prompt: PromptPreview;
    onCopy: (text: string, label: string) => void;
    onEditBrief?: () => void;
    onClose: () => void;
  } = $props();
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help prompt-dlg" role="dialog" aria-label="Prompt 预览" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:8px">
      <b class="grow">Prompt 实时预览</b>
      <span class="muted small">
        {prompt.engine_id ? `${prompt.engine_id} (${prompt.model ?? '—'})` : '默认模板（未启用大模型）'}
        {#if prompt.thinking} · 思考: {prompt.thinking}{/if}
        · 术语 {prompt.terms_count} · 参考 {prompt.examples_count}{#if prompt.related_count} · 同实体 {prompt.related_count}{/if} · 占位符 {prompt.placeholders_count} · 约 {prompt.est_tokens} tokens
      </span>
      {#if onEditBrief}
        <button class="link" onclick={() => { onClose(); onEditBrief(); }}>编辑背景</button>
      {/if}
      <button class="link" onclick={onClose}>关闭</button>
    </div>
    <div class="row small" style="margin-bottom:4px">
      <span class="muted grow">System Prompt</span>
      <button class="link" onclick={() => onCopy(prompt.system_prompt, ' System Prompt')}>复制</button>
    </div>
    <textarea class="input prompt-ta" readonly value={prompt.system_prompt}></textarea>
    <div class="row small" style="margin:8px 0 4px">
      <span class="muted grow">User Message (JSON)</span>
      <button class="link" onclick={() => onCopy(prompt.user_message, ' User Message')}>复制</button>
    </div>
    <textarea class="input prompt-ta small-ta" readonly value={prompt.user_message}></textarea>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .prompt-dlg { width: min(760px, 92vw); max-height: 86vh; display: flex; flex-direction: column; }
  .prompt-ta { font-family: ui-monospace, Consolas, monospace; font-size: 12px; min-height: 220px; resize: vertical; }
  .prompt-ta.small-ta { min-height: 110px; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
