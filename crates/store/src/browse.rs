//! 给界面用的查询：按 mod 浏览条目（筛选、搜索、分页）、取单条详情。

use rusqlite::params_from_iter;
use rusqlite::types::Value;
use unilang_core::{State, Status};

use crate::{Result, Store, StoreError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitFilter {
    /// 只看这些状态；空表示不限。
    pub states: Vec<State>,
    pub doubt_only: bool,
    /// 在原文、译文、key 里做子串搜索（大小写不敏感）。
    pub query: Option<String>,
    pub resource_id: Option<i64>,
    pub offset: usize,
    pub limit: usize,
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
            wh.push("(instr(lower(u.source), lower(?)) > 0 OR instr(lower(COALESCE(t.text, '')), lower(?)) > 0 OR instr(lower(u.key), lower(?)) > 0)".into());
            for _ in 0..3 {
                args.push(Value::Text(q.to_owned()));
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
        let mut page_args = args.clone();
        // limit = 0：不分页（调用方要在内存里再筛选时用）。
        page_args.push(Value::Integer(if f.limit == 0 {
            -1
        } else {
            f.limit.clamp(1, 500) as i64
        }));
        page_args.push(Value::Integer(f.offset as i64));
        let sql = format!(
            "SELECT u.id, r.id, r.source_path, u.key, u.source, t.text, {STATE_EXPR}, t.locked, t.doubt, t.origin, t.updated_at, b.text
             {from} WHERE {cond} ORDER BY r.source_path, u.seq LIMIT ? OFFSET ?"
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(params_from_iter(page_args.iter()), view)?;
        let mut items = Vec::new();
        for row in rows {
            let (mut v, state) = row?;
            v.status.state = State::parse(&state)
                .ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{state}`")))?;
            items.push(v);
        }
        Ok(UnitPage {
            total: total as usize,
            items,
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
    }
}
