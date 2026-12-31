//! 给界面用的查询：按 mod 浏览条目（筛选、搜索、分页）、取单条详情。

use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params_from_iter};
use unilang_core::{State, Status};

use crate::{Result, Store, StoreError, fold_case};

/// 游标分页锚点：按 `(source_path, seq, unit_id)` 精确续读，深分页恒定 O(log N)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitCursor {
    pub source_path: String,
    pub seq: i64,
    pub unit_id: i64,
}

impl UnitCursor {
    pub fn encode(&self) -> String {
        format!("{}:{}:{}", self.seq, self.unit_id, self.source_path)
    }

    pub fn decode(s: &str) -> Option<Self> {
        let mut parts = s.splitn(3, ':');
        let seq = parts.next()?.parse::<i64>().ok()?;
        let unit_id = parts.next()?.parse::<i64>().ok()?;
        let source_path = parts.next()?.to_owned();
        if source_path.is_empty() {
            return None;
        }
        Some(UnitCursor {
            source_path,
            seq,
            unit_id,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitFilter {
    /// 只看这些状态；空表示不限。
    pub states: Vec<State>,
    pub doubt_only: bool,
    /// 在原文、译文、key 里做子串搜索（大小写不敏感；≥3 字符自动走 FTS5 trigram 索引）。
    pub query: Option<String>,
    pub resource_id: Option<i64>,
    pub offset: usize,
    pub limit: usize,
    /// 可选游标：提供后忽略 `offset`，从该锚点之后继续读取。
    pub after: Option<UnitCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitView {
    pub unit_id: i64,
    pub resource_id: i64,
    pub resource: String,
    pub key: String,
    pub source: String,
    pub text: Option<String>,
    pub status: Status,
    pub origin: Option<String>,
    pub updated_at: Option<i64>,
    /// 基线（mod 目录里自带的译文）。
    pub baseline: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitPage {
    pub total: usize,
    pub items: Vec<UnitView>,
    /// 还有下一页时返回的游标；无更多数据或未分页时为 `None`。
    pub next_cursor: Option<String>,
}

/// （时间，事件，执行者，旧文本，新文本）
pub type HistoryRow = (i64, String, String, Option<String>, Option<String>);

const STATE_EXPR: &str =
    "CASE WHEN u.obsolete = 1 THEN 'obsolete' ELSE COALESCE(t.state, 'untranslated') END";

fn view(r: &rusqlite::Row<'_>) -> rusqlite::Result<(UnitView, String)> {
    let text: Option<String> = r.get(5)?;
    Ok((
        UnitView {
            unit_id: r.get(0)?,
            resource_id: r.get(1)?,
            resource: r.get(2)?,
            key: r.get(3)?,
            source: r.get(4)?,
            status: Status {
                state: State::Untranslated,
                locked: r.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
                doubt: r.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
                has_text: text.is_some(),
            },
            text,
            origin: r.get(9)?,
            updated_at: r.get(10)?,
            baseline: r.get(11)?,
        },
        r.get::<_, String>(6)?,
    ))
}

/// 把用户输入包装成 FTS5 字面短语（双引号内所有符号均按字面匹配，不会触发 FTS 语法错误）。
fn fts_phrase(q: &str) -> String {
    format!("\"{}\"", q.replace('"', "\"\""))
}

impl Store {
    pub fn browse_units(&self, mod_id: i64, f: &UnitFilter) -> Result<UnitPage> {
        let mut wh = vec!["r.mod_id = ?".to_owned()];
        let mut args: Vec<Value> = vec![Value::Integer(mod_id)];
        if let Some(rid) = f.resource_id {
            wh.push("r.id = ?".into());
            args.push(Value::Integer(rid));
        }
        if !f.states.is_empty() {
            let marks = vec!["?"; f.states.len()].join(", ");
            wh.push(format!("{STATE_EXPR} IN ({marks})"));
            args.extend(f.states.iter().map(|s| Value::Text(s.as_str().to_owned())));
        }
        if f.doubt_only {
            wh.push("COALESCE(t.doubt, 0) = 1".into());
        }
        if let Some(q) = f.query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            if q.chars().count() >= 3 {
                let phrase = fts_phrase(q);
                // translation_fts 不带 lang 列：回连 translation 按资源目标语言过滤，
                // 否则同一 unit 的其他语言译文也会命中（短词 instr 路径只看目标语言，两条路径须一致）。
                wh.push("(u.id IN (SELECT rowid FROM unit_fts WHERE unit_fts MATCH ?) OR u.id IN (SELECT translation_fts.unit_id FROM translation_fts JOIN translation tt ON tt.rowid = translation_fts.rowid WHERE translation_fts MATCH ? AND tt.lang = r.target_lang))".into());
                args.push(Value::Text(phrase.clone()));
                args.push(Value::Text(phrase));
            } else {
                // 短词路径与 FTS 路径同一折叠口径：SQLite lower() 只折
                // ASCII，非 ASCII 异大小写短词（én 查 Énergie）会漏。
                wh.push("(instr(unilang_fold(u.source), ?) > 0 OR instr(unilang_fold(COALESCE(t.text, '')), ?) > 0 OR instr(unilang_fold(u.key), ?) > 0)".into());
                for _ in 0..3 {
                    args.push(Value::Text(fold_case(q)));
                }
            }
        }
        let from = "FROM unit u
             JOIN resource r ON r.id = u.resource_id
             LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             LEFT JOIN baseline_text b ON b.unit_id = u.id";
        let cond = wh.join(" AND ");
        let total: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) {from} WHERE {cond}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )?;
        let mut page_wh = wh;
        let mut page_args = args;
        if let Some(cur) = &f.after {
            page_wh.push(
                "(r.source_path > ? OR (r.source_path = ? AND (u.seq > ? OR (u.seq = ? AND u.id > ?))))"
                    .into(),
            );
            page_args.push(Value::Text(cur.source_path.clone()));
            page_args.push(Value::Text(cur.source_path.clone()));
            page_args.push(Value::Integer(cur.seq));
            page_args.push(Value::Integer(cur.seq));
            page_args.push(Value::Integer(cur.unit_id));
        }
        let clamped_limit = if f.limit == 0 {
            None
        } else {
            Some(f.limit.clamp(1, 500))
        };
        // 多取 1 条用来精确判断是否存在下一页。
        page_args.push(Value::Integer(match clamped_limit {
            None => -1,
            Some(lim) => (lim + 1) as i64,
        }));
        page_args.push(Value::Integer(if f.after.is_some() {
            0
        } else {
            f.offset as i64
        }));
        let page_cond = page_wh.join(" AND ");
        let sql = format!(
            "SELECT u.id, r.id, r.source_path, u.key, u.source, t.text, {STATE_EXPR}, t.locked, t.doubt, t.origin, t.updated_at, b.text, u.seq
             {from} WHERE {page_cond} ORDER BY r.source_path, u.seq, u.id LIMIT ? OFFSET ?"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(page_args.iter()), |r| {
            let (v, state) = view(r)?;
            let seq: i64 = r.get(12)?;
            Ok((v, state, seq))
        })?;
        let mut items = Vec::new();
        let mut seqs = Vec::new();
        for row in rows {
            let (mut v, state, seq) = row?;
            v.status.state = State::parse(&state)
                .ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{state}`")))?;
            items.push(v);
            seqs.push(seq);
        }
        let next_cursor = if let Some(lim) = clamped_limit {
            if items.len() > lim {
                items.pop();
                seqs.pop();
                items.last().zip(seqs.last()).map(|(last, &seq)| {
                    UnitCursor {
                        source_path: last.resource.clone(),
                        seq,
                        unit_id: last.unit_id,
                    }
                    .encode()
                })
            } else {
                None
            }
        } else {
            None
        };
        Ok(UnitPage {
            total: total as usize,
            items,
            next_cursor,
        })
    }

    /// 一个 mod 里标了「有疑问」的有效条目数。
    pub fn doubt_count(&self, mod_id: i64) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM unit u JOIN resource r ON r.id = u.resource_id
             JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             WHERE r.mod_id = ?1 AND u.obsolete = 0 AND t.doubt = 1",
            [mod_id],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    /// 一个 mod 未废弃条目的原文字符数：(全部, 还要翻的)。
    /// 「还要翻的」= 没有译文或需复核，和机翻任务挑条目的规则一致。
    pub fn char_counts(&self, mod_id: i64) -> Result<(u64, u64)> {
        let (all, todo): (i64, i64) = self.conn.query_row(
            "SELECT COALESCE(SUM(length(u.source)), 0),
                    COALESCE(SUM(CASE WHEN t.text IS NULL OR t.state IN ('untranslated','needs_review')
                                      THEN length(u.source) ELSE 0 END), 0)
             FROM unit u JOIN resource r ON r.id = u.resource_id
             LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             WHERE r.mod_id = ?1 AND u.obsolete = 0",
            [mod_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((all as u64, todo as u64))
    }

    /// 单条详情；返回 (mod id, 目标语言, 视图)。
    pub fn unit_view(&self, unit_id: i64) -> Result<Option<(i64, String, UnitView)>> {
        let sql = format!(
            "SELECT u.id, r.id, r.source_path, u.key, u.source, t.text, {STATE_EXPR}, t.locked, t.doubt, t.origin, t.updated_at, b.text,
                    r.mod_id, r.target_lang
             FROM unit u JOIN resource r ON r.id = u.resource_id
             LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             LEFT JOIN baseline_text b ON b.unit_id = u.id
             WHERE u.id = ?1"
        );
        let mut st = self.conn.prepare(&sql)?;
        let mut rows = st.query([unit_id])?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        let (mut v, state) = view(r)?;
        v.status.state = State::parse(&state)
            .ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{state}`")))?;
        Ok(Some((r.get(12)?, r.get(13)?, v)))
    }

    /// 一条单元的变更历史（新的在前）。
    pub fn unit_history(&self, unit_id: i64, limit: usize) -> Result<Vec<HistoryRow>> {
        let mut st = self.conn.prepare(
            "SELECT at, kind, actor, old_text, new_text FROM event WHERE unit_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = st.query_map(rusqlite::params![unit_id, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// 同实体关联词条的轻量视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedUnit {
    pub unit_id: i64,
    pub resource_id: i64,
    pub resource: String,
    pub key: String,
    pub source: String,
    pub text: Option<String>,
}

/// 源文件相邻词条视图（Surrounding Strings，供筛选模式下还原上下文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeighborUnit {
    pub unit_id: i64,
    pub seq: i64,
    pub key: String,
    pub source: String,
    pub text: Option<String>,
    /// `true` 表示位于当前词条之前，`false` 表示位于之后。
    pub is_before: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcordanceHit {
    pub source: String,
    pub target: String,
    pub origin: String,
    pub mod_id: Option<i64>,
    pub mod_name: Option<String>,
    pub key: Option<String>,
    pub state: Option<String>,
}

fn escape_like(q: &str) -> String {
    let mut out = String::with_capacity(q.len() + 2);
    out.push('%');
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

impl Store {
    /// 按精确 key 集合（大小写不敏感）在同 mod 下查同实体关联词条（排除自身与已废弃条目）。
    pub fn find_units_by_keys(
        &self,
        mod_id: i64,
        exclude_unit_id: i64,
        keys_lower: &[String],
    ) -> Result<Vec<RelatedUnit>> {
        if keys_lower.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; keys_lower.len()].join(", ");
        let sql = format!(
            "SELECT u.id, r.id, r.source_path, u.key, u.source, t.text
             FROM unit u
             JOIN resource r ON r.id = u.resource_id
             LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             WHERE r.mod_id = ? AND u.id != ? AND u.obsolete = 0 AND unilang_fold(u.key) IN ({marks})
             ORDER BY r.source_path, u.seq"
        );
        let mut args: Vec<Value> = Vec::with_capacity(keys_lower.len() + 2);
        args.push(Value::Integer(mod_id));
        args.push(Value::Integer(exclude_unit_id));
        for k in keys_lower {
            args.push(Value::Text(fold_case(k)));
        }
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(args.iter()), |r| {
            Ok(RelatedUnit {
                unit_id: r.get(0)?,
                resource_id: r.get(1)?,
                resource: r.get(2)?,
                key: r.get(3)?,
                source: r.get(4)?,
                text: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 查询同一资源文件中当前词条前后各 `radius` 条有效相邻词条（按 `seq` 排序）。
    pub fn unit_neighbors(&self, unit_id: i64, radius: usize) -> Result<Vec<NeighborUnit>> {
        if radius == 0 {
            return Ok(Vec::new());
        }
        let Some((resource_id, my_seq)): Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT resource_id, seq FROM unit WHERE id = ?1",
                [unit_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        else {
            return Ok(Vec::new());
        };
        let lim = radius.min(10) as i64;
        let mut st = self.conn.prepare(
            "SELECT id, seq, key, source, text, is_before FROM (
                 SELECT u.id, u.seq, u.key, u.source, t.text, 1 AS is_before
                 FROM unit u
                 JOIN resource r ON r.id = u.resource_id
                 LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
                 WHERE u.resource_id = ?1 AND u.obsolete = 0 AND u.seq < ?2
                 ORDER BY u.seq DESC LIMIT ?3
             )
             UNION ALL
             SELECT id, seq, key, source, text, is_before FROM (
                 SELECT u.id, u.seq, u.key, u.source, t.text, 0 AS is_before
                 FROM unit u
                 JOIN resource r ON r.id = u.resource_id
                 LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
                 WHERE u.resource_id = ?1 AND u.obsolete = 0 AND u.seq > ?2
                 ORDER BY u.seq ASC LIMIT ?3
             )
             ORDER BY seq ASC",
        )?;
        let rows = st.query_map(rusqlite::params![resource_id, my_seq, lim], |r| {
            Ok(NeighborUnit {
                unit_id: r.get(0)?,
                seq: r.get(1)?,
                key: r.get(2)?,
                source: r.get(3)?,
                text: r.get(4)?,
                is_before: r.get::<_, i64>(5)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 语料库划词反查（Concordance）：同时检索当前项目已译条目与 TM 库，按本 Mod 优先、定稿/已校对优先去重返回。
    pub fn search_concordance(
        &self,
        query: &str,
        mod_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<ConcordanceHit>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let lim = limit.clamp(1, 100);
        let pat = escape_like(&fold_case(q));
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::<(String, String)>::new();

        // 1) 当前项目已译条目（本 Mod 优先，其次高状态）。
        // 去重必须在 LIMIT 之前：同一 (source, target) 在多个 mod/资源里重复出现很常见，
        // 先取 2×limit 行再在 Rust 里去重时，重复对占满取回行数会把后面的不同译法
        // 全部挡在外面（limit=10 时可能只返回 1 条）。用窗口函数按同一排序口径
        // 给每组重复对编号，只留排第一的那行（代表行与此前首见一致），再 LIMIT。
        // 排序末尾加 u.id 作确定性 tiebreak：同 mod_rank/state/updated_at 的行
        // 此前顺序未定义，代表行可能随查询计划漂移。
        let mut st = self.conn.prepare(
            "SELECT source, text, mod_id, mod_name, key, state FROM (
               SELECT u.source AS source, t.text AS text, r.mod_id AS mod_id,
                      m.name AS mod_name, u.key AS key, t.state AS state,
                      CASE WHEN ?2 IS NOT NULL AND r.mod_id = ?2 THEN 0 ELSE 1 END AS mod_rank,
                      CASE t.state WHEN 'final' THEN 0 WHEN 'reviewed' THEN 1 WHEN 'translated' THEN 2 ELSE 3 END AS state_rank,
                      t.updated_at AS updated_at, u.id AS unit_id,
                      ROW_NUMBER() OVER (
                        PARTITION BY u.source, t.text
                        ORDER BY
                          CASE WHEN ?2 IS NOT NULL AND r.mod_id = ?2 THEN 0 ELSE 1 END,
                          CASE t.state WHEN 'final' THEN 0 WHEN 'reviewed' THEN 1 WHEN 'translated' THEN 2 ELSE 3 END,
                          t.updated_at DESC, u.id
                      ) AS rn
               FROM unit u
               JOIN resource r ON r.id = u.resource_id
               JOIN mod m ON m.id = r.mod_id
               JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
               WHERE t.text IS NOT NULL AND trim(t.text) != ''
                 AND (unilang_fold(u.source) LIKE ?1 ESCAPE '\\' OR unilang_fold(t.text) LIKE ?1 ESCAPE '\\')
             ) WHERE rn = 1
             ORDER BY mod_rank, state_rank, updated_at DESC, unit_id
             LIMIT ?3",
        )?;
        let rows = st.query_map(rusqlite::params![pat, mod_id, lim as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (source, target, mid, mname, key, state) = row?;
            if seen.insert((source.clone(), target.clone())) {
                let origin = if mod_id == Some(mid) {
                    "current_mod"
                } else {
                    "other_mod"
                };
                out.push(ConcordanceHit {
                    source,
                    target,
                    origin: origin.into(),
                    mod_id: Some(mid),
                    mod_name: Some(mname),
                    key: Some(key),
                    state: Some(state),
                });
                if out.len() >= lim {
                    return Ok(out);
                }
            }
        }

        // 2) TM 翻译记忆库补充。同理先按 (source, target) 去重再 LIMIT：
        // TM 里同一对可因 game_id 不同存多行。取 lim 行足够——与上面已见集合
        // 相撞的至多 out.len() 对，剩下的仍能补满 lim（还差 lim - out.len() 条）。
        let mut st_tm = self.conn.prepare(
            "SELECT source, target, mod_name, key, quality FROM (
               SELECT source, target, mod_name, key, quality,
                      CASE quality WHEN 'final' THEN 0 WHEN 'reviewed' THEN 1 WHEN 'human' THEN 2 ELSE 3 END AS quality_rank,
                      updated_at, id,
                      ROW_NUMBER() OVER (
                        PARTITION BY source, target
                        ORDER BY
                          CASE quality WHEN 'final' THEN 0 WHEN 'reviewed' THEN 1 WHEN 'human' THEN 2 ELSE 3 END,
                          updated_at DESC, id
                      ) AS rn
               FROM tm_entry
               WHERE unilang_fold(source) LIKE ?1 ESCAPE '\\' OR unilang_fold(target) LIKE ?1 ESCAPE '\\'
             ) WHERE rn = 1
             ORDER BY quality_rank, updated_at DESC, id
             LIMIT ?2",
        )?;
        let tm_rows = st_tm.query_map(rusqlite::params![pat, lim as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in tm_rows {
            let (source, target, mod_name, key, quality) = row?;
            if seen.insert((source.clone(), target.clone())) {
                out.push(ConcordanceHit {
                    source,
                    target,
                    origin: "tm".into(),
                    mod_id: None,
                    mod_name,
                    key,
                    state: Some(quality),
                });
                if out.len() >= lim {
                    break;
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unilang_core::{Event, Origin};

    #[test]
    fn filter_search_and_page() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "json", "en.json", "zh.json", "en", "zh")
            .unwrap();
        for i in 0..30 {
            let id = s
                .insert_unit(r, i, &format!("k{i}"), &format!("Source {i}"), "h")
                .unwrap();
            if i % 3 == 0 {
                let st = Status::NEW.apply(Event::Import).unwrap();
                s.put_translation(
                    id,
                    "zh",
                    Some(&format!("译文{i}")),
                    st,
                    Some(Origin::Import),
                )
                .unwrap();
            }
        }
        let all = s
            .browse_units(
                m,
                &UnitFilter {
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!((all.total, all.items.len()), (30, 10));
        assert_eq!(all.items[0].key, "k0");
        let page2 = s
            .browse_units(
                m,
                &UnitFilter {
                    limit: 10,
                    offset: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(page2.items[0].key, "k10");
        let untr = s
            .browse_units(
                m,
                &UnitFilter {
                    states: vec![State::Untranslated],
                    limit: 100,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(untr.total, 20);
        let q = s
            .browse_units(
                m,
                &UnitFilter {
                    query: Some("译文1".into()),
                    limit: 100,
                    ..Default::default()
                },
            )
            .unwrap();
        let keys: Vec<_> = q.items.iter().map(|v| v.key.as_str()).collect();
        assert_eq!(keys, vec!["k12", "k15", "k18"]);
        let (mid, lang, v) = s.unit_view(all.items[0].unit_id).unwrap().unwrap();
        assert_eq!(
            (mid, lang.as_str(), v.status.state),
            (m, "zh", State::Translated)
        );
        let hits = s.search_concordance("Source 1", Some(m), 10).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].origin, "current_mod");
    }

    #[test]
    fn fts5_search_and_cursor_pagination_10k_units() {
        let mut s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "BigMod", "/big").unwrap();
        let r = s
            .upsert_resource(m, 0, "xml", "en.xml", "zh.xml", "en", "zh")
            .unwrap();
        // 在单事务内写入 10,000 条词条模拟超大型 Mod。
        s.with_tx(|tx| -> crate::Result<()> {
            for i in 0..10_000 {
                let src = if i == 9_876 {
                    "Quantum Flux Capacitor MK-IV"
                } else {
                    "Standard Submarine Hull Plate"
                };
                let id = tx.insert_unit(r, i, &format!("item.{i:05}"), src, "h")?;
                if i == 9_876 {
                    let st = Status::NEW.apply(Event::Import).unwrap();
                    tx.put_translation(
                        id,
                        "zh",
                        Some("量子通量电容器四型"),
                        st,
                        Some(Origin::Import),
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();

        // 1) FTS5 trigram 原文子串搜索（大小写不敏感）
        let hit = s
            .browse_units(
                m,
                &UnitFilter {
                    query: Some("flux capacitor".into()),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hit.total, 1);
        assert_eq!(hit.items[0].key, "item.09876");

        // 2) FTS5 trigram 中文译文搜索
        let hit_zh = s
            .browse_units(
                m,
                &UnitFilter {
                    query: Some("通量电容器".into()),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hit_zh.total, 1);
        assert_eq!(hit_zh.items[0].key, "item.09876");

        // 3) 短词（<3 字符）自动回退 instr 子串匹配
        let hit_short = s
            .browse_units(
                m,
                &UnitFilter {
                    query: Some("量子".into()),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(hit_short.total, 1);

        // 4) 游标分页连续续读：第 1 页 → 第 2 页无重复无漏行
        let p1 = s
            .browse_units(
                m,
                &UnitFilter {
                    limit: 50,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p1.total, 10_000);
        assert_eq!(p1.items.len(), 50);
        let cur1 = UnitCursor::decode(p1.next_cursor.as_deref().unwrap()).unwrap();
        let p2 = s
            .browse_units(
                m,
                &UnitFilter {
                    limit: 50,
                    after: Some(cur1),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(p2.total, 10_000);
        assert_eq!(p2.items.len(), 50);
        assert_eq!(p1.items[49].key, "item.00049");
        assert_eq!(p2.items[0].key, "item.00050");
    }

    #[test]
    fn fts_search_only_matches_target_language_translation() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "json", "en.json", "zh.json", "en", "zh")
            .unwrap();
        let id = s.insert_unit(r, 0, "k1", "Quantum flux", "h").unwrap();
        let st = Status::NEW.apply(Event::Import).unwrap();
        s.put_translation(id, "zh", Some("量子通量"), st, Some(Origin::Import))
            .unwrap();
        s.put_translation(
            id,
            "ja",
            Some("量子フラックス"),
            st,
            Some(Origin::Import),
        )
        .unwrap();
        let search = |q: &str| {
            s.browse_units(
                m,
                &UnitFilter {
                    query: Some(q.into()),
                    limit: 100,
                    ..Default::default()
                },
            )
            .unwrap()
            .total
        };
        // 其他语言译文：FTS 路径（≥3 字符）与短词路径都不得命中。
        assert_eq!(search("フラックス"), 0);
        assert_eq!(search("フラ"), 0);
        // 健康对照：目标语言译文与原文仍可搜到。
        assert_eq!(search("量子通量"), 1);
        assert_eq!(search("量子"), 1);
        assert_eq!(search("Quantum"), 1);
    }

    #[test]
    fn unicode_case_insensitive_search_all_paths() {
        // SQLite lower()/LIKE 只折 ASCII：修复前 browse 短词路径
        // （én 查 Énergie）、concordance（énergie）与按 key 查关联
        // （énergiekey）全部零命中，而 ≥3 字符的 FTS 路径能命中。
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "json", "en.json", "zh.json", "en", "zh")
            .unwrap();
        let rows = [
            ("ÉnergieKey", "Énergie core", "能源核心"),
            ("Äpfel", "Äpfel Kuchen", "苹果蛋糕"),
            ("ΟΔΟΣ", "ΟΔΟΣ road", "道路"),
            ("Power", "Power Core", "动力核心"),
        ];
        let mut ids = Vec::new();
        for (i, (k, src, tgt)) in rows.iter().enumerate() {
            let id = s.insert_unit(r, i as i64, k, src, "h").unwrap();
            let st = Status::NEW.apply(Event::Import).unwrap();
            s.put_translation(id, "zh", Some(tgt), st, Some(Origin::Import))
                .unwrap();
            ids.push(id);
        }
        let browse = |q: &str| {
            s.browse_units(
                m,
                &UnitFilter {
                    query: Some(q.into()),
                    limit: 100,
                    ..Default::default()
                },
            )
            .unwrap()
            .total
        };
        // 短词（instr 路径）与长词（FTS 路径）口径一致，法/德/希三类。
        for q in ["én", "éne", "ÉN", "äp", "äpf", "οδο", "οδοσ", "po", "pow"] {
            assert_eq!(browse(q), 1, "browse {q}");
        }
        // 健康对照：中文与不存在的词不变。
        assert_eq!(browse("能源"), 1);
        assert_eq!(browse("不存在"), 0);
        // concordance 的 LIKE 路径同口径。
        for q in ["énergie", "äpfel", "οδοσ", "power"] {
            assert_eq!(s.search_concordance(q, Some(m), 10).unwrap().len(), 1, "concordance {q}");
        }
        // 按 key 查关联同口径（排除自身，查第一条）。
        let rel = s
            .find_units_by_keys(m, ids[3], &["énergiekey".to_owned()])
            .unwrap();
        assert_eq!(rel.len(), 1);
        assert_eq!(rel[0].key, "ÉnergieKey");
    }

    #[test]
    fn backup_to_creates_valid_snapshot() {
        let dir =
            std::env::temp_dir().join(format!("unilang-store-backup-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("main.db");
        let snap_path = dir.join("snap.db");
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(&snap_path);

        let s = Store::open(&db_path).unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "xml", "en.xml", "zh.xml", "en", "zh")
            .unwrap();
        s.insert_unit(r, 0, "k1", "Hello", "h").unwrap();
        s.backup_to(&snap_path).unwrap();

        let snap = Store::open_readonly(&snap_path).unwrap();
        assert_eq!(snap.db_stats().unwrap(), (1, 1, 0));

        drop(snap);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concordance_dedup_happens_before_limit() {
        // 同一 (source, target) 重复很多次时，去重必须在 LIMIT 之前：
        // 此前先取 2×limit 行再去重，25 个重复对排在前面会把后面的
        // 不同译法全部挡住，limit=10 只返回 1 条。
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "xml", "en.xml", "zh.xml", "en", "zh")
            .unwrap();
        let st = Status::NEW
            .apply(Event::Import)
            .unwrap()
            .apply(Event::Review)
            .unwrap()
            .apply(Event::Finalize)
            .unwrap();
        let mut seq = 0;
        let mut add = |source: &str, target: &str| {
            let id = s
                .insert_unit(r, seq, &format!("k{seq}"), source, "h")
                .unwrap();
            seq += 1;
            s.put_translation(id, "zh", Some(target), st, Some(Origin::Import))
                .unwrap();
        };
        for _ in 0..25 {
            add("flux capacitor", "通量电容器");
        }
        for i in 0..10 {
            add(&format!("flux variant {i}"), &format!("变体{i}"));
        }
        let hits = s.search_concordance("flux", Some(m), 10).unwrap();
        assert_eq!(hits.len(), 10, "重复对不得饿死后面的不同译法：{hits:?}");
        assert_eq!(
            hits.iter()
                .filter(|h| h.source == "flux capacitor")
                .count(),
            1,
            "重复对只出现一次"
        );
        // 健康对照：limit 大于不同对数时全部返回（1 + 10）。
        let all = s.search_concordance("flux", Some(m), 100).unwrap();
        assert_eq!(all.len(), 11);

        // TM 段同理：同一对按 game_id 存多行时不得占满取回行数。
        for i in 0..25 {
            s.tm_upsert(&crate::TmNew {
                source_lang: "en",
                target_lang: "zh",
                source: "warp drive",
                norm: "warp drive",
                norm_hash: "warp",
                target: "曲速引擎",
                game_id: &format!("g{i}"),
                mod_name: Some("M"),
                key: Some("k"),
                quality: "final",
                origin: "import",
            })
            .unwrap();
        }
        for i in 0..10 {
            let src = format!("warp variant {i}");
            s.tm_upsert(&crate::TmNew {
                source_lang: "en",
                target_lang: "zh",
                source: &src,
                norm: &src,
                norm_hash: &format!("warp{i}"),
                target: &format!("曲速变体{i}"),
                game_id: "g",
                mod_name: Some("M"),
                key: Some("k"),
                quality: "final",
                origin: "import",
            })
            .unwrap();
        }
        let tm_hits = s.search_concordance("warp", Some(m), 10).unwrap();
        assert_eq!(tm_hits.len(), 10, "TM 重复对不得饿死不同译法：{tm_hits:?}");
        assert!(tm_hits.iter().all(|h| h.origin == "tm"));
        assert_eq!(
            tm_hits
                .iter()
                .filter(|h| h.source == "warp drive")
                .count(),
            1
        );
    }
}
