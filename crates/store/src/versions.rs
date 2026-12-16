//! 参考版本：只读的整套译文，按条目存。

use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, now};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRow {
    pub id: i64,
    pub mod_id: i64,
    pub name: String,
    pub kind: String,
    pub source_path: Option<String>,
    pub fingerprint: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub count: u64,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<VersionRow> {
    Ok(VersionRow {
        id: r.get(0)?,
        mod_id: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        source_path: r.get(4)?,
        fingerprint: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        count: r.get::<_, i64>(8)? as u64,
    })
}

const SELECT: &str = "SELECT v.id, v.mod_id, v.name, v.kind, v.source_path, v.fingerprint, v.created_at, v.updated_at,
        (SELECT COUNT(*) FROM version_text t WHERE t.version_id = v.id) FROM version v";

impl Store {
    pub fn versions(&self, mod_id: i64) -> Result<Vec<VersionRow>> {
        let mut st = self
            .conn
            .prepare(&format!("{SELECT} WHERE v.mod_id = ?1 ORDER BY v.id"))?;
        let rows = st.query_map([mod_id], row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn version(&self, id: i64) -> Result<Option<VersionRow>> {
        Ok(self
            .conn
            .query_row(&format!("{SELECT} WHERE v.id = ?1"), [id], row)
            .optional()?)
    }

    pub fn add_version(
        &self,
        mod_id: i64,
        name: &str,
        kind: &str,
        source_path: Option<&str>,
        fingerprint: Option<&str>,
    ) -> Result<i64> {
        let t = now();
        self.conn.execute(
            "INSERT INTO version(mod_id, name, kind, source_path, fingerprint, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![mod_id, name, kind, source_path, fingerprint, t],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// 整体替换一个版本的内容（重新读取时用）。
    pub fn set_version_texts(
        &self,
        id: i64,
        texts: &[(i64, String)],
        fingerprint: Option<&str>,
    ) -> Result<()> {
        // 先删后插整体替换：中途失败（条目已被删导致外键冲突等）时
        // 旧版本内容与指纹必须原样保留，不能删成空版本。
        self.atomic(|s| {
            s.conn
                .execute("DELETE FROM version_text WHERE version_id = ?1", [id])?;
            let mut st = s.conn.prepare_cached(
                "INSERT OR REPLACE INTO version_text(version_id, unit_id, text) VALUES (?1, ?2, ?3)",
            )?;
            for (u, t) in texts {
                st.execute(params![id, u, t])?;
            }
            drop(st);
            s.conn.execute(
                "UPDATE version SET updated_at = ?2, fingerprint = COALESCE(?3, fingerprint) WHERE id = ?1",
                params![id, now(), fingerprint],
            )?;
            Ok(())
        })
    }

    pub fn rename_version(&self, id: i64, name: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE version SET name = ?2 WHERE id = ?1",
            params![id, name],
        )? > 0)
    }

    pub fn delete_version(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM version WHERE id = ?1", [id])?
            > 0)
    }

    /// 一个版本的全部译文：unit_id → 文本。
    pub fn version_texts(&self, id: i64) -> Result<HashMap<i64, String>> {
        let mut st = self
            .conn
            .prepare("SELECT unit_id, text FROM version_text WHERE version_id = ?1")?;
        let rows = st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// 一条在所有版本里的译文：(版本 id, 名字, 文本)。
    pub fn unit_versions(&self, unit_id: i64) -> Result<Vec<(i64, String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT v.id, v.name, t.text FROM version_text t JOIN version v ON v.id = t.version_id
             WHERE t.unit_id = ?1 ORDER BY v.id",
        )?;
        let rows = st.query_map([unit_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// mod 自带译文（基线）的全部内容。
    pub fn mod_baselines(&self, mod_id: i64) -> Result<HashMap<i64, String>> {
        let mut st = self.conn.prepare(
            "SELECT b.unit_id, b.text FROM baseline_text b JOIN unit u ON u.id = b.unit_id
             JOIN resource r ON r.id = u.resource_id WHERE r.mod_id = ?1",
        )?;
        let rows = st.query_map([mod_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_crud() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let id = s
            .add_version(m, "小王版", "import", Some("/x.xml"), Some("1:2"))
            .unwrap();
        assert_eq!(s.versions(m).unwrap()[0].count, 0);
        assert!(s.rename_version(id, "小王 v2").unwrap());
        assert_eq!(s.version(id).unwrap().unwrap().name, "小王 v2");
        assert!(s.version_texts(id).unwrap().is_empty());
        assert!(s.delete_version(id).unwrap());
    }

    #[test]
    fn failed_replace_keeps_old_version_texts() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        let r = s
            .upsert_resource(m, 0, "json", "en.json", "zh.json", "en", "zh")
            .unwrap();
        let u = s.insert_unit(r, 0, "a", "A", "h1").unwrap();
        let id = s.add_version(m, "v", "import", None, Some("fp1")).unwrap();
        s.set_version_texts(id, &[(u, "甲".into())], Some("fp1"))
            .unwrap();
        // 第二条引用不存在的 unit：外键冲突发生在 DELETE 之后，
        // 旧内容与指纹都应原样保留。
        let bad = s.set_version_texts(
            id,
            &[(u, "乙".into()), (999_999, "丙".into())],
            Some("fp2"),
        );
        assert!(bad.is_err());
        assert_eq!(
            s.version_texts(id).unwrap().get(&u).map(String::as_str),
            Some("甲")
        );
        assert_eq!(
            s.version(id).unwrap().unwrap().fingerprint.as_deref(),
            Some("fp1")
        );
        assert!(s.versions(m).unwrap().is_empty());
    }
}
