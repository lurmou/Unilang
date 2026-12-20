//! 基线、工作副本、交稿记录、同原文条目。

use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, now};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryUnit {
    pub unit_id: i64,
    pub key: String,
    pub source: String,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    pub id: i64,
    pub at: i64,
    pub note: Option<String>,
    pub units: Vec<DeliveryUnit>,
}

/// 同一游戏里原文完全相同的另一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sibling {
    pub unit_id: i64,
    pub mod_id: i64,
    pub mod_name: String,
    pub key: String,
    pub text: Option<String>,
    pub locked: bool,
}

impl Store {
    pub fn find_mod(&self, game_id: &str, root: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM mod WHERE game_id = ?1 AND root = ?2",
                params![game_id, root],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_working_path(&self, resource_id: i64, path: Option<&str>) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE resource SET working_path = ?2 WHERE id = ?1",
            params![resource_id, path],
        )? > 0)
    }

    /// 清掉一个资源里「从文件导入、未锁定、未校对」的译文，记一条资源级事件。返回清掉的条数。
    pub fn reset_imported(&self, resource_id: i64, lang: &str, reason: &str) -> Result<usize> {
        // 清译文与记事件必须同进退：只清不记会让审计链断一截。
        self.atomic(|s| {
            let n = s.conn.execute(
                "UPDATE translation SET text = NULL, state = 'untranslated', origin = NULL, updated_at = ?3
                 WHERE lang = ?2 AND origin = 'import' AND locked = 0 AND state IN ('translated', 'needs_review')
                   AND unit_id IN (SELECT id FROM unit WHERE resource_id = ?1)",
                params![resource_id, lang, now()],
            )?;
            s.conn.execute(
                "INSERT INTO event(at, unit_id, lang, kind, actor, old_text, new_text) VALUES (?1, NULL, ?2, ?3, 'layers', ?4, NULL)",
                params![now(), lang, reason, format!("resource {resource_id}: reset {n}")],
            )?;
            Ok(n)
        })
    }

    pub fn put_baseline(&self, unit_id: i64, text: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO baseline_text(unit_id, text, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(unit_id) DO UPDATE SET text = excluded.text, updated_at = excluded.updated_at
                 WHERE baseline_text.text <> excluded.text",
            )?
            .execute(params![unit_id, text, now()])?;
        Ok(())
    }

    pub fn clear_baseline(&self, unit_id: i64) -> Result<()> {
        self.conn
            .prepare_cached("DELETE FROM baseline_text WHERE unit_id = ?1")?
            .execute([unit_id])?;
        Ok(())
    }

    /// 一个资源里有基线的条目数。
    pub fn baseline_count(&self, resource_id: i64) -> Result<u64> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM baseline_text b JOIN unit u ON u.id = b.unit_id WHERE u.resource_id = ?1",
            [resource_id],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn baselines(&self, resource_id: i64) -> Result<HashMap<i64, String>> {
        let mut st = self
            .conn
            .prepare("SELECT b.unit_id, b.text FROM baseline_text b JOIN unit u ON u.id = b.unit_id WHERE u.resource_id = ?1")?;
        let rows = st.query_map([resource_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn replace_orphans(&self, resource_id: i64, orphans: &[(String, String)]) -> Result<()> {
        // 先删后插：中途失败不能把旧孤儿表删成半截。
        self.atomic(|s| {
            s.conn.execute(
                "DELETE FROM baseline_orphan WHERE resource_id = ?1",
                [resource_id],
            )?;
            let mut st = s.conn.prepare_cached(
                "INSERT OR REPLACE INTO baseline_orphan(resource_id, key, text) VALUES (?1, ?2, ?3)",
            )?;
            for (k, t) in orphans {
                st.execute(params![resource_id, k, t])?;
            }
            Ok(())
        })
    }

    pub fn orphans(&self, resource_id: i64) -> Result<Vec<(String, String)>> {
        let mut st = self
            .conn
            .prepare("SELECT key, text FROM baseline_orphan WHERE resource_id = ?1 ORDER BY key")?;
        let rows = st.query_map([resource_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_delivery(
        &self,
        mod_id: i64,
        note: Option<&str>,
        units: &[DeliveryUnit],
    ) -> Result<i64> {
        // 交稿快照必须整批落库：半成品会成为 last_delivery，
        // 之后「与上次交稿对照」拿缺条目的快照当完整基线。
        self.atomic(|s| {
            s.conn.execute(
                "INSERT INTO delivery(mod_id, at, note) VALUES (?1, ?2, ?3)",
                params![mod_id, now(), note],
            )?;
            let id = s.conn.last_insert_rowid();
            let mut st = s
                .conn
                .prepare_cached("INSERT INTO delivery_unit(delivery_id, unit_id, key, source, text) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for u in units {
                st.execute(params![id, u.unit_id, u.key, u.source, u.text])?;
            }
            Ok(id)
        })
    }

    pub fn last_delivery(&self, mod_id: i64) -> Result<Option<Delivery>> {
        let head: Option<(i64, i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT id, at, note FROM delivery WHERE mod_id = ?1 ORDER BY id DESC LIMIT 1",
                [mod_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((id, at, note)) = head else {
            return Ok(None);
        };
        let mut st = self.conn.prepare(
            "SELECT unit_id, key, source, text FROM delivery_unit WHERE delivery_id = ?1",
        )?;
        let units = st
            .query_map([id], |r| {
                Ok(DeliveryUnit {
                    unit_id: r.get(0)?,
                    key: r.get(1)?,
                    source: r.get(2)?,
                    text: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(Delivery {
            id,
            at,
            note,
            units,
        }))
    }

    /// 同一游戏、同一语言对里原文完全相同的其他有效条目。
    ///
    /// 语言对必须两侧都对齐：只对齐 target_lang 时，另一源语言里恰好
    /// 同形的原文（如英文 Gift=礼物、德文 Gift=毒药）会被当成同原文
    /// 条目，同步译文会把译文写进错误语言的条目并锁定。标签写法
    /// （en/en_us、zh/zh_cn）按 canonical 归一后比较，与 TM 口径一致；
    /// 故语言过滤在 Rust 侧做，limit 在过滤后截断。
    pub fn siblings(&self, unit_id: i64, limit: usize) -> Result<Vec<Sibling>> {
        let mut st = self.conn.prepare(
            "SELECT u2.id, m2.id, m2.name, u2.key, t2.text, COALESCE(t2.locked, 0),
                    r.source_lang, r.target_lang, r2.source_lang, r2.target_lang
             FROM unit u
             JOIN resource r ON r.id = u.resource_id
             JOIN mod m ON m.id = r.mod_id
             JOIN unit u2 ON u2.source = u.source AND u2.id <> u.id AND u2.obsolete = 0
             JOIN resource r2 ON r2.id = u2.resource_id
             JOIN mod m2 ON m2.id = r2.mod_id AND m2.game_id = m.game_id
             LEFT JOIN translation t2 ON t2.unit_id = u2.id AND t2.lang = r2.target_lang
             WHERE u.id = ?1
             ORDER BY (m2.id = m.id) DESC, u2.key",
        )?;
        let rows = st.query_map([unit_id], |r| {
            Ok((
                Sibling {
                    unit_id: r.get(0)?,
                    mod_id: r.get(1)?,
                    mod_name: r.get(2)?,
                    key: r.get(3)?,
                    text: r.get(4)?,
                    locked: r.get::<_, i64>(5)? != 0,
                },
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (sib, sl, tl, sl2, tl2) = row?;
            if unilang_core::lang::canonical(&sl) == unilang_core::lang::canonical(&sl2)
                && unilang_core::lang::canonical(&tl) == unilang_core::lang::canonical(&tl2)
            {
                out.push(sib);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// 忽略（或恢复）某条的某个检查项。忽略时记下当前原文哈希。
    pub fn set_qa_ignored(&self, unit_id: i64, kind: &str, on: bool) -> Result<bool> {
        if on {
            Ok(self.conn.execute(
                "INSERT INTO qa_ignore(unit_id, kind, source_hash, at)
                 SELECT id, ?2, source_hash, ?3 FROM unit WHERE id = ?1
                 ON CONFLICT(unit_id, kind) DO UPDATE SET source_hash = excluded.source_hash, at = excluded.at",
                params![unit_id, kind, now()],
            )? > 0)
        } else {
            Ok(self.conn.execute(
                "DELETE FROM qa_ignore WHERE unit_id = ?1 AND kind = ?2",
                params![unit_id, kind],
            )? > 0)
        }
    }

    /// 一个 mod 里仍然有效（原文没变）的忽略：unit_id → 检查项。
    pub fn qa_ignored_for_mod(&self, mod_id: i64) -> Result<HashMap<i64, Vec<String>>> {
        let mut st = self.conn.prepare(
            "SELECT q.unit_id, q.kind FROM qa_ignore q
             JOIN unit u ON u.id = q.unit_id AND u.source_hash = q.source_hash
             JOIN resource r ON r.id = u.resource_id WHERE r.mod_id = ?1",
        )?;
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        for row in st.query_map([mod_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (u, k) = row?;
            out.entry(u).or_default().push(k);
        }
        Ok(out)
    }

    pub fn qa_ignored(&self, unit_id: i64) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT q.kind FROM qa_ignore q JOIN unit u ON u.id = q.unit_id AND u.source_hash = q.source_hash WHERE q.unit_id = ?1",
        )?;
        let rows = st.query_map([unit_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 最近一次原文变化：（旧英文，新英文）。
    pub fn last_source_change(&self, unit_id: i64) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT old_text, new_text FROM event WHERE unit_id = ?1 AND kind = 'source_changed'
                 AND old_text IS NOT NULL AND new_text IS NOT NULL ORDER BY id DESC LIMIT 1",
                [unit_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(unit_id: i64) -> DeliveryUnit {
        DeliveryUnit {
            unit_id,
            key: format!("k{unit_id}"),
            source: "S".into(),
            text: Some("译".into()),
        }
    }

    #[test]
    fn failed_delivery_leaves_no_partial_snapshot() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let good = s.add_delivery(m, None, &[unit(1), unit(2)]).unwrap();
        // 重复 unit_id 在第三行撞主键：整批回滚，
        // last_delivery 仍是上一份完整快照，而不是两条的半成品。
        let bad = s.add_delivery(m, None, &[unit(3), unit(4), unit(3)]);
        assert!(bad.is_err());
        let last = s.last_delivery(m).unwrap().unwrap();
        assert_eq!(last.id, good);
        assert_eq!(last.units.len(), 2);
    }

    #[test]
    fn siblings_require_same_language_pair() {
        // 同游戏同原文：源语言不同（de 的 Gift）不是同原文条目，
        // 同步译文不能写进去；标签异写法（en_us/zh_cn）是同一语言对，
        // 不能被排除；目标语言不同同样排除。健康形态（en/zh）照常返回。
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let mk = |name: &str, sl: &str, tl: &str| {
            let m = s.upsert_mod("g", name, &format!("/{name}")).unwrap();
            let r = s
                .upsert_resource(m, 0, "json", "src.json", "tgt.json", sl, tl)
                .unwrap();
            s.insert_unit(r, 0, "k", "Gift", "h").unwrap()
        };
        let me = mk("M1", "en", "zh");
        let de = mk("M2", "de", "zh");
        let variant = mk("M3", "en_us", "zh_cn");
        let other_target = mk("M4", "en", "ja");
        let same = mk("M5", "en", "zh");
        let ids: Vec<i64> = s
            .siblings(me, 30)
            .unwrap()
            .into_iter()
            .map(|x| x.unit_id)
            .collect();
        assert!(!ids.contains(&de), "源语言不同不能算同原文：{ids:?}");
        assert!(!ids.contains(&other_target), "目标语言不同不能算：{ids:?}");
        assert!(ids.contains(&variant), "标签异写法应算同一语言对：{ids:?}");
        assert!(ids.contains(&same), "健康形态照常返回：{ids:?}");
        // limit 在语言过滤后截断：排在前面的异语言条目不占名额。
        assert_eq!(s.siblings(me, 1).unwrap().len(), 1);
    }
}
