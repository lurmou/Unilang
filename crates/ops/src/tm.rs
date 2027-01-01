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
    for hit in store.tm_exact(&norm_hash(source), &sl, &tl, game_id)? {
        let ice = !game_id.is_empty()
            && hit.game_id == game_id
            && key.is_some()
            && hit.key.as_deref() == key;
        out.push(TmMatch {
            score: if ice { 101 } else { 100 },
            hit,
        });
    }
    for hit in store.tm_recall(&recall_terms(source, 8), &sl, &tl, 100)? {
        let s = score(source, &hit.source);
        if s >= min_score {
            out.push(TmMatch { score: s, hit });
        }
    }
    Ok(rank_and_dedup(out, game_id, limit))
}

/// 按分数 → 同游戏 → 质量 → 更新时间排名，再按译文去重（同一译文只留排名
/// 最高的一条），最后截断到 `limit`。
///
/// 去重必须在排名之后：召回顺序是 BM25 顺序、精确匹配顺序是质量顺序，
/// 都不是分数顺序。先到先得去重会让同一译文的低分候选（或非上下文匹配的
/// 100 分）挡住后到的高分候选（或 101 分上下文匹配），分数被低估、排名
/// 被压低，截断时甚至整条被挤掉。排序是稳定排序，排名完全相同时保留
/// 先到的一条，与旧行为一致。
fn rank_and_dedup(mut out: Vec<TmMatch>, game_id: &str, limit: usize) -> Vec<TmMatch> {
    let rank = |q: &str| Quality::parse(q).map_or(0, |q| q as u8);
    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then((b.hit.game_id == game_id).cmp(&(a.hit.game_id == game_id)))
            .then(rank(&b.hit.quality).cmp(&rank(&a.hit.quality)))
            .then(b.hit.updated_at.cmp(&a.hit.updated_at))
    });
    let mut seen = HashSet::new();
    out.retain(|m| seen.insert(m.hit.target.clone()));
    out.truncate(limit);
    out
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
                        if short_ambiguous && let Ok(d) = next.apply(Event::MarkDoubt) {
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

/// TMX 导出语言校验：空、`und`（含 `und-*`）与 `*all*` 都不是可导出的具体语言。
/// TMX 1.4b 的 header `srclang` 须为语言代码（`*all*` 表示任意语言作源，与本导出
/// 单一源语言、逐条写 `xml:lang` 的形态不符）；空串与 `und` 写出的文件导入侧
/// 匹配不到任何条目，只会得到「导出成功、内容为空/不可用」的假象。校验在查库与
/// 写文件之前失败（见 issue #170 第 4 条；导入侧处理仍待实机验证队列消化）。
fn validate_export_lang(role: &str, lang: &str) -> Result<()> {
    let primary = lang.split('-').next().unwrap_or_default();
    if lang.is_empty() || primary == "und" || lang == "*all*" {
        anyhow::bail!(
            "TMX 导出{role}语言无效：`{lang}`（须为具体语言代码，不能为空、und 或 *all*）"
        );
    }
    Ok(())
}

pub fn export_tmx(store: &Store, source_lang: &str, target_lang: &str) -> Result<(String, usize)> {
    let (sl, tl) = (canonical(source_lang), canonical(target_lang));
    validate_export_lang("源", &sl)?;
    validate_export_lang("目标", &tl)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn m(score: u8, target: &str, game_id: &str, quality: &str, updated_at: i64) -> TmMatch {
        TmMatch {
            score,
            hit: TmHit {
                id: updated_at,
                source: format!("src-{updated_at}"),
                target: target.to_owned(),
                game_id: game_id.to_owned(),
                mod_name: None,
                key: None,
                quality: quality.to_owned(),
                origin: "test".to_owned(),
                updated_at,
            },
        }
    }

    #[test]
    fn dedup_keeps_best_ranked_per_target() {
        // 召回低分先到、高分后到（BM25 顺序不是分数顺序）：保留高分。
        let out = rank_and_dedup(
            vec![
                m(75, "X", "barotrauma", "translated", 1),
                m(97, "X", "barotrauma", "translated", 2),
            ],
            "barotrauma",
            5,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].score, 97);

        // 高分先到：结果不变（健康对照）。
        let out = rank_and_dedup(
            vec![
                m(97, "X", "barotrauma", "translated", 2),
                m(75, "X", "barotrauma", "translated", 1),
            ],
            "barotrauma",
            5,
        );
        assert_eq!(out[0].score, 97);

        // 精确匹配 100 分先到、上下文匹配 101 分后到：保留 101。
        let out = rank_and_dedup(
            vec![
                m(100, "X", "barotrauma", "final", 9),
                m(101, "X", "barotrauma", "draft", 1),
            ],
            "barotrauma",
            5,
        );
        assert_eq!(out[0].score, 101);

        // 同分时同游戏、高质量优先于先到顺序。
        let out = rank_and_dedup(
            vec![
                m(90, "X", "other", "final", 9),
                m(90, "X", "barotrauma", "draft", 1),
            ],
            "barotrauma",
            5,
        );
        assert_eq!(out[0].hit.game_id, "barotrauma");
        let out = rank_and_dedup(
            vec![
                m(90, "X", "barotrauma", "draft", 9),
                m(90, "X", "barotrauma", "final", 1),
            ],
            "barotrauma",
            5,
        );
        assert_eq!(out[0].hit.quality, "final");

        // 不同译文互不影响，排名与截断照旧（健康对照）。
        let out = rank_and_dedup(
            vec![
                m(100, "A", "barotrauma", "translated", 1),
                m(90, "B", "barotrauma", "translated", 1),
                m(80, "C", "other", "final", 9),
            ],
            "barotrauma",
            2,
        );
        assert_eq!(
            out.iter().map(|x| x.hit.target.as_str()).collect::<Vec<_>>(),
            vec!["A", "B"]
        );

        // 排名完全相同时保留先到的一条（稳定排序）。
        let mut second = m(90, "X", "barotrauma", "translated", 5);
        second.hit.source = "second".to_owned();
        let out = rank_and_dedup(
            vec![m(90, "X", "barotrauma", "translated", 5), second],
            "barotrauma",
            5,
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].hit.source, "src-5");
    }

    #[test]
    fn export_tmx_rejects_placeholder_langs() {
        let store = Store::open_in_memory().unwrap();
        // 空/纯空白、und（含大小写与地区后缀）、*all* 作源或目标都须在写文件前报错，
        // 不能写出 srclang 为空/占位、导入侧匹配不到条目的文件。
        for (src, tgt) in [
            ("", "zh-Hans"),
            ("  ", "zh-Hans"),
            ("und", "zh-Hans"),
            ("UND", "zh-Hans"),
            ("und-US", "zh-Hans"),
            ("*all*", "zh-Hans"),
            ("en", ""),
            ("en", " "),
            ("en", "und"),
            ("en", "*all*"),
        ] {
            assert!(
                export_tmx(&store, src, tgt).is_err(),
                "src={src:?} tgt={tgt:?} 应报错"
            );
        }
        // 健康对照：具体语言对照常导出（空库导出 0 条、header srclang 为源语言）。
        let (xml, n) = export_tmx(&store, "en", "zh-Hans").unwrap();
        assert_eq!(n, 0);
        assert!(xml.contains("srclang=\"en\""), "{xml}");
        // 地区后缀与未知语言标签不被误拒（canonical 归一后仍是具体语言）。
        assert!(export_tmx(&store, "en-US", "pt-BR").is_ok());
        assert!(export_tmx(&store, "sr-Latn", "zh-Hant").is_ok());
    }
}
