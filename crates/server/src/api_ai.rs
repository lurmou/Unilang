//! AI 辅助、Prompt 预览、划词即译、语料库反查与同实体关联上下文构建。

use std::path::Path;

use axum::Json;
use axum::extract::{Path as AxPath, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use unilang_store::{RelatedUnit, Store, UnitFilter, UnitView};

use crate::api::{ApiError, R, S, db, db_read, error_json_for, not_found};

/// 查询并排序一条词条的同实体关联条目（由具体游戏适配器显式声明规则，未声明的游戏返回空）。
pub(crate) fn related_for_unit(
    s: &Store,
    mod_id: i64,
    game_id: &str,
    unit_id: i64,
    key: &str,
) -> Result<Vec<(RelatedUnit, unilang_games::EntityRef)>, ApiError> {
    let candidates = unilang_games::related_keys(game_id, key);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let me = unilang_games::entity_ref(game_id, key);
    let mut rows: Vec<_> = s
        .find_units_by_keys(mod_id, unit_id, &candidates)?
        .into_iter()
        .filter_map(|u| {
            let er = unilang_games::entity_ref(game_id, &u.key)?;
            Some((u, er))
        })
        .collect();
    rows.sort_by_key(|(_, er)| {
        use unilang_games::EntityRole::*;
        match (me.as_ref().map(|m| m.role), er.role) {
            (Some(Name), Description) => 0,
            (Some(Name), Detail) => 1,
            (Some(Description), Name) => 0,
            (Some(Description), Detail) => 1,
            (Some(Detail), Name) => 0,
            (Some(Detail), Description) => 1,
            _ => 2,
        }
    });
    Ok(rows)
}

/// 统一的单条 AI 上下文（供 `unit_prompt` 与 `unit_assist` 共用，避免重复查库与拼装逻辑）。
struct UnitAiContext {
    view: UnitView,
    game_id: String,
    game_brief: Option<String>,
    mod_name: String,
    mod_brief: Option<String>,
    source_lang: String,
    target_lang: String,
    terms: Vec<(String, String)>,
    examples: Vec<(String, String)>,
    related_snippets: Vec<String>,
}

fn build_unit_ai_context(
    s: &Store,
    unit_id: i64,
    max_terms: usize,
    with_tm: bool,
) -> Result<UnitAiContext, ApiError> {
    let (mod_id, _lang, view) = s.unit_view(unit_id)?.ok_or_else(|| not_found("条目"))?;
    let m = s.get_mod(mod_id)?.ok_or_else(|| not_found("mod"))?;
    let r = s
        .resources(mod_id)?
        .into_iter()
        .find(|r| r.id == view.resource_id)
        .ok_or_else(|| not_found("资源"))?;
    let langs = unilang_ops::terms::Langs::new(&r.source_lang, &r.target_lang);
    let matcher = unilang_ops::terms::matcher(s, &m.game_id, Some(mod_id), &langs)?;
    let mut seen = std::collections::HashSet::new();
    let mut terms = Vec::new();
    for t in matcher.relevant(&view.source) {
        if terms.len() < max_terms && seen.insert(t.source.to_lowercase()) {
            terms.push((t.source.clone(), t.target.clone()));
        }
    }
    let mut examples = Vec::new();
    if with_tm {
        let q = unilang_ops::tm::Query {
            source: &view.source,
            source_lang: &r.source_lang,
            target_lang: &r.target_lang,
            game_id: &m.game_id,
            key: None,
        };
        if let Some(best) = unilang_ops::tm::lookup(s, q, 75, 1)?.into_iter().next()
            && best.score < 100
        {
            examples.push((best.hit.source, best.hit.target));
        }
    }
    let related_snippets: Vec<String> =
        related_for_unit(s, mod_id, &m.game_id, unit_id, &view.key)?
            .into_iter()
            .take(2)
            .map(|(u, er)| {
                unilang_ops::translate::format_related_snippet(
                    er.label,
                    &u.source,
                    u.text.as_deref(),
                )
            })
            .collect();
    let game_brief = s.game_brief(&m.game_id)?;
    let mod_brief = s.mod_brief(mod_id)?;
    Ok(UnitAiContext {
        view,
        game_id: m.game_id,
        game_brief,
        mod_name: m.name,
        mod_brief,
        source_lang: r.source_lang,
        target_lang: r.target_lang,
        terms,
        examples,
        related_snippets,
    })
}

fn pick_llm_engine(
    engines_path: &Path,
    want_engine: Option<&str>,
) -> Option<unilang_mt::EngineConfig> {
    let cfg = unilang_ops::env::load_engines_or_empty(engines_path).unwrap_or_default();
    want_engine
        .and_then(|eid| cfg.get(eid))
        .filter(|e| e.kind == unilang_mt::config::Kind::Openai)
        .or_else(|| {
            cfg.engines
                .iter()
                .find(|e| e.enabled && e.kind == unilang_mt::config::Kind::Openai)
        })
        .cloned()
}

/// 粗略估算中英混合文本的 Token 数（中文约 1 字 1.5 token，英文约 4 字符 1 token）。
fn estimate_tokens(s: &str) -> usize {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in s.chars() {
        if ch as u32 >= 0x2E80 {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    ((cjk * 3).div_ceil(2) + other.div_ceil(4)).max(1)
}

#[derive(Deserialize, Default)]
pub(crate) struct PromptQuery {
    engine: Option<String>,
}

/// 实时预览单条词条发送给大模型的完整 Prompt（含术语、TM 参考、同实体关联、遮罩结果与估算 Token）。
pub(crate) async fn unit_prompt(
    State(st): S,
    AxPath(id): AxPath<i64>,
    Query(pq): Query<PromptQuery>,
) -> R<Value> {
    let engines_path = st.engines_path.clone();
    let want_engine = pq.engine;
    let v = db_read(&st, move |s, app| {
        let uctx = build_unit_ai_context(s, id, 40, true)?;
        let profile = app.reg.get(&uctx.game_id).map_err(anyhow::Error::from)?;
        let masker = unilang_mt::Masker::new(profile.placeholders.clone());
        let masked = masker.mask(&uctx.view.source, unilang_mt::MaskStyle::Brackets);
        let picked = pick_llm_engine(&engines_path, want_engine.as_deref());

        let ctx = unilang_mt::llm::Context {
            game: Some(uctx.game_id),
            game_brief: uctx.game_brief.or_else(|| profile.llm_brief.clone()),
            mod_name: Some(uctx.mod_name),
            mod_brief: uctx.mod_brief,
            terms: uctx.terms,
            examples: uctx.examples,
            ..Default::default()
        };
        let related_count = uctx.related_snippets.len();
        let item = unilang_mt::llm::Item {
            id: "0".into(),
            source: masked.text,
            candidates: uctx.view.text.clone().into_iter().collect(),
            problem: None,
            key: Some(uctx.view.key.clone()),
            nearby: Vec::new(),
            related: uctx.related_snippets,
        };
        let sl = unilang_core::lang::canonical(&uctx.source_lang);
        let tl = unilang_core::lang::canonical(&uctx.target_lang);
        let sys = unilang_mt::llm::OpenAiCompat::default_system_prompt(
            &sl,
            &tl,
            &ctx,
            picked.as_ref().and_then(|e| e.system_prompt.as_deref()),
        );
        let user = serde_json::to_string_pretty(
            &unilang_mt::llm::OpenAiCompat::build_user_payload(&[item], &ctx),
        )
        .unwrap_or_else(|_| "{}".into());
        let est_tokens = estimate_tokens(&sys) + estimate_tokens(&user);
        Ok(json!({
            "engine_id": picked.as_ref().map(|e| e.id.as_str()),
            "model": picked.as_ref().and_then(|e| e.model.as_deref()),
            "thinking": picked.as_ref().and_then(|e| e.thinking.as_deref()),
            "system_prompt": sys,
            "user_message": user,
            "terms_count": ctx.terms.len(),
            "examples_count": ctx.examples.len(),
            "related_count": related_count,
            "placeholders_count": masked.spans.len(),
            "est_tokens": est_tokens,
        }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(crate) struct QuickTranslateBody {
    text: String,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    provider: String,
}

pub(crate) async fn quick_translate(Json(b): Json<QuickTranslateBody>) -> R<Value> {
    let res = unilang_mt::quick::translate(&b.text, &b.from, &b.to, &b.provider)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!(res)))
}

#[derive(Deserialize)]
pub(crate) struct ConcordanceQuery {
    q: String,
    mod_id: Option<i64>,
    limit: Option<usize>,
}

pub(crate) async fn concordance_search(
    State(st): S,
    Query(q): Query<ConcordanceQuery>,
) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let hits = s.search_concordance(&q.q, q.mod_id, q.limit.unwrap_or(30))?;
        let items: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                json!({
                    "source": h.source,
                    "target": h.target,
                    "origin": h.origin,
                    "mod_id": h.mod_id,
                    "mod_name": h.mod_name,
                    "key": h.key,
                    "state": h.state,
                })
            })
            .collect();
        Ok(json!({ "items": items }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(crate) struct AssistBody {
    mode: String,
    #[serde(default)]
    draft: String,
    engine_id: Option<String>,
    #[serde(default)]
    instruction: String,
}

pub(crate) async fn unit_assist(
    State(st): S,
    AxPath(id): AxPath<i64>,
    Json(b): Json<AssistBody>,
) -> R<Value> {
    let engines_path = st.engines_path.clone();
    let want_engine = b.engine_id.clone();
    let prep = db_read(&st, move |s, app| {
        let uctx = build_unit_ai_context(s, id, 20, false)?;
        let picked = pick_llm_engine(&engines_path, want_engine.as_deref()).ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "还没有可用的大模型引擎，请先在「引擎」页配置并启用一个 OpenAI 兼容模型".into(),
            )
        })?;
        let sl = unilang_core::lang::canonical(&uctx.source_lang);
        let tl = unilang_core::lang::canonical(&uctx.target_lang);
        let default_game_brief = app
            .reg
            .get(&uctx.game_id)
            .ok()
            .and_then(|p| p.llm_brief.clone());
        let ctx = unilang_mt::llm::Context {
            game: Some(uctx.game_id),
            game_brief: uctx.game_brief.or(default_game_brief),
            mod_name: Some(uctx.mod_name),
            mod_brief: uctx.mod_brief,
            terms: uctx.terms,
            examples: Vec::new(),
            ..Default::default()
        };
        Ok((picked, uctx.view.source, sl, tl, ctx, uctx.related_snippets))
    })
    .await?;

    let (picked, source, sl, tl, ctx, related_snippets) = prep;
    let engine_id = picked.id.clone();
    let model_name = picked.model.clone().unwrap_or_default();
    let is_local = picked
        .base_url
        .as_deref()
        .is_some_and(unilang_mt::llm::is_local_base_url);
    let llm = picked
        .build_llm()
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
    let (res, usage) = llm
        .assist(
            &b.mode,
            &source,
            &b.draft,
            &sl,
            &tl,
            &ctx,
            &related_snippets,
            Some(&b.instruction),
        )
        .await
        .map_err(|e| {
            let info = error_json_for(&e, is_local);
            ApiError(
                StatusCode::BAD_GATEWAY,
                format!(
                    "{}：{}",
                    info["label"].as_str().unwrap_or("调用失败"),
                    info["advice"].as_str().unwrap_or(&e.to_string())
                ),
            )
        })?;
    if usage.prompt > 0 || usage.completion > 0 {
        let eid = engine_id.clone();
        let month = unilang_mt::engines::utc_month_now();
        let _ = db(&st, move |s, _| {
            s.add_tokens(&eid, &month, usage.prompt, usage.completion)?;
            Ok(())
        })
        .await;
    }
    Ok(Json(json!({
        "engine_id": engine_id,
        "model": model_name,
        "explanation": res.explanation,
        "suggestions": res.suggestions,
        "prompt_tokens": usage.prompt,
        "completion_tokens": usage.completion,
    })))
}

#[derive(Deserialize, Default)]
pub(crate) struct AiExtractBody {
    engine_id: Option<String>,
}

pub(crate) async fn mod_terms_ai_extract(
    State(st): S,
    AxPath(id): AxPath<i64>,
    body: Option<Json<AiExtractBody>>,
) -> R<Value> {
    let want_engine = body.and_then(|Json(b)| b.engine_id);
    let engines_path = st.engines_path.clone();
    let prep = db_read(&st, move |s, _| {
        let m = s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let res = s.resources(id)?;
        let (sl, tl) = res
            .first()
            .map(|r| {
                (
                    unilang_core::lang::canonical(&r.source_lang),
                    unilang_core::lang::canonical(&r.target_lang),
                )
            })
            .unwrap_or_else(|| ("en".into(), "zh-Hans".into()));
        let page = s.browse_units(
            id,
            &UnitFilter {
                limit: 300,
                ..Default::default()
            },
        )?;
        let mut seen = std::collections::HashSet::new();
        let mut samples = Vec::new();
        for u in page.items {
            let s = u.source.trim();
            if s.len() >= 4 && seen.insert(s.to_owned()) {
                samples.push(s.to_owned());
                if samples.len() >= 60 {
                    break;
                }
            }
        }
        if samples.is_empty() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "这个 mod 里没有可供抽词的原文条目".into(),
            ));
        }
        let picked = pick_llm_engine(&engines_path, want_engine.as_deref()).ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "还没有可用的大模型引擎，请先在「引擎」页配置并启用一个 OpenAI 兼容模型".into(),
            )
        })?;
        let l = unilang_ops::terms::Langs::new(&sl, &tl);
        let existing: std::collections::HashSet<String> =
            unilang_ops::terms::list(s, &unilang_ops::terms::Scope::Mod(id), &l)?
                .into_iter()
                .chain(unilang_ops::terms::list(
                    s,
                    &unilang_ops::terms::Scope::Game(m.game_id.clone()),
                    &l,
                )?)
                .map(|r| r.term.source.to_lowercase())
                .collect();
        Ok((picked, m.game_id, m.name, sl, tl, samples, existing))
    })
    .await?;

    let (picked, game_id, mod_name, sl, tl, samples, existing) = prep;
    let engine_id = picked.id.clone();
    let model_name = picked.model.clone().unwrap_or_default();
    let is_local = picked
        .base_url
        .as_deref()
        .is_some_and(unilang_mt::llm::is_local_base_url);
    let llm = picked
        .build_llm()
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
    let (terms, usage) = llm
        .extract_terms(&samples, &sl, &tl, Some(&game_id), Some(&mod_name))
        .await
        .map_err(|e| {
            let info = error_json_for(&e, is_local);
            ApiError(
                StatusCode::BAD_GATEWAY,
                format!(
                    "{}：{}",
                    info["label"].as_str().unwrap_or("抽词失败"),
                    info["advice"].as_str().unwrap_or(&e.to_string())
                ),
            )
        })?;
    if usage.prompt > 0 || usage.completion > 0 {
        let eid = engine_id.clone();
        let month = unilang_mt::engines::utc_month_now();
        let _ = db(&st, move |s, _| {
            s.add_tokens(&eid, &month, usage.prompt, usage.completion)?;
            Ok(())
        })
        .await;
    }
    let filtered: Vec<_> = terms
        .into_iter()
        .filter(|t| !existing.contains(&t.source.to_lowercase()))
        .collect();
    Ok(Json(json!({
        "engine_id": engine_id,
        "model": model_name,
        "terms": filtered,
        "prompt_tokens": usage.prompt,
        "completion_tokens": usage.completion,
    })))
}

#[derive(Deserialize)]
pub(crate) struct ModBriefBody {
    brief: String,
}

pub(crate) async fn mod_brief_get(State(st): S, AxPath(id): AxPath<i64>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let m = s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let brief = s.mod_brief(id)?.unwrap_or_default();
        let game_brief = s.game_brief(&m.game_id)?.unwrap_or_default();
        let default_game_brief = app
            .reg
            .get(&m.game_id)
            .ok()
            .and_then(|p| p.llm_brief.clone())
            .unwrap_or_default();
        let workshop_id = s.mod_source(id)?.and_then(|ms| ms.workshop_id);
        let steam_appid = app.reg.get(&m.game_id).ok().and_then(|p| p.steam_appid);
        Ok(json!({
            "brief": brief,
            "workshop_id": workshop_id,
            "game_id": m.game_id,
            "game_brief": game_brief,
            "default_game_brief": default_game_brief,
            "steam_appid": steam_appid,
        }))
    })
    .await?;
    Ok(Json(v))
}

pub(crate) async fn mod_brief_put(
    State(st): S,
    AxPath(id): AxPath<i64>,
    Json(b): Json<ModBriefBody>,
) -> R<Value> {
    let trimmed = b.brief.trim().to_owned();
    let save_text = trimmed.clone();
    db(&st, move |s, _| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        s.set_mod_brief(id, &save_text)?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true, "brief": trimmed })))
}

#[derive(Deserialize, Default)]
pub(crate) struct FetchSteamBriefBody {
    workshop_id: Option<u64>,
}

pub(crate) async fn mod_brief_fetch_steam(
    State(st): S,
    AxPath(id): AxPath<i64>,
    body: Option<Json<FetchSteamBriefBody>>,
) -> R<Value> {
    let want_wid = body.and_then(|Json(b)| b.workshop_id);
    let wid = db_read(&st, move |s, _| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let found = want_wid.or_else(|| {
            s.mod_source(id)
                .ok()
                .flatten()
                .and_then(|ms| ms.workshop_id)
        });
        found.ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "这个 mod 没有关联 Steam 创意工坊 ID，请手动输入工坊 ID 或直接编写背景说明".into(),
            )
        })
    })
    .await?;
    let list =
        unilang_sync::webapi::published_file_details(unilang_sync::webapi::DEFAULT_BASE, &[wid])
            .await
            .map_err(|e| {
                ApiError(
                    StatusCode::BAD_GATEWAY,
                    format!("拉取 Steam 工坊简介失败：{e}"),
                )
            })?;
    let item = list
        .into_iter()
        .find(|d| d.id == wid && d.found)
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                format!("Steam 创意工坊条目 #{wid} 不存在或未公开"),
            )
        })?;
    let title = item.title.unwrap_or_default();
    let desc = item
        .description
        .as_deref()
        .map(|d| unilang_sync::webapi::strip_bbcode(d, 400))
        .unwrap_or_default();
    let brief = if title.is_empty() {
        desc
    } else if desc.is_empty() {
        title
    } else {
        format!("{title}：{desc}")
    };
    Ok(Json(json!({ "workshop_id": wid, "brief": brief })))
}

pub(crate) async fn game_brief_put(
    State(st): S,
    AxPath(game_id): AxPath<String>,
    Json(b): Json<ModBriefBody>,
) -> R<Value> {
    let trimmed = b.brief.trim().to_owned();
    let save_text = trimmed.clone();
    db(&st, move |s, _| {
        s.set_game_brief(&game_id, &save_text)?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true, "brief": trimmed })))
}

#[derive(Deserialize, Default)]
pub(crate) struct FetchSteamGameBody {
    appid: Option<u32>,
}

pub(crate) async fn game_brief_fetch_steam(
    State(st): S,
    AxPath(game_id): AxPath<String>,
    body: Option<Json<FetchSteamGameBody>>,
) -> R<Value> {
    let want_app = body.and_then(|Json(b)| b.appid);
    let appid = want_app
        .or_else(|| st.reg.get(&game_id).ok().and_then(|p| p.steam_appid))
        .ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!(
                    "游戏 `{game_id}` 没有配置 Steam AppID，请手动输入 AppID 或直接编写游戏背景"
                ),
            )
        })?;
    let brief =
        unilang_sync::webapi::store_app_brief(unilang_sync::webapi::DEFAULT_STORE_BASE, appid)
            .await
            .map_err(|e| {
                ApiError(
                    StatusCode::BAD_GATEWAY,
                    format!("拉取 Steam 商店官方简介失败：{e}"),
                )
            })?;
    Ok(Json(json!({ "appid": appid, "brief": brief })))
}

/// 零 Token 纯本地统计 Mod 中高频重复出现的原文短语（用于提前统一术语，排除已入库术语）。
pub(crate) async fn mod_terms_frequent(State(st): S, AxPath(id): AxPath<i64>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let m = s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let res = s.resources(id)?;
        let (sl, tl) = res
            .first()
            .map(|r| {
                (
                    unilang_core::lang::canonical(&r.source_lang),
                    unilang_core::lang::canonical(&r.target_lang),
                )
            })
            .unwrap_or_else(|| ("en".into(), "zh-Hans".into()));
        let l = unilang_ops::terms::Langs::new(&sl, &tl);
        let existing: std::collections::HashSet<String> =
            unilang_ops::terms::list(s, &unilang_ops::terms::Scope::Mod(id), &l)?
                .into_iter()
                .chain(unilang_ops::terms::list(
                    s,
                    &unilang_ops::terms::Scope::Game(m.game_id.clone()),
                    &l,
                )?)
                .map(|r| r.term.source.to_lowercase())
                .collect();

        let page = s.browse_units(
            id,
            &UnitFilter {
                limit: 0,
                ..Default::default()
            },
        )?;
        let mut counts: std::collections::HashMap<String, (String, usize, Option<String>)> =
            std::collections::HashMap::new();
        for u in page.items {
            let trimmed = u.source.trim();
            let len = trimmed.chars().count();
            if !(2..=80).contains(&len) || trimmed.contains('\n') {
                continue;
            }
            if !trimmed.chars().any(|c| c.is_alphabetic()) {
                continue;
            }
            let low = trimmed.to_lowercase();
            if existing.contains(&low) {
                continue;
            }
            let entry = counts
                .entry(low)
                .or_insert_with(|| (trimmed.to_owned(), 0, None));
            entry.1 += 1;
            if entry.2.is_none()
                && let Some(t) = u.text.as_deref().map(str::trim).filter(|t| !t.is_empty())
            {
                entry.2 = Some(t.to_owned());
            }
        }
        let mut list: Vec<_> = counts.into_values().filter(|(_, c, _)| *c >= 2).collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.len().cmp(&b.0.len())));
        list.truncate(50);
        let terms: Vec<Value> = list
            .into_iter()
            .map(|(source, count, target)| {
                json!({
                    "source": source,
                    "target": target.unwrap_or_default(),
                    "count": count,
                    "note": format!("重复出现 {count} 次"),
                })
            })
            .collect();
        Ok(json!({ "terms": terms }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub(crate) struct DetectFolderBody {
    path: String,
}

/// 拖入文件夹后自动识别所属游戏配置与可翻译文件数。
pub(crate) async fn detect_mod_folder(State(st): S, Json(b): Json<DetectFolderBody>) -> R<Value> {
    let raw = b.path.trim().trim_matches('"').to_owned();
    let reg = st.reg.clone();
    let v = tokio::task::spawn_blocking(move || {
        let p = std::path::PathBuf::from(&raw);
        if !p.is_dir() {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("不是有效的文件夹：{raw}"),
            ));
        }
        let mut best: Option<(String, String, usize)> = None;
        for prof in reg.all() {
            if let Ok(found) = prof.discover(&p)
                && !found.is_empty()
            {
                let n = found.len();
                if best.as_ref().is_none_or(|b| n > b.2) {
                    best = Some((prof.id.clone(), prof.name.clone(), n));
                }
            }
        }
        let (game_id, game_name, files) = best.ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!("未能从该文件夹识别出可翻译的 Mod 文本：{raw}"),
            )
        })?;
        Ok(json!({
            "path": raw,
            "game_id": game_id,
            "game_name": game_name,
            "files": files,
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(v))
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub(crate) struct QaRescanBody {
    #[serde(default)]
    mod_id: Option<i64>,
    #[serde(default)]
    game_id: Option<String>,
    #[serde(default)]
    target_lang: Option<String>,
    #[serde(default)]
    include_term_missing: bool,
    #[serde(default = "default_true")]
    purge_tm: bool,
}

fn placeholders_broken(masker: &unilang_mt::Masker, source: &str, target: &str) -> bool {
    let masked = masker.mask(source, unilang_mt::MaskStyle::Brackets);
    if masked.spans.is_empty() {
        return false;
    }
    let mut need: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for sp in &masked.spans {
        *need.entry(sp.as_str()).or_insert(0) += 1;
    }
    for (raw, cnt) in need {
        if target.matches(raw).count() != cnt {
            return true;
        }
    }
    false
}

/// `POST /api/qa/rescan`: 零 Token 存量体检 + TM 排毒。
/// 按 Mod 分片短锁扫描，跳过 `locked` / `reviewed` / `final`，默认仅对近零误报硬伤
/// （`TermForbidden`、占位符损坏、整句未译/异常复读）标 `doubt = true`。
pub(crate) async fn qa_rescan(State(st): S, Json(req): Json<QaRescanBody>) -> R<Value> {
    let st_bg = st.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let filter_game = req
            .game_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let filter_lang = req
            .target_lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(unilang_core::lang::canonical);

        let target_mods: Vec<(i64, String, String)> = {
            let store = st_bg
                .db
                .lock()
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;
            if let Some(mid) = req.mod_id {
                let m = store
                    .get_mod(mid)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                    .ok_or_else(|| not_found("mod"))?;
                vec![(m.id, m.name, m.game_id)]
            } else {
                store
                    .mods()
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                    .into_iter()
                    .filter(|m| {
                        filter_game
                            .as_deref()
                            .is_none_or(|g| m.game_id.eq_ignore_ascii_case(g))
                    })
                    .map(|m| (m.id, m.name, m.game_id))
                    .collect()
            }
        };

        let mut scanned_units = 0usize;
        let mut flagged_units = 0usize;
        let mut by_mod: Vec<Value> = Vec::new();
        let mut game_langs: std::collections::BTreeSet<(String, String)> =
            std::collections::BTreeSet::new();

        for (mid, mname, game_id) in &target_mods {
            let extra_patterns = st_bg
                .settings
                .lock()
                .map(|s| s.protect_patterns.clone())
                .unwrap_or_default();
            let base_patterns = st_bg
                .reg
                .get(game_id)
                .map(|p| p.placeholders.as_slice())
                .unwrap_or(&[]);
            let masker = unilang_mt::Masker::with_extra(base_patterns, &extra_patterns);

            // 短锁 1：读该 Mod 的资源、条目与缓存术语匹配器。
            let res_batches = {
                let store = st_bg.db.lock().map_err(|_| {
                    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
                })?;
                let resources = store
                    .resources(*mid)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let mut batches = Vec::new();
                for r in resources {
                    let tl = unilang_core::lang::canonical(&r.target_lang);
                    if filter_lang.as_deref().is_some_and(|want| want != tl) {
                        continue;
                    }
                    let langs = unilang_ops::terms::Langs::new(&r.source_lang, &r.target_lang);
                    let matcher = unilang_ops::terms::matcher(&store, game_id, Some(*mid), &langs)
                        .unwrap_or_else(|_| {
                            std::sync::Arc::new(unilang_termbase::Matcher::new(Vec::new()))
                        });
                    let units = store
                        .units_with_translation(r.id, &r.target_lang)
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    batches.push((r.target_lang, tl, matcher, units));
                }
                batches
            };

            // 放锁后纯内存执行规则检查。
            let mut mod_flagged = 0usize;
            let mut to_mark: Vec<(String, Vec<i64>)> = Vec::new();
            for (raw_lang, canon_lang, matcher, units) in res_batches {
                game_langs.insert((game_id.to_ascii_lowercase(), canon_lang.clone()));
                let mut ids = Vec::new();
                for u in units {
                    let Some(tr) = u.tr else { continue };
                    if tr.status.locked
                        || matches!(
                            tr.status.state,
                            unilang_core::State::Reviewed | unilang_core::State::Final
                        )
                    {
                        continue;
                    }
                    let Some(txt) = tr.text.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    scanned_units += 1;

                    let bad_ph = placeholders_broken(&masker, &u.source, txt);
                    let term_hits = unilang_termbase::check(&matcher, &u.source, txt);
                    let bad_term = term_hits.iter().any(|v| match v {
                        unilang_termbase::Violation::Forbidden { .. } => true,
                        unilang_termbase::Violation::Missing { .. } => req.include_term_missing,
                    });
                    let bad_qa =
                        crate::ecosystem::qa_check_translation(&u.source, txt, &canon_lang)
                            .is_some();

                    if bad_ph || bad_term || bad_qa {
                        ids.push(u.unit_id);
                    }
                }
                if !ids.is_empty() {
                    mod_flagged += ids.len();
                    to_mark.push((raw_lang, ids));
                }
            }

            // 短锁 2：仅将命中的条目批量标 doubt = 1。
            if !to_mark.is_empty() {
                let mut store = st_bg.db.lock().map_err(|_| {
                    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
                })?;
                let _ = store.with_tx(|s| -> anyhow::Result<()> {
                    for (lang, ids) in &to_mark {
                        let _ = s.batch_mark_doubt(ids, lang)?;
                    }
                    Ok(())
                });
                flagged_units += mod_flagged;
                by_mod.push(json!({
                    "modId": mid,
                    "modName": mname,
                    "flagged": mod_flagged,
                }));
            }
        }

        if game_langs.is_empty()
            && let Some(g) = filter_game.clone()
        {
            let tl = filter_lang.unwrap_or_else(|| "zh-Hans".into());
            game_langs.insert((g, tl));
        }

        let mut tm_purged = 0usize;
        if req.purge_tm {
            let extra_patterns = st_bg
                .settings
                .lock()
                .map(|s| s.protect_patterns.clone())
                .unwrap_or_default();
            for (gid, tl) in game_langs {
                let base_patterns = st_bg
                    .reg
                    .get(&gid)
                    .map(|p| p.placeholders.as_slice())
                    .unwrap_or(&[]);
                let masker = unilang_mt::Masker::with_extra(base_patterns, &extra_patterns);
                let (tm_rows, matcher) = {
                    let store = st_bg.db.lock().map_err(|_| {
                        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
                    })?;
                    let rows = store
                        .tm_non_final_by_game_lang(&gid, &tl)
                        .unwrap_or_default();
                    let langs = unilang_ops::terms::Langs::new("en", &tl);
                    let matcher = unilang_ops::terms::matcher(&store, &gid, None, &langs)
                        .unwrap_or_else(|_| {
                            std::sync::Arc::new(unilang_termbase::Matcher::new(Vec::new()))
                        });
                    (rows, matcher)
                };
                let poison_ids: Vec<i64> = tm_rows
                    .into_iter()
                    .filter(|row| {
                        placeholders_broken(&masker, &row.source, &row.target)
                            || unilang_termbase::check(&matcher, &row.source, &row.target)
                                .iter()
                                .any(|v| matches!(v, unilang_termbase::Violation::Forbidden { .. }))
                    })
                    .map(|row| row.id)
                    .collect();
                if !poison_ids.is_empty() {
                    let mut store = st_bg.db.lock().map_err(|_| {
                        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
                    })?;
                    let n = store
                        .with_tx(|s| s.tm_delete_by_ids(&poison_ids))
                        .unwrap_or(0);
                    tm_purged += n;
                }
            }
        }

        if flagged_units > 0 || tm_purged > 0 {
            st_bg.runner.notify_changed(req.mod_id);
        }

        Ok(json!({
            "scannedMods": target_mods.len(),
            "scannedUnits": scanned_units,
            "flaggedUnits": flagged_units,
            "tmPurged": tm_purged,
            "byMod": by_mod,
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(res))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ModTranslateBody {
    #[serde(default)]
    only_doubt: bool,
    #[serde(default)]
    only: Option<Vec<i64>>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    mt: Option<Vec<String>>,
    #[serde(default)]
    llm: Option<String>,
    #[serde(default)]
    no_llm: bool,
    #[serde(default)]
    no_mt: bool,
    #[serde(default)]
    no_terms: bool,
    #[serde(default)]
    no_examples: bool,
    #[serde(default)]
    no_neighbors: bool,
    #[serde(default)]
    no_dedup: bool,
    #[serde(default)]
    with_related: bool,
}

/// `POST /api/mods/{id}/translate`: 提交单 Mod 异步翻译任务（支持 `only_doubt: true` 仅重翻疑点）。
pub(crate) async fn mod_translate_submit(
    State(st): S,
    AxPath(id): AxPath<i64>,
    body: Option<Json<ModTranslateBody>>,
) -> R<Value> {
    let b = body.map(|Json(v)| v).unwrap_or_default();
    db_read(&st, move |s, _| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        Ok(())
    })
    .await?;
    let job = st.runner.submit(
        crate::jobs::JobKind::Translate {
            mod_id: id,
            limit: b.limit,
            mt: b.mt,
            llm: b.llm,
            no_llm: b.no_llm,
            no_mt: b.no_mt,
            only: b.only,
            no_terms: b.no_terms,
            no_examples: b.no_examples,
            no_neighbors: b.no_neighbors,
            no_dedup: b.no_dedup,
            with_related: b.with_related,
            only_doubt: b.only_doubt,
        },
        false,
    );
    Ok(Json(json!(job)))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct GameRetranslateDoubtBody {
    #[serde(default)]
    llm: Option<String>,
    #[serde(default)]
    mt: Option<Vec<String>>,
    #[serde(default)]
    no_llm: bool,
    #[serde(default)]
    no_mt: bool,
}

/// `POST /api/games/{game_id}/retranslate-doubt`: 遍历该游戏下存在未锁定 `doubt` 条目的 Mod，
/// 依次入队 `only_doubt: true` 翻译任务。
pub(crate) async fn game_retranslate_doubt(
    State(st): S,
    AxPath(game_id): AxPath<String>,
    body: Option<Json<GameRetranslateDoubtBody>>,
) -> R<Value> {
    let gid = game_id.trim().to_ascii_lowercase();
    let b = body.map(|Json(v)| v).unwrap_or_default();
    let gid_q = gid.clone();
    let mods = db_read(&st, move |s, _| Ok(s.mods_with_unlocked_doubt(&gid_q)?)).await?;
    let mut job_ids = Vec::with_capacity(mods.len());
    let mut doubt_units = 0usize;
    for (mod_id, _name, cnt) in &mods {
        doubt_units += *cnt;
        let job = st.runner.submit(
            crate::jobs::JobKind::Translate {
                mod_id: *mod_id,
                limit: None,
                mt: b.mt.clone(),
                llm: b.llm.clone(),
                no_llm: b.no_llm,
                no_mt: b.no_mt,
                only: None,
                no_terms: false,
                no_examples: false,
                no_neighbors: false,
                no_dedup: false,
                with_related: false,
                only_doubt: true,
            },
            false,
        );
        job_ids.push(job.id);
    }
    Ok(Json(json!({
        "gameId": gid,
        "queuedMods": mods.len(),
        "doubtUnits": doubt_units,
        "jobIds": job_ids,
    })))
}
