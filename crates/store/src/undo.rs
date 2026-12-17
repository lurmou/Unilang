//! 批量操作的撤销：改之前把译文与状态整行存下，撤销时原样写回。

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, now};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoBatch {
    pub id: i64,
    pub mod_id: i64,
    pub at: i64,
    pub label: String,
    pub undone: bool,
    pub units: usize,
}

/// （条目，语言，译文，状态，来源，锁定，疑问）
type UndoRow = (
    i64,
    String,
    Option<String>,
    String,
    Option<String>,
    i64,
    i64,
);

impl Store {
    pub fn undo_begin(&self, mod_id: i64, label: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO undo_batch(mod_id, at, label) VALUES (?1, ?2, ?3)",
            params![mod_id, now(), label],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 记下一条改之前的样子（没有译文行时记成未翻译）。
    pub fn undo_snapshot(&self, batch: i64, unit_id: i64, lang: &str) -> Result<()> {
        let cur = self.translation(unit_id, lang)?;
        let (text, state, origin, locked, doubt) = match &cur {
            Some(t) => (
                t.text.clone(),
                t.status.state.as_str(),
                t.origin.clone(),
                t.status.locked,
                t.status.doubt,
            ),
            None => (None, "untranslated", None, false, false),
        };
        self.conn
            .prepare_cached(
                "INSERT OR IGNORE INTO undo_unit(batch_id, unit_id, lang, text, state, origin, locked, doubt)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![batch, unit_id, lang, text, state, origin, locked as i64, doubt as i64])?;
        Ok(())
    }

    pub fn undo_discard(&self, batch: i64, unit_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM undo_unit WHERE batch_id = ?1 AND unit_id = ?2",
            params![batch, unit_id],
        )?;
        Ok(())
    }

    /// 删掉一条快照都没有的空批次（整批都跳过时不留 0 条的撤销记录）；有快照时不动。
    pub fn undo_delete_if_empty(&self, batch: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM undo_batch WHERE id = ?1
             AND NOT EXISTS (SELECT 1 FROM undo_unit WHERE batch_id = ?1)",
            params![batch],
        )?;
        Ok(())
    }

    pub fn undo_batch(&self, batch: i64) -> Result<Option<UndoBatch>> {
        Ok(self
            .conn
            .query_row(
                "SELECT b.id, b.mod_id, b.at, b.label, b.undone, (SELECT COUNT(*) FROM undo_unit u WHERE u.batch_id = b.id)
                 FROM undo_batch b WHERE b.id = ?1",
                [batch],
                |r| {
                    Ok(UndoBatch {
                        id: r.get(0)?,
                        mod_id: r.get(1)?,
                        at: r.get(2)?,
                        label: r.get(3)?,
                        undone: r.get::<_, i64>(4)? != 0,
                        units: r.get::<_, i64>(5)? as usize,
                    })
                },
            )
            .optional()?)
    }

    /// 撤销一整批：逐条写回，记事件。返回写回的条数。已撤销过的批次返回 0。
    pub fn undo_apply(&mut self, batch: i64, actor: &str) -> Result<usize> {
        let Some(b) = self.undo_batch(batch)? else {
            return Ok(0);
        };
        if b.undone {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let rows: Vec<UndoRow> = {
            let mut st = tx.prepare("SELECT unit_id, lang, text, state, origin, locked, doubt FROM undo_unit WHERE batch_id = ?1")?;
            st.query_map([batch], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        for (unit, lang, text, state, origin, locked, doubt) in &rows {
            let old: Option<String> = tx
                .query_row(
                    "SELECT text FROM translation WHERE unit_id = ?1 AND lang = ?2",
                    params![unit, lang],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            tx.execute(
                "INSERT INTO translation(unit_id, lang, text, state, origin, locked, doubt, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(unit_id, lang) DO UPDATE SET text = excluded.text, state = excluded.state,
                   origin = excluded.origin, locked = excluded.locked, doubt = excluded.doubt, updated_at = excluded.updated_at",
                params![unit, lang, text, state, origin, locked, doubt, now()],
            )?;
            tx.execute(
                "INSERT INTO event(at, unit_id, lang, kind, actor, old_text, new_text) VALUES (?1, ?2, ?3, 'undo', ?4, ?5, ?6)",
                params![now(), unit, lang, actor, old, text],
            )?;
        }
        tx.execute("UPDATE undo_batch SET undone = 1 WHERE id = ?1", [batch])?;
        tx.commit()?;
        Ok(rows.len())
    }
}
