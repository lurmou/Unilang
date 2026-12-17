<script lang="ts">
  import { api } from './api';
  import { app, toast } from './app.svelte';
  import { i18n, t } from './i18n.svelte';
  import Icon from './Icon.svelte';

  type Category = 'bug' | 'feature' | 'question';
  type SubmitResponse = {
    ok: boolean;
    id?: string;
    status?: string;
    github_issue_number?: number;
    github_issue_url?: string;
    faq_reply?: string;
    duplicate_issue_number?: number;
    error?: string;
  };
  type HistoryItem = {
    id: string;
    title: string;
    category: Category;
    status: string;
    issue_number?: number;
    issue_url?: string;
    created_at: number;
  };

  const MAX_SHOTS = 4;
  const MAX_DIM = 1920;
  const HISTORY_KEY = 'unilang_feedback_history';
  const REPO_URL = 'https://github.com/lurmou/Unilang';

  let { open = $bindable(false) }: { open: boolean } = $props();

  let category = $state<Category>('bug');
  let title = $state('');
  let description = $state('');
  let includeDiag = $state(true);
  let screenshots = $state<string[]>([]);
  let lightboxSrc = $state<string | null>(null);
  let dragOver = $state(false);
  let submitting = $state(false);
  let resultKind = $state<'ok' | 'faq' | 'err' | null>(null);
  let resultMsg = $state('');
  let resultIssueUrl = $state('');
  let resultIssueNum = $state<number | null>(null);
  let faqReply = $state('');
  let history = $state<HistoryItem[]>(loadHistory());
  let fileInputEl = $state<HTMLInputElement | null>(null);

  function loadHistory(): HistoryItem[] {
    try {
      const raw = localStorage.getItem(HISTORY_KEY);
      if (!raw) return [];
      const arr = JSON.parse(raw);
      return Array.isArray(arr) ? arr.slice(0, 10) : [];
    } catch {
      return [];
    }
  }

  function saveHistory(items: HistoryItem[]) {
    history = items.slice(0, 10);
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(history));
    } catch {}
  }

  const diagnosticsText = $derived.by(() => {
    const modCount = app.overview?.mods.length ?? 0;
    const lines = [
      `mode=${app.serverMode ? 'server' : 'desktop'}`,
      `locale=${i18n.locale}`,
      `active_game=${app.activeGame}`,
      `mods_count=${modCount}`,
      `route=${app.route.page}`,
      `platform=${navigator.platform || 'unknown'}`,
    ];
    return lines.join('\n');
  });

  function compressImageFile(file: File | Blob): Promise<string> {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onerror = () => reject(new Error('read_failed'));
      reader.onload = () => {
        const img = new Image();
        img.onerror = () => reject(new Error('decode_failed'));
        img.onload = () => {
          let { width, height } = img;
          if (width > MAX_DIM || height > MAX_DIM) {
            const scale = Math.min(MAX_DIM / width, MAX_DIM / height);
            width = Math.max(1, Math.round(width * scale));
            height = Math.max(1, Math.round(height * scale));
          }
          const canvas = document.createElement('canvas');
          canvas.width = width;
          canvas.height = height;
          const ctx = canvas.getContext('2d');
          if (!ctx) {
            reject(new Error('canvas_unavailable'));
            return;
          }
          ctx.drawImage(img, 0, 0, width, height);
          let out = canvas.toDataURL('image/webp', 0.85);
          if (!out.startsWith('data:image/webp')) {
            out = canvas.toDataURL('image/jpeg', 0.85);
          }
          resolve(out);
        };
        img.src = String(reader.result || '');
      };
      reader.readAsDataURL(file);
    });
  }

  async function addImageFiles(files: Iterable<File | Blob>) {
    for (const file of files) {
      if (screenshots.length >= MAX_SHOTS) {
        toast(t('feedback.maxShots', { n: MAX_SHOTS }));
        break;
      }
      if (file.type && !file.type.startsWith('image/')) continue;
      try {
        const b64 = await compressImageFile(file);
        screenshots = [...screenshots, b64];
      } catch {
        toast(t('feedback.imageFailed'));
      }
    }
  }

  function onFileChange(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      void addImageFiles(Array.from(input.files));
      input.value = '';
    }
  }

  function onDrop(e: DragEvent) {
    e.preventDefault();
    dragOver = false;
    const files = e.dataTransfer?.files;
    if (files && files.length > 0) {
      void addImageFiles(Array.from(files));
    }
  }

  function removeShot(idx: number) {
    screenshots = screenshots.filter((_, i) => i !== idx);
  }

  function buildMarkdownFallback(): string {
    const parts = [
      `## [${category.toUpperCase()}] ${title.trim()}`,
      '',
      description.trim() || '(no details)',
    ];
    if (includeDiag) {
      parts.push('', '### Diagnostics', '```', diagnosticsText, '```');
    }
    return parts.join('\n');
  }

  async function copyFallbackAndOpen() {
    try {
      await navigator.clipboard.writeText(buildMarkdownFallback());
      toast(t('feedback.fallbackCopied'));
    } catch {}
    window.open(`${REPO_URL}/issues/new`, '_blank', 'noopener,noreferrer');
  }

  async function copyIssueLink() {
    if (!resultIssueUrl) return;
    try {
      await navigator.clipboard.writeText(resultIssueUrl);
      toast(t('feedback.linkCopied'));
    } catch {}
  }

  async function handleSubmit(forceCreate = false) {
    if (submitting) return;
    if (title.trim().length < 2) {
      toast(t('feedback.titleRequired'));
      return;
    }
    submitting = true;
    resultKind = null;
    resultMsg = '';
    resultIssueUrl = '';
    resultIssueNum = null;
    faqReply = '';
    try {
      const res = await api.post<SubmitResponse>('/api/feedback/submit', {
        category,
        title: title.trim(),
        description: description.trim(),
        locale: i18n.locale,
        diagnostics: includeDiag ? diagnosticsText : '',
        screenshots_b64: screenshots.slice(0, MAX_SHOTS),
        force_create: forceCreate,
      });
      if (res.status === 'faq' && res.faq_reply) {
        resultKind = 'faq';
        faqReply = res.faq_reply;
      } else {
        resultKind = 'ok';
        resultIssueUrl = res.github_issue_url || '';
        resultIssueNum = res.github_issue_number ?? res.duplicate_issue_number ?? null;
        resultMsg = resultIssueNum
          ? t('feedback.submittedWithIssue', { n: resultIssueNum })
          : t('feedback.submittedOk');
        if (res.id) {
          saveHistory([
            {
              id: res.id,
              title: title.trim(),
              category,
              status: res.status || 'synced',
              issue_number: resultIssueNum ?? undefined,
              issue_url: resultIssueUrl || undefined,
              created_at: Date.now(),
            },
            ...history.filter((h) => h.id !== res.id),
          ]);
        }
        title = '';
        description = '';
        screenshots = [];
      }
    } catch (err) {
      resultKind = 'err';
      resultMsg = (err as Error).message || t('feedback.submitFailed');
    } finally {
      submitting = false;
    }
  }

  $effect(() => {
    if (!open) return;
    const onPaste = (e: ClipboardEvent) => {
      const items = e.clipboardData?.items;
      if (!items) return;
      const imgs: File[] = [];
      for (const item of Array.from(items)) {
        if (item.type.startsWith('image/')) {
          const f = item.getAsFile();
          if (f) imgs.push(f);
        }
      }
      if (imgs.length > 0) {
        e.preventDefault();
        void addImageFiles(imgs);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (lightboxSrc) {
          lightboxSrc = null;
        } else {
          open = false;
        }
      }
    };
    window.addEventListener('paste', onPaste);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('paste', onPaste);
      window.removeEventListener('keydown', onKey);
    };
  });
</script>

{#if open}
  <div class="fb-backdrop" role="presentation" onclick={(e) => { if (e.target === e.currentTarget) open = false; }}>
    <div class="box fb-dialog" role="dialog" aria-modal="true" aria-label={t('feedback.title')}>
      <div class="row fb-head">
        <Icon name="bug" size={16} />
        <strong class="grow" style="font-size:14px">{t('feedback.title')}</strong>
        <span class="muted" style="font-size:11px">Ctrl+Shift+F</span>
        <button class="ib sm" type="button" onclick={() => (open = false)} aria-label={t('common.close')}>
          <Icon name="x" size={14} />
        </button>
      </div>

      <div class="fb-body">
        <div class="row" style="gap:6px;flex-wrap:wrap">
          <button type="button" class="chip" aria-pressed={category === 'bug'} onclick={() => (category = 'bug')}>
            {t('feedback.typeBug')}
          </button>
          <button type="button" class="chip" aria-pressed={category === 'feature'} onclick={() => (category = 'feature')}>
            {t('feedback.typeFeature')}
          </button>
          <button type="button" class="chip" aria-pressed={category === 'question'} onclick={() => (category = 'question')}>
            {t('feedback.typeQuestion')}
          </button>
        </div>

        <label class="fb-field">
          <span class="fb-label">{t('feedback.titleLabel')}</span>
          <input
            class="input"
            bind:value={title}
            maxlength="120"
            placeholder={t('feedback.titlePlaceholder')}
          />
        </label>

        <label class="fb-field">
          <span class="fb-label">{t('feedback.descLabel')}</span>
          <textarea
            class="input"
            rows="4"
            maxlength="4000"
            bind:value={description}
            placeholder={t('feedback.descPlaceholder')}
          ></textarea>
        </label>

        <div class="fb-field">
          <div class="row">
            <span class="fb-label grow">{t('feedback.screenshotsLabel')}</span>
            <span class="muted" style="font-size:11px">{screenshots.length} / {MAX_SHOTS}</span>
          </div>
          <div
            class="fb-drop"
            class:over={dragOver}
            role="presentation"
            ondragover={(e) => { e.preventDefault(); dragOver = true; }}
            ondragleave={() => (dragOver = false)}
            ondrop={onDrop}
            onclick={() => fileInputEl?.click()}
          >
            <input
              bind:this={fileInputEl}
              type="file"
              accept="image/png,image/jpeg,image/webp,image/gif"
              multiple
              style="display:none"
              aria-label={t('feedback.screenshotsLabel')}
              onchange={onFileChange}
            />
            <span class="muted" style="font-size:12px">{t('feedback.dropzoneHint')}</span>
          </div>
          {#if screenshots.length > 0}
            <div class="fb-thumbs">
              {#each screenshots as src, i (i)}
                <div class="fb-thumb">
                  <button type="button" class="fb-thumb-img" onclick={() => (lightboxSrc = src)} aria-label={t('feedback.previewImage')}>
                    <img {src} alt="" />
                  </button>
                  <button type="button" class="fb-thumb-del" onclick={() => removeShot(i)} aria-label={t('common.delete')}>
                    <Icon name="x" size={11} />
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <div class="fb-diag">
          <label class="row" style="gap:6px;cursor:pointer">
            <input type="checkbox" bind:checked={includeDiag} />
            <span style="font-size:12px">{t('feedback.includeDiag')}</span>
          </label>
          <details style="margin-top:4px">
            <summary class="muted" style="font-size:11px;cursor:pointer">{t('feedback.previewDiag')}</summary>
            <pre class="mono fb-pre">{diagnosticsText}</pre>
          </details>
        </div>

        {#if resultKind === 'faq'}
          <div class="fb-result warn">
            <div style="font-weight:600;margin-bottom:4px">{t('feedback.faqTitle')}</div>
            <div style="white-space:pre-wrap;font-size:12px;margin-bottom:8px">{faqReply}</div>
            <button type="button" class="btn sm pri" disabled={submitting} onclick={() => handleSubmit(true)}>
              {t('feedback.forceSubmit')}
            </button>
          </div>
        {:else if resultKind === 'ok'}
          <div class="fb-result ok">
            <div style="font-size:12px;margin-bottom:6px">{resultMsg}</div>
            {#if resultIssueUrl}
              <div class="row" style="gap:6px">
                <a class="btn sm pri" href={resultIssueUrl} target="_blank" rel="noopener noreferrer">{t('feedback.openIssue')}</a>
                <button type="button" class="btn sm" onclick={copyIssueLink}>{t('feedback.copyLink')}</button>
              </div>
            {/if}
          </div>
        {:else if resultKind === 'err'}
          <div class="fb-result err">
            <div style="font-size:12px;margin-bottom:6px">{t('feedback.submitFailed')}: {resultMsg}</div>
            <button type="button" class="btn sm" onclick={copyFallbackAndOpen}>{t('feedback.copyFallback')}</button>
          </div>
        {/if}

        {#if history.length > 0}
          <details class="fb-hist">
            <summary class="muted" style="font-size:11px;cursor:pointer">
              {t('feedback.historyTitle')} ({history.length})
            </summary>
            <div class="fb-hist-list">
              {#each history as item (item.id)}
                <div class="row fb-hist-item">
                  <span class="grow" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">{item.title}</span>
                  {#if item.issue_url && item.issue_number}
                    <a href={item.issue_url} target="_blank" rel="noopener noreferrer" class="mono">#{item.issue_number}</a>
                  {:else}
                    <span class="muted mono">{item.id}</span>
                  {/if}
                </div>
              {/each}
            </div>
          </details>
        {/if}
      </div>

      <div class="row fb-foot">
        <span class="muted grow" style="font-size:11px">{t('feedback.noProxyHint')}</span>
        <button type="button" class="btn" onclick={() => (open = false)}>{t('common.close')}</button>
        <button type="button" class="btn pri" disabled={submitting || title.trim().length < 2} onclick={() => handleSubmit(false)}>
          {submitting ? t('feedback.submitting') : t('feedback.submit')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if lightboxSrc}
  <div class="fb-lightbox" role="presentation" onclick={() => (lightboxSrc = null)}>
    <img src={lightboxSrc} alt="" />
  </div>
{/if}

<style>
  .fb-backdrop { position: fixed; inset: 0; background: rgba(0, 0, 0, .48); display: grid; place-items: center; z-index: 70; padding: 16px; }
  .fb-dialog { width: 100%; max-width: 560px; max-height: 90dvh; display: flex; flex-direction: column; padding: 0; overflow: hidden; box-shadow: 0 18px 48px rgba(0, 0, 0, .35); }
  .fb-head { padding: 12px 14px; border-bottom: 1px solid var(--border); }
  .fb-body { padding: 14px; overflow-y: auto; display: flex; flex-direction: column; gap: 12px; }
  .fb-foot { padding: 10px 14px; border-top: 1px solid var(--border); background: var(--panel2); }
  .fb-field { display: flex; flex-direction: column; gap: 4px; }
  .fb-label { font-size: 12px; font-weight: 600; color: var(--muted); }
  .fb-drop { border: 1.5px dashed var(--border); border-radius: 8px; padding: 12px; text-align: center; cursor: pointer; background: var(--panel2); transition: border-color .15s, background .15s; }
  .fb-drop:hover, .fb-drop.over { border-color: var(--accent); background: var(--accent-bg); }
  .fb-thumbs { display: flex; gap: 8px; flex-wrap: wrap; margin-top: 6px; }
  .fb-thumb { position: relative; width: 76px; height: 56px; border-radius: 6px; overflow: hidden; border: 1px solid var(--border); }
  .fb-thumb-img { width: 100%; height: 100%; padding: 0; border: 0; background: transparent; cursor: pointer; display: block; }
  .fb-thumb-img img { width: 100%; height: 100%; object-fit: cover; display: block; }
  .fb-thumb-del { position: absolute; top: 2px; right: 2px; width: 18px; height: 18px; border-radius: 50%; border: 0; background: rgba(0, 0, 0, .65); color: #fff; display: grid; place-items: center; cursor: pointer; padding: 0; }
  .fb-diag { padding: 8px 10px; border-radius: 6px; background: var(--panel2); border: 1px solid var(--border); }
  .fb-pre { margin: 6px 0 0; padding: 6px 8px; background: var(--panel); border-radius: 4px; font-size: 11px; max-height: 110px; overflow: auto; }
  .fb-result { padding: 10px 12px; border-radius: 8px; border: 1px solid var(--border); }
  .fb-result.ok { background: var(--ok-bg); border-color: var(--ok); }
  .fb-result.warn { background: var(--warn-bg); border-color: var(--warn); }
  .fb-result.err { background: var(--danger-bg); border-color: var(--danger); }
  .fb-hist { border-top: 1px solid var(--border); padding-top: 8px; }
  .fb-hist-list { display: flex; flex-direction: column; gap: 4px; margin-top: 6px; font-size: 12px; }
  .fb-hist-item { padding: 3px 6px; border-radius: 4px; background: var(--panel2); }
  .fb-lightbox { position: fixed; inset: 0; background: rgba(0, 0, 0, .82); display: grid; place-items: center; z-index: 80; padding: 24px; cursor: zoom-out; }
  .fb-lightbox img { max-width: 92vw; max-height: 90vh; border-radius: 8px; box-shadow: 0 8px 32px rgba(0, 0, 0, .5); }
</style>
