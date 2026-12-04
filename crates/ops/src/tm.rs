//! 翻译记忆用例：收录、查询、预翻译、TMX 交换。

use std::collections::HashSet;

use anyhow::{Context, Result};
use unilang_core::lang::canonical;
use unilang_core::{Event, Origin, State};
use unilang_store::{EventRec, Store, TmHit, TmNew};
use unilang_tm::{Quality, norm_hash, normalize, recall_terms, score, tmx};

const ACTOR_TM: &str = "tm";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarvestReport {
    pub scanned: usize,
    pub inserted: usize,
    pub merged: usize,
}

/// 把库里已翻译 / 已校对 / 定稿的译文收进 TM。可重复执行。
pub fn harvest(store: &mut Store, mod_id: Option<i64>) -> Result<HarvestReport> {
    let rows = store.harvestable(mod_id)?;
    store.with_tx(|s| -> Result<HarvestReport> {
        let mut rep = HarvestReport {
            scanned: rows.len(),
            ..Default::default()
        };
        for r in &rows {
            let Some(q) = Quality::from_state(r.state) else {
                continue;
            };
            let (sl, tl) = (canonical(&r.source_lang), canonical(&r.target_lang));
            let norm = normalize(&r.source);
            let inserted = s.tm_upsert(&TmNew {
                source_lang: &sl,
                target_lang: &tl,
                source: &r.source,
                norm: &norm,
                norm_hash: &norm_hash(&r.source),
                target: &r.text,
                game_id: &r.game_id,
                mod_name: Some(&r.mod_name),
                key: Some(&r.key),
                quality: q.as_str(),
                origin: "project",
            })?;
            if inserted {
                rep.inserted += 1;
            } else {
                rep.merged += 1;
            }
        }
        Ok(rep)
    })
}

/// TM 查询条件。
#[derive(Debug, Clone, Copy)]
pub struct Query<'a> {
    pub source: &'a str,
    pub source_lang: &'a str,
    pub target_lang: &'a str,
    /// 空串表示不限游戏。
    pub game_id: &'a str,
    pub key: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmMatch {
    pub score: u8,
    pub hit: TmHit,
}

/// 查询 TM：精确匹配 + 模糊召回后重新打分。`key` 与 `game_id` 都相同的精确匹配记 101 分。
pub fn lookup(store: &Store, q: Query<'_>, min_score: u8, limit: usize) -> Result<Vec<TmMatch>> {
    let Query {
        source,
        source_lang,
        target_lang,
        game_id,
        key,
    } = q;
    let (sl, tl) = (canonical(source_lang), canonical(target_lang));
    let mut out: Vec<TmMatch> = Vec::new();
    let mut seen = HashSet::new();
    for hit in store.tm_exact(&norm_hash(source), &sl, &tl, game_id)? {
        let ice = !game_id.is_empty()
            && hit.game_id == game_id
            && key.is_some()
            && hit.key.as_deref() == key;
        if seen.insert(hit.target.clone()) {
            out.push(TmMatch {
                score: if ice { 101 } else { 100 },
                hit,
            });
        }
    }
    for hit in store.tm_recall(&recall_terms(source, 8), &sl, &tl, 100)? {
        let s = score(source, &hit.source);
        if s >= min_score && seen.insert(hit.target.clone()) {
            out.push(TmMatch { score: s, hit });
        }
    }
    let rank = |q: &str| Quality::parse(q).map_or(0, |q| q as u8);
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then((b.hit.game_id == game_id).cmp(&(a.hit.game_id == game_id)))
            .then(rank(&b.hit.quality).cmp(&rank(&a.hit.quality)))
            .then(b.hit.updated_at.cmp(&a.hit.updated_at))
    });
    out.truncate(limit);
    Ok(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PretranslateReport {
    pub considered: usize,
    pub filled: usize,
    /// 有 TM 命中，但译文被人工锁定，没有覆盖。
    pub locked: usize,
}

/// 用 TM 精确匹配（≥100 分）填充未翻译和需复核的单元。结果是「机翻草稿」，来源记为 `tm`。
pub fn pretranslate(store: &mut Store, mod_id: i64) -> Result<PretranslateReport> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let resources = store.resources(mod_id)?;
    store.with_tx(|s| -> Result<PretranslateReport> {
        let mut rep = PretranslateReport::default();
        for r in &resources {
            let (sl, tl) = (canonical(&r.source_lang), canonical(&r.target_lang));
            for u in s.units_with_translation(r.id, &r.target_lang)? {
                let (state, status, old) = match &u.tr {
                    Some(t) => (t.status.state, t.status, t.text.clone()),
                    None => (State::Untranslated, unilang_core::Status::NEW, None),
                };
                if !matches!(state, State::Untranslated | State::NeedsReview) {
                    continue;
                }
                rep.considered += 1;
                let hits = s.tm_exact(&norm_hash(&u.source), &sl, &tl, &m.game_id)?;
                let Some(best) = hits.first() else {
                    continue;
                };
                // 短词（≤ 2 词且 ≤ 16 字符）在 TM 里存在多种不同译法时，填充后自动标疑问，防跨语境误覆盖。
                let short_ambiguous = u.source.split_whitespace().count() <= 2
                    && u.source.chars().count() <= 16
                    && hits.iter().any(|h| h.target != best.target);
                match status.apply(Event::MachineFill) {
                    Ok(mut next) => {
                        if short_ambiguous
                            && let Ok(d) = next.apply(Event::MarkDoubt)
                        {
                            next = d;
                        }
                        s.put_translation(
                            u.unit_id,
                            &r.target_lang,
                            Some(&best.target),
                            next,
                            Some(Origin::Tm),
                        )?;
                        s.log_event(EventRec {
                            unit_id: Some(u.unit_id),
                            lang: Some(&r.target_lang),
                            kind: "tm_fill",
                            actor: ACTOR_TM,
                            old_text: old.as_deref(),
                            new_text: Some(&best.target),
                        })?;
                        rep.filled += 1;
                    }
                    Err(unilang_core::TransitionError::Locked) => rep.locked += 1,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(rep)
    })
}

/// 导入 TMX。`game_id` 为空串表示不属于特定游戏。返回（新增，合并）。
pub fn import_tmx(store: &mut Store, text: &str, game_id: &str) -> Result<(usize, usize)> {
    let units = tmx::read(text)?;
    store.with_tx(|s| -> Result<(usize, usize)> {
        let (mut ins, mut merged) = (0, 0);
        for u in &units {
            let prop = |k: &str| {
                u.props
                    .iter()
                    .find(|(pk, _)| pk == k)
                    .map(|(_, v)| v.as_str())
            };
            let game = prop("x-game").unwrap_or(game_id);
            let quality = prop("x-quality")
                .and_then(Quality::parse)
                .unwrap_or(Quality::Translated);
            let (sl, tl) = (canonical(&u.source_lang), canonical(&u.target_lang));
            let norm = normalize(&u.source);
            let new = s.tm_upsert(&TmNew {
                source_lang: &sl,
                target_lang: &tl,
                source: &u.source,
                norm: &norm,
                norm_hash: &norm_hash(&u.source),
                target: &u.target,
                game_id: game,
                mod_name: prop("x-mod"),
                key: prop("x-key"),
                quality: quality.as_str(),
                origin: "tmx",
            })?;
            if new { ins += 1 } else { merged += 1 }
        }
        Ok((ins, merged))
    })
}

pub fn export_tmx(store: &Store, source_lang: &str, target_lang: &str) -> Result<(String, usize)> {
    let (sl, tl) = (canonical(source_lang), canonical(target_lang));
    let hits = store.tm_all(&sl, &tl)?;
    let units: Vec<_> = hits
        .iter()
        .map(|h| {
            let mut props = vec![("x-quality".to_owned(), h.quality.clone())];
            if !h.game_id.is_empty() {
                props.push(("x-game".into(), h.game_id.clone()));
            }
            if let Some(m) = &h.mod_name {
                props.push(("x-mod".into(), m.clone()));
            }
            if let Some(k) = &h.key {
                props.push(("x-key".into(), k.clone()));
            }
            tmx::TmxUnit {
                source_lang: sl.clone(),
                target_lang: tl.clone(),
                source: h.source.clone(),
                target: h.target.clone(),
                props,
            }
        })
        .collect();
    Ok((tmx::write(&sl, &units), units.len()))
}
