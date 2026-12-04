<script lang="ts">
  import { api } from '../api';
  import { toast } from '../app.svelte';

  let {
    modId,
    modName,
    gameId,
    initialGameBrief = '',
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
    initialSteamAppId?: number | null;
    initialBrief?: string;
    initialWorkshopId?: number | null;
    onSaved: (hasAny: boolean) => void;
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
  <div class="help brief-dlg" role="dialog" aria-label="游戏与 Mod 背景设定" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <div class="row" style="margin-bottom:10px;gap:8px">
      <b class="grow">背景与风格设定<span class="q" title="游戏官方背景（同游戏所有 Mod 共享）与当前 Mod 背景会自动注入批量大模型翻译、单条 AI 助手、AI 批量巡检与 Prompt 预览">?</span></b>
      {#if appid.trim() || wid.trim()}
        <button class="btn sm" disabled={fetchingGame || fetchingMod} onclick={fetchBoth}>{fetchingGame || fetchingMod ? '拉取中…' : '一键拉取官方 + 工坊'}</button>
      {/if}
      <button class="link" onclick={onClose}>关闭</button>
    </div>

    <div class="sec">
      <div class="row small" style="gap:6px;margin-bottom:6px">
        <b>游戏官方背景 · {gameId}</b>
        <span class="grow"></span>
        <input class="input" style="width:120px" bind:value={appid} placeholder="Steam AppID" />
        <button class="btn sm" disabled={fetchingGame} onclick={fetchGameSteam}>{fetchingGame ? '拉取中…' : '拉取官方简介'}</button>
      </div>
      <textarea
        class="input brief-ta"
        bind:value={gameBrief}
        placeholder="游戏官方简介 / 翻译风格"
      ></textarea>
    </div>

    <div class="sec" style="margin-top:10px">
      <div class="row small" style="gap:6px;margin-bottom:6px">
        <b>当前 Mod 背景 · {modName}</b>
        <span class="grow"></span>
        <input class="input" style="width:140px" bind:value={wid} placeholder="创意工坊 ID" />
        <button class="btn sm" disabled={fetchingMod} onclick={fetchModSteam}>{fetchingMod ? '拉取中…' : '拉取工坊简介'}</button>
      </div>
      <textarea
        class="input brief-ta"
        bind:value={brief}
        placeholder="Mod 简介 / 用词风格"
      ></textarea>
    </div>

    <div class="row" style="justify-content:flex-end;gap:8px;margin-top:10px">
      <button class="btn sm" onclick={onClose}>取消</button>
      <button class="btn sm pri" disabled={saving} onclick={save}>{saving ? '保存中…' : '保存'}</button>
    </div>
  </div>
</div>

<style>
  .help-wrap { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.25); display: grid; place-items: center; z-index: 20; }
  .help { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; box-shadow: 0 10px 40px rgba(0, 0, 0, 0.3); }
  .brief-dlg { width: min(680px, 92vw); max-height: 88vh; overflow: auto; display: flex; flex-direction: column; }
  .sec { padding: 8px 10px; border: 1px solid var(--border); border-radius: 8px; background: var(--bg); }
  .brief-ta { width: 100%; min-height: 92px; resize: vertical; font-size: 13px; line-height: 1.5; }
  .link { background: none; border: 0; padding: 0; color: var(--muted); cursor: pointer; font-size: 12px; text-decoration: underline; }
  .link:hover { color: var(--accent); }
</style>
