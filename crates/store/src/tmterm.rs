//! 翻译记忆与术语库的存储。

use rusqlite::{OptionalExtension, params};
use unilang_core::State;
use unilang_termbase::Term;

use crate::{Result, Store, StoreError, TranslationRow, now};

const SEP: char = '\u{1f}';

/// 质量等级的 SQL 排序表达式。
const RANK: &str =
    "CASE {} WHEN 'final' THEN 3 WHEN 'reviewed' THEN 2 WHEN 'translated' THEN 1 ELSE 0 END";

fn rank(col: &str) -> String {
    RANK.replace("{}", col)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmNew<'a> {
    pub source_lang: &'a str,
    pub target_lang: &'a str,
    pub source: &'a str,
    pub norm: &'a str,
    pub norm_hash: &'a str,
    pub target: &'a str,
    pub game_id: &'a str,
    pub mod_name: Option<&'a str>,
    pub key: Option<&'a str>,
    pub quality: &'a str,
    pub origin: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmHit {
    pub id: i64,
    pub source: String,
    pub target: String,
    pub game_id: String,
    pub mod_name: Option<String>,
    pub key: Option<String>,
    pub quality: String,
    pub origin: String,
    pub updated_at: i64,
}

const TM_COLS: &str =
    "e.id, e.source, e.target, e.game_id, e.mod_name, e.key, e.quality, e.origin, e.updated_at";

fn tm_hit(r: &rusqlite::Row<'_>) -> rusqlite::Result<TmHit> {
    Ok(TmHit {
        id: r.get(0)?,
        source: r.get(1)?,
        target: r.get(2)?,
        game_id: r.get(3)?,
        mod_name: r.get(4)?,
        key: r.get(5)?,
        quality: r.get(6)?,
        origin: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermRow {
    pub id: i64,
    pub scope: String,
    pub term: Term,
}

/// 一个单元连同它在目标语言下的译文（可能还没有译文行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitWithTranslation {
    pub unit_id: i64,
    pub key: String,
    pub source: String,
    pub tr: Option<TranslationRow>,
}

/// 可以收进 TM 的译文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarvestRow {
    pub game_id: String,
    pub mod_name: String,
    pub key: String,
    pub source: String,
    pub source_lang: String,
    pub target_lang: String,
    pub text: String,
    pub state: State,
}

fn source_key(t: &Term) -> String {
    if t.case_sensitive {
        t.source.trim().to_owned()
    } else {
        t.source.trim().to_lowercase()
    }
}

impl Store {
    /// 插入或合并一条 TM。已存在时保留更高的质量等级。返回是否新插入。
    pub fn tm_upsert(&self, e: &TmNew<'_>) -> Result<bool> {
        let t = now();
        let existing: Option<i64> = self
            .conn
            .prepare_cached(
                "SELECT id FROM tm_entry WHERE norm_hash = ?1 AND source_lang = ?2 AND target_lang = ?3
                   AND target = ?4 AND game_id = ?5",
            )?
            .query_row(params![e.norm_hash, e.source_lang, e.target_lang, e.target, e.game_id], |r| r.get(0))
            .optional()?;
        if let Some(id) = existing {
            let sql = format!(
                "UPDATE tm_entry SET
                   quality = CASE WHEN {} > {} THEN ?2 ELSE quality END,
                   mod_name = COALESCE(?3, mod_name), key = COALESCE(?4, key), updated_at = ?5
                 WHERE id = ?1",
                rank("?2"),
                rank("quality"),
            );
            self.conn
                .prepare_cached(&sql)?
                .execute(params![id, e.quality, e.mod_name, e.key, t])?;
            return Ok(false);
        }
        self.conn
            .prepare_cached(
                "INSERT INTO tm_entry(source_lang, target_lang, source, norm, norm_hash, target, game_id,
                                      mod_name, key, quality, origin, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            )?
            .execute(params![
                e.source_lang, e.target_lang, e.source, e.norm, e.norm_hash, e.target, e.game_id,
                e.mod_name, e.key, e.quality, e.origin, t
            ])?;
        Ok(true)
    }

    /// 精确匹配候选：同游戏优先，再按质量、更新时间排序。
    pub fn tm_exact(
        &self,
        norm_hash: &str,
        source_lang: &str,
        target_lang: &str,
        game_id: &str,
    ) -> Result<Vec<TmHit>> {
        let sql = format!(
            "SELECT {TM_COLS} FROM tm_entry e
             WHERE e.norm_hash = ?1 AND e.source_lang = ?2 AND e.target_lang = ?3
             ORDER BY (e.game_id = ?4) DESC, {} DESC, e.updated_at DESC
             LIMIT 20",
            rank("e.quality")
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(
            params![norm_hash, source_lang, target_lang, game_id],
            tm_hit,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 模糊召回：trigram 索引里含任一召回词的条目，按 BM25 取前 `limit` 条。打分由调用方做。
    pub fn tm_recall(
        &self,
        terms: &[String],
        source_lang: &str,
        target_lang: &str,
        limit: usize,
    ) -> Result<Vec<TmHit>> {
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let query = terms
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!(
            "SELECT {TM_COLS} FROM tm_fts JOIN tm_entry e ON e.id = tm_fts.rowid
             WHERE tm_fts MATCH ?1 AND e.source_lang = ?2 AND e.target_lang = ?3
             ORDER BY bm25(tm_fts) LIMIT ?4"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(
            params![query, source_lang, target_lang, limit as i64],
            tm_hit,
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn tm_all(&self, source_lang: &str, target_lang: &str) -> Result<Vec<TmHit>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {TM_COLS} FROM tm_entry e WHERE e.source_lang = ?1 AND e.target_lang = ?2 ORDER BY e.id"
        ))?;
        let rows = st.query_map(params![source_lang, target_lang], tm_hit)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 读取某游戏与目标语言下非 `final` 的 TM 条目（用于规则排毒扫描）。
    pub fn tm_non_final_by_game_lang(
        &self,
        game_id: &str,
        target_lang: &str,
    ) -> Result<Vec<TmHit>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {TM_COLS} FROM tm_entry e
             WHERE e.game_id = ?1 AND e.target_lang = ?2 AND e.quality != 'final'
             ORDER BY e.id"
        ))?;
        let rows = st.query_map(params![game_id, target_lang], tm_hit)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 按 ID 批量删除 TM 条目（用于清除命中禁译词或占位符损坏的旧毒译文）。
    pub fn tm_delete_by_ids(&self, ids: &[i64]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.atomic(|s| {
            let mut deleted = 0usize;
            let mut st = s
                .conn
                .prepare_cached("DELETE FROM tm_entry WHERE id = ?1")?;
            for &id in ids {
                deleted += st.execute(params![id])?;
            }
            Ok(deleted)
        })
    }

    /// 重翻成功后，清理同原文/游戏/语言下 `quality = 'translated'` 的旧冲突 TM 行，避免毒译文继续污染召回。
    pub fn tm_purge_lower_conflicts(
        &self,
        norm_hash: &str,
        source_lang: &str,
        target_lang: &str,
        game_id: &str,
        keep_target: &str,
    ) -> Result<usize> {
        Ok(self
            .conn
            .prepare_cached(
                "DELETE FROM tm_entry
             WHERE norm_hash = ?1 AND source_lang = ?2 AND target_lang = ?3
               AND game_id = ?4 AND target != ?5 AND quality = 'translated'",
            )?
            .execute(params![
                norm_hash,
                source_lang,
                target_lang,
                game_id,
                keep_target
            ])?)
    }

    /// 批量将未锁定且非 `reviewed`/`final` 的译文标为 `doubt = 1`（返回实际变更条数）。
    pub fn batch_mark_doubt(&self, unit_ids: &[i64], lang: &str) -> Result<usize> {
        if unit_ids.is_empty() {
            return Ok(0);
        }
        let t = now();
        self.atomic(|s| {
            let mut updated = 0usize;
            let mut st = s.conn.prepare_cached(
                "UPDATE translation SET doubt = 1, updated_at = ?1
                 WHERE unit_id = ?2 AND lang = ?3 AND locked = 0
                   AND state NOT IN ('reviewed', 'final') AND doubt = 0",
            )?;
            for &uid in unit_ids {
                updated += st.execute(params![t, uid, lang])?;
            }
            Ok(updated)
        })
    }

    /// 列出某游戏下存在未锁定 `doubt = 1`（`draft` / `translated`）条目的 Mod 及数量。
    pub fn mods_with_unlocked_doubt(&self, game_id: &str) -> Result<Vec<(i64, String, usize)>> {
        let mut st = self.conn.prepare(
            "SELECT m.id, m.name, COUNT(*)
             FROM translation t
             JOIN unit u ON u.id = t.unit_id
             JOIN resource r ON r.id = u.resource_id AND r.target_lang = t.lang
             JOIN mod m ON m.id = r.mod_id
             WHERE m.game_id = ?1 AND t.doubt = 1 AND t.locked = 0
               AND t.state IN ('draft', 'translated')
             GROUP BY m.id, m.name
             ORDER BY m.id",
        )?;
        let rows = st.query_map(params![game_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as usize,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn tm_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM tm_entry", [], |r| r.get(0))?)
    }

    pub fn tm_import_hash(&self, source_key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT content_hash FROM tm_import_source WHERE source_key = ?1")?
            .query_row(params![source_key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_tm_import_hash(
        &self,
        source_key: &str,
        game_id: &str,
        target_lang: &str,
        content_hash: &str,
        entry_count: usize,
    ) -> Result<()> {
        let t = now();
        self.conn.prepare_cached(
            "INSERT INTO tm_import_source(source_key, game_id, target_lang, content_hash, entry_count, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(source_key) DO UPDATE SET
               game_id = excluded.game_id,
               target_lang = excluded.target_lang,
               content_hash = excluded.content_hash,
               entry_count = excluded.entry_count,
               updated_at = excluded.updated_at",
        )?
        .execute(params![
            source_key,
            game_id,
            target_lang,
            content_hash,
            entry_count as i64,
            t,
        ])?;
        Ok(())
    }

    /// 能收进 TM 的译文：已翻译 / 已校对 / 定稿；`mod_id` 为 `None` 时取全部。
    pub fn harvestable(&self, mod_id: Option<i64>) -> Result<Vec<HarvestRow>> {
        let mut st = self.conn.prepare(
            "SELECT m.game_id, m.name, u.key, u.source, r.source_lang, r.target_lang, t.text, t.state
             FROM translation t
             JOIN unit u ON u.id = t.unit_id
             JOIN resource r ON r.id = u.resource_id AND r.target_lang = t.lang
             JOIN mod m ON m.id = r.mod_id
             WHERE t.text IS NOT NULL AND t.state IN ('translated', 'reviewed', 'final')
               AND (?1 IS NULL OR m.id = ?1)
             ORDER BY m.id, r.id, u.seq",
        )?;
        let rows = st.query_map(params![mod_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (game_id, mod_name, key, source, source_lang, target_lang, text, state) = row?;
            let state = State::parse(&state)
                .ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{state}`")))?;
            out.push(HarvestRow {
                game_id,
                mod_name,
                key,
                source,
                source_lang,
                target_lang,
                text,
                state,
            });
        }
        Ok(out)
    }

    /// 一个资源的全部有效单元及其译文，按原文顺序。
    pub fn units_with_translation(
        &self,
        resource_id: i64,
        lang: &str,
    ) -> Result<Vec<UnitWithTranslation>> {
        let mut st = self.conn.prepare(
            "SELECT u.id, u.key, u.source FROM unit u WHERE u.resource_id = ?1 AND u.obsolete = 0 ORDER BY u.seq",
        )?;
        let units: Vec<(i64, String, String)> = st
            .query_map([resource_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(units.len());
        for (unit_id, key, source) in units {
            let tr = self.translation(unit_id, lang)?;
            out.push(UnitWithTranslation {
                unit_id,
                key,
                source,
                tr,
            });
        }
        Ok(out)
    }

    pub fn term_put(
        &self,
        scope: &str,
        source_lang: &str,
        target_lang: &str,
        t: &Term,
    ) -> Result<i64> {
        let forbidden = t.forbidden.join(&SEP.to_string());
        Ok(self.conn.query_row(
            "INSERT INTO term(scope, source_lang, target_lang, source, source_key, target, pos, note,
                              forbidden, case_sensitive, approved, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(scope, source_lang, target_lang, source_key) DO UPDATE SET
               source = excluded.source, target = excluded.target, pos = excluded.pos, note = excluded.note,
               forbidden = excluded.forbidden, case_sensitive = excluded.case_sensitive,
               approved = excluded.approved, updated_at = excluded.updated_at
             RETURNING id",
            params![
                scope,
                source_lang,
                target_lang,
                t.source.trim(),
                source_key(t),
                t.target.trim(),
                t.pos,
                t.note,
                forbidden,
                t.case_sensitive as i64,
                t.approved as i64,
                now()
            ],
            |r| r.get(0),
        )?)
    }

    /// 只在不存在时插入（用于候选提取：不覆盖已有术语）。返回是否插入。
    pub fn term_insert_if_absent(
        &self,
        scope: &str,
        source_lang: &str,
        target_lang: &str,
        t: &Term,
    ) -> Result<bool> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM term WHERE scope = ?1 AND source_lang = ?2 AND target_lang = ?3 AND source_key = ?4",
                params![scope, source_lang, target_lang, source_key(t)],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Ok(false);
        }
        self.term_put(scope, source_lang, target_lang, t)?;
        Ok(true)
    }

    /// 若同词已存在且原 `forbidden` 为空，则补齐禁用译法（不覆盖用户已填内容或目标译文）。
    pub fn term_backfill_forbidden(
        &self,
        scope: &str,
        source_lang: &str,
        target_lang: &str,
        t: &Term,
    ) -> Result<bool> {
        if t.forbidden.is_empty() {
            return Ok(false);
        }
        let forb = t.forbidden.join(&SEP.to_string());
        let n = self.conn.execute(
            "UPDATE term SET forbidden = ?1, updated_at = ?2
             WHERE scope = ?3 AND source_lang = ?4 AND target_lang = ?5 AND source_key = ?6
               AND TRIM(forbidden) = ''",
            params![forb, now(), scope, source_lang, target_lang, source_key(t)],
        )?;
        Ok(n > 0)
    }

    /// 一个范围里有多少条术语（不分语言）。
    pub fn term_count(&self, scope: &str) -> Result<u64> {
        let n: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM term WHERE scope = ?1", [scope], |r| {
                    r.get(0)
                })?;
        Ok(n as u64)
    }

    pub fn terms(&self, scope: &str, source_lang: &str, target_lang: &str) -> Result<Vec<TermRow>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, scope, source, target, pos, note, forbidden, case_sensitive, approved FROM term
             WHERE scope = ?1 AND source_lang = ?2 AND target_lang = ?3 ORDER BY source_key",
        )?;
        let rows = st.query_map(params![scope, source_lang, target_lang], |r| {
            let forbidden: String = r.get(6)?;
            Ok(TermRow {
                id: r.get(0)?,
                scope: r.get(1)?,
                term: Term {
                    source: r.get(2)?,
                    target: r.get(3)?,
                    pos: r.get(4)?,
                    note: r.get(5)?,
                    forbidden: forbidden
                        .split(SEP)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    case_sensitive: r.get::<_, i64>(7)? != 0,
                    approved: r.get::<_, i64>(8)? != 0,
                },
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn term_delete(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM term WHERE id = ?1", [id])? > 0)
    }

    pub fn term_set_approved(&self, id: i64, approved: bool) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE term SET approved = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, approved as i64, now()],
        )? > 0)
    }

    /// 术语库版本：给翻译缓存键与 Matcher 缓存用，任一相关术语变化都会变。
    ///
    /// 按内容哈希而不是 `COUNT + MAX(updated_at)`：`updated_at` 是秒级时间戳，
    /// 同一秒内的修改（批量导入后立即修正、连续保存两条、删一条加一条）计数与
    /// 最大时间戳都不变，旧版本串会让 Matcher 缓存与大模型翻译缓存继续用旧术语；
    /// 同步包直写带的是对方机器的时间戳，也可能小于本作用域现有最大值。
    /// 内容哈希覆盖全部写入路径（term_put / 删除 / approved / forbidden 补齐 /
    /// 同步包直写），且同内容在不同机器上版本一致，缓存键可跨机复用。
    pub fn term_version(
        &self,
        scopes: &[&str],
        source_lang: &str,
        target_lang: &str,
    ) -> Result<String> {
        fn field(acc: &mut String, v: &str) {
            // 长度前缀使字段边界无歧义，字段内容含分隔符也不会串位。
            acc.push_str(&v.len().to_string());
            acc.push(':');
            acc.push_str(v);
            acc.push('\u{1f}');
        }
        let mut acc = String::new();
        for s in scopes {
            field(&mut acc, s);
            let mut st = self.conn.prepare_cached(
                "SELECT source, target, pos, note, forbidden, case_sensitive, approved
                 FROM term WHERE scope = ?1 AND source_lang = ?2 AND target_lang = ?3
                 ORDER BY source_key",
            )?;
            let rows = st.query_map(params![s, source_lang, target_lang], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })?;
            for row in rows {
                let (source, target, pos, note, forbidden, case_sensitive, approved) = row?;
                field(&mut acc, &source);
                field(&mut acc, &target);
                // None 与 Some("") 是不同状态，用前缀区分。
                field(&mut acc, pos.as_deref().unwrap_or("\u{0}"));
                field(&mut acc, note.as_deref().unwrap_or("\u{0}"));
                field(&mut acc, &forbidden);
                field(&mut acc, &case_sensitive.to_string());
                field(&mut acc, &approved.to_string());
                acc.push('\u{1e}');
            }
        }
        Ok(unilang_core::source_hash(&acc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry<'a>(
        source: &'a str,
        norm_hash: &'a str,
        target: &'a str,
        quality: &'a str,
    ) -> TmNew<'a> {
        TmNew {
            source_lang: "en",
            target_lang: "zh-Hans",
            source,
            norm: source,
            norm_hash,
            target,
            game_id: "g",
            mod_name: Some("m"),
            key: Some("k"),
            quality,
            origin: "import",
        }
    }

    #[test]
    fn tm_upsert_keeps_best_quality_and_recall_works() {
        let s = Store::open_in_memory().unwrap();
        assert!(
            s.tm_upsert(&entry("Logistics Terminal", "h1", "物流终端", "translated"))
                .unwrap()
        );
        // 同一条再来一次（更高质量）：不新增，质量升级。
        assert!(
            !s.tm_upsert(&entry("Logistics Terminal", "h1", "物流终端", "final"))
                .unwrap()
        );
        // 更低质量不降级。
        assert!(
            !s.tm_upsert(&entry("Logistics Terminal", "h1", "物流终端", "draft"))
                .unwrap()
        );
        let ex = s.tm_exact("h1", "en", "zh-Hans", "g").unwrap();
        assert_eq!(ex.len(), 1);
        assert_eq!(ex[0].quality, "final");

        s.tm_upsert(&entry(
            "Storage Bus Terminal",
            "h2",
            "存储总线终端",
            "translated",
        ))
        .unwrap();
        s.tm_upsert(&entry("Weapon Rack", "h3", "武器架", "translated"))
            .unwrap();
        let rec = s
            .tm_recall(&["terminal".into()], "en", "zh-Hans", 10)
            .unwrap();
        let mut got: Vec<_> = rec.iter().map(|h| h.target.as_str()).collect();
        got.sort();
        assert_eq!(got, vec!["存储总线终端", "物流终端"]);
        assert_eq!(s.tm_count().unwrap(), 3);
    }

    #[test]
    fn terms_crud_and_version() {
        let s = Store::open_in_memory().unwrap();
        let mut t = Term::new("Power Core", "能源核心");
        t.forbidden = vec!["动力核心".into(), "电源核心".into()];
        let v0 = s.term_version(&["global"], "en", "zh-Hans").unwrap();
        let id = s.term_put("global", "en", "zh-Hans", &t).unwrap();
        let v1 = s.term_version(&["global"], "en", "zh-Hans").unwrap();
        assert_ne!(v0, v1);
        // 同原文（大小写不同）是同一术语：覆盖而不是新增。
        let id2 = s
            .term_put(
                "global",
                "en",
                "zh-Hans",
                &Term::new("power core", "能量核心"),
            )
            .unwrap();
        assert_eq!(id, id2);
        let rows = s.terms("global", "en", "zh-Hans").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].term.target, "能量核心");
        assert!(
            !s.term_insert_if_absent("global", "en", "zh-Hans", &Term::new("Power Core", "x"))
                .unwrap()
        );
        assert!(s.term_set_approved(id, false).unwrap());
        assert!(!s.terms("global", "en", "zh-Hans").unwrap()[0].term.approved);
        assert!(s.term_delete(id).unwrap());
        assert!(s.terms("global", "en", "zh-Hans").unwrap().is_empty());
    }

    #[test]
    fn term_version_is_content_sensitive_within_same_second() {
        // updated_at 是秒级时间戳：把全部行钉在同一秒，模拟批量导入后立即
        // 修正等同秒变更。旧实现（COUNT + MAX(updated_at)）对以下形态全部
        // 不变，Matcher 缓存与大模型翻译缓存会继续用旧术语。
        let s = Store::open_in_memory().unwrap();
        let ver = |s: &Store| s.term_version(&["global"], "en", "zh-Hans").unwrap();
        let pin = |s: &Store| {
            s.conn
                .execute("UPDATE term SET updated_at = 1700000000", [])
                .unwrap();
        };
        s.term_put("global", "en", "zh-Hans", &Term::new("Core", "核心"))
            .unwrap();
        let id2 = s
            .term_put("global", "en", "zh-Hans", &Term::new("Hull", "船体"))
            .unwrap();
        pin(&s);
        let v0 = ver(&s);
        // 健康对照：无变化时版本稳定。
        assert_eq!(ver(&s), v0);

        // 形态 1：同秒改译文。
        s.term_put("global", "en", "zh-Hans", &Term::new("Core", "堆芯"))
            .unwrap();
        pin(&s);
        let v1 = ver(&s);
        assert_ne!(v1, v0, "同秒改译文应改变版本");

        // 形态 2：同秒加禁用译法（backfill 路径）。
        let mut t = Term::new("Core", "堆芯");
        t.forbidden = vec!["核心".into()];
        assert!(
            s.term_backfill_forbidden("global", "en", "zh-Hans", &t)
                .unwrap()
        );
        pin(&s);
        let v2 = ver(&s);
        assert_ne!(v2, v1, "同秒补齐禁用译法应改变版本");

        // 形态 3：同秒取消 approved。
        assert!(s.term_set_approved(id2, false).unwrap());
        pin(&s);
        let v3 = ver(&s);
        assert_ne!(v3, v2, "同秒取消 approved 应改变版本");

        // 形态 4：同秒删一条加一条（计数不变）。
        assert!(s.term_delete(id2).unwrap());
        s.term_put("global", "en", "zh-Hans", &Term::new("Shield", "护盾"))
            .unwrap();
        pin(&s);
        let v4 = ver(&s);
        assert_ne!(v4, v3, "同秒删+加应改变版本");

        // 形态 5：同步包直写形态——内容变了但 updated_at 小于作用域最大值。
        s.conn
            .execute(
                "UPDATE term SET target = '反应堆芯', updated_at = 1600000000 WHERE source = 'Core'",
                [],
            )
            .unwrap();
        assert_ne!(ver(&s), v4, "旧时间戳直写改内容应改变版本");

        // 健康对照：改回原内容版本随之回到原值（内容决定版本，与历史无关）。
        s.conn
            .execute(
                "UPDATE term SET target = '堆芯', updated_at = 1700000000 WHERE source = 'Core'",
                [],
            )
            .unwrap();
        assert_eq!(ver(&s), v4);

        // 健康对照：其他作用域/语言对的变化不影响本版本。
        s.term_put("game:g", "en", "zh-Hans", &Term::new("Core", "别的作用域"))
            .unwrap();
        s.term_put("global", "en", "ja", &Term::new("Core", "別の言語"))
            .unwrap();
        assert_eq!(ver(&s), v4);
    }
}
