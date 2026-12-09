<script lang="ts">
  import { api } from '../api';
  import { toast } from '../app.svelte';
  import { t, tr } from '../i18n.svelte';

  let {
    modId,
    modName,
    gameId,
    initialGameBrief = '',
    defaultGameBrief = '',
    initialSteamAppId = null,
    initialBrief = '',
    initialWorkshopId = null,
    onSaved,
    onClose,
  }: {
    modId: number;
    modName: string;
    gameId: string;
    initialGameBrief?: string;
    defaultGameBrief?: string;
    initialSteamAppId?: number | null;
    initialBrief?: string;
    initialWorkshopId?: number | null;
    onSaved: (hasCustom: boolean) => void;
    onClose: () => void;
  } = $props();

  let gameBrief = $state('');
  let appid = $state('');
  let brief = $state('');
  let wid = $state('');
  let initialized = false;
  $effect(() => {
    if (!initialized) {
      initialized = true;
      gameBrief = initialGameBrief;
      appid = initialSteamAppId ? String(initialSteamAppId) : '';
      brief = initialBrief;
      wid = initialWorkshopId ? String(initialWorkshopId) : '';
    }
  });
  let saving = $state(false);
  let fetchingGame = $state(false);
  let fetchingMod = $state(false);

  async function fetchGameSteam() {
    if (fetchingGame) return;
    fetchingGame = true;
    try {
      const parsed = appid.trim() ? Number(appid.trim()) : undefined;
      if (parsed !== undefined && (!Number.isInteger(parsed) || parsed <= 0)) {
        toast('Steam AppID 必须是正整数');
        return;
      }
      const r = await api.post<{ appid: number; brief: string }>(
        `/api/games/${encodeURIComponent(gameId)}/brief/fetch-steam`,
        parsed ? { appid: parsed } : {},
      );
      gameBrief = r.brief;
      appid = String(r.appid);
      toast('已从 Steam 商店拉取游戏官方简介');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      fetchingGame = false;
    }
  }

  async function fetchModSteam() {
    if (fetchingMod) return;
    fetchingMod = true;
    try {
      const parsed = wid.trim() ? Number(wid.trim()) : undefined;
      if (parsed !== undefined && (!Number.isInteger(parsed) || parsed <= 0)) {
        toast('工坊 ID 必须是正整数');
        return;
      }
      const r = await api.post<{ workshop_id: number; brief: string }>(
        `/api/mods/${modId}/brief/fetch-steam`,
        parsed ? { workshop_id: parsed } : {},
      );
      brief = r.brief;
      wid = String(r.workshop_id);
      toast('已从 Steam 创意工坊拉取 Mod 简介');
    } catch (e) {
      toast((e as Error).message);
    } finally {
      fetchingMod = false;
    }
  }

  async function fetchBoth() {
    await Promise.all([
      appid.trim() ? fetchGameSteam() : Promise.resolve(),
      wid.trim() ? fetchModSteam() : Promise.resolve(),
    ]);
  }

  async function save() {
    if (saving) return;
    saving = true;
    try {
      const [g, m] = await Promise.all([
        api.put<{ brief: string }>(`/api/games/${encodeURIComponent(gameId)}/brief`, { brief: gameBrief }),
        api.put<{ brief: string }>(`/api/mods/${modId}/brief`, { brief }),
      ]);
      onSaved(!!(g.brief.trim() || m.brief.trim()));
      toast('已保存游戏官方背景与 Mod 背景设定');
      onClose();
    } catch (e) {
      toast((e as Error).message);
    } finally {
      saving = false;
    }
  }
</script>

<div class="help-wrap" role="presentation" onclick={onClose}>
  <div class="help brief-dlg" role="dialog" aria-label={t('editor.briefTitle')} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:10px;gap:8px">
      <b class="grow">{t('editor.briefTitle')}<span class="q" title={tr('游戏官方背景（同游戏所有 Mod 共享）与当前 Mod 背景会自动注入批量大模型翻译、单条 AI 助手、AI 批量巡检与 Prompt 预览', 'Game & Mod briefs are auto-injected into batch LLM translation, AI assistant, QA review, and Prompt preview')}>?</span></b>
      {#if appid.trim() || wid.trim()}
        <button class="btn sm" disabled={fetchingGame || fetchingMod} onclick={fetchBoth}>{fetchingGame || fetchingMod ? t('editor.briefFetching') : t('editor.briefFetchBoth')}</button>
      {/if}
      <button class="link" onclick={onClose}>{t('common.close')}</button>
    </div>

    <div class="sec">
      <div class="row small" style="gap:6px;margin-bottom:6px">
        <b>{t('editor.briefGame', { game: gameId })}</b>
        <span class="grow"></span>
        <input class="input" style="width:120px" bind:value={appid} placeholder="Steam AppID" />
        <button class="btn sm" disabled={fetchingGame} onclick={fetchGameSteam}>{fetchingGame ? t('editor.briefFetching') : t('editor.briefFetchGame')}</button>
      </div>
      <textarea
        class="input brief-ta"
        bind:value={gameBrief}
        placeholder={t('editor.briefGamePlaceholder')}
      ></textarea>
      {#if defaultGameBrief.trim()}
        <div class="builtin-box">
          <div class="muted small" style="margin-bottom:4px">{t('editor.briefDefaultLabel')}</div>
          <div class="builtin-txt">{defaultGameBrief}</div>
        </div>
      {/if}
    </div>

    <div class="sec" style="margin-top:10px">
      <div class="row small" style="gap:6px;margin-bottom:6px">
        <b>{t('editor.briefMod', { mod: modName })}</b>
        <span class="grow"></span>
        <input class="input" style="width:140px" bind:value={wid} placeholder="Workshop ID" />
        <button class="btn sm" disabled={fetchingMod} onclick={fetchModSteam}>{fetchingMod ? t('editor.briefFetching') : t('editor.briefFetchMod')}</button>
      </div>
      <textarea
        class="input brief-ta"
        bind:value={brief}
        placeholder={t('editor.briefModPlaceholder')}
      ></textarea>
    </div>

    <div class="row" style="justify-content:flex-end;gap:8px;margin-top:10px">
      <button class="btn sm" onclick={onClose}>{t('common.cancel')}</button>
      <button class="btn sm pri" disabled={saving} onclick={save}>{saving ? t('common.saving') : t('common.save')}</button>
    </div>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .brief-dlg { width: min(680px, 92vw); max-height: 88vh; overflow: auto; display: flex; flex-direction: column; }
  .sec { padding: 8px 10px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg); }
  .brief-ta { width: 100%; min-height: 92px; resize: vertical; font-size: 13px; line-height: 1.5; }
  .builtin-box { margin-top: 6px; padding: 6px 8px; border-radius: 6px; border: 1px dashed var(--border); background: var(--panel); }
  .builtin-txt { font-size: 12px; line-height: 1.45; color: var(--muted); white-space: pre-wrap; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
