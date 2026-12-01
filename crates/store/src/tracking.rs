//! 维护引擎的存储：mod 来源、版本历史、发布记录。

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, now};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModSource {
    pub mod_id: i64,
    pub workshop_id: Option<u64>,
    pub appid: Option<u32>,
    pub title: Option<String>,
    pub local_time_updated: Option<i64>,
    pub remote_time_updated: Option<i64>,
    pub remote_missing: bool,
    pub fingerprint: Option<String>,
    pub last_checked: Option<i64>,
}

impl ModSource {
    /// 远程有比本地更新的版本（Steam 还没下载）。
    pub fn remote_newer(&self) -> bool {
        matches!((self.remote_time_updated, self.local_time_updated), (Some(r), Some(l)) if r > l)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModVersion {
    pub id: i64,
    pub fingerprint: String,
    pub time_updated: Option<i64>,
    pub detected_at: i64,
    pub added: i64,
    pub changed: i64,
    pub removed: i64,
}

impl Store {
    pub fn mod_source(&self, mod_id: i64) -> Result<Option<ModSource>> {
        Ok(self
            .conn
            .query_row(
                "SELECT mod_id, workshop_id, appid, title, local_time_updated, remote_time_updated,
                        remote_missing, fingerprint, last_checked
                 FROM mod_source WHERE mod_id = ?1",
                [mod_id],
                |r| {
                    Ok(ModSource {
                        mod_id: r.get(0)?,
                        workshop_id: r.get::<_, Option<i64>>(1)?.map(|v| v as u64),
                        appid: r.get::<_, Option<i64>>(2)?.map(|v| v as u32),
                        title: r.get(3)?,
                        local_time_updated: r.get(4)?,
                        remote_time_updated: r.get(5)?,
                        remote_missing: r.get::<_, i64>(6)? != 0,
                        fingerprint: r.get(7)?,
                        last_checked: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// 整行写入（不存在则插入）。
    pub fn put_mod_source(&self, s: &ModSource) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mod_source(mod_id, workshop_id, appid, title, local_time_updated, remote_time_updated,
                                    remote_missing, fingerprint, last_checked)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(mod_id) DO UPDATE SET
               workshop_id = excluded.workshop_id, appid = excluded.appid, title = excluded.title,
               local_time_updated = excluded.local_time_updated, remote_time_updated = excluded.remote_time_updated,
               remote_missing = excluded.remote_missing, fingerprint = excluded.fingerprint,
               last_checked = excluded.last_checked",
            params![
                s.mod_id,
                s.workshop_id.map(|v| v as i64),
                s.appid.map(|v| v as i64),
                s.title,
                s.local_time_updated,
                s.remote_time_updated,
                s.remote_missing as i64,
                s.fingerprint,
                s.last_checked
            ],
        )?;
        Ok(())
    }

    pub fn add_mod_version(
        &self,
        mod_id: i64,
        fingerprint: &str,
        time_updated: Option<i64>,
        counts: (usize, usize, usize),
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO mod_version(mod_id, fingerprint, time_updated, detected_at, added, changed, removed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![mod_id, fingerprint, time_updated, now(), counts.0 as i64, counts.1 as i64, counts.2 as i64],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn mod_versions(&self, mod_id: i64) -> Result<Vec<ModVersion>> {
        let mut st = self.conn.prepare(
            "SELECT id, fingerprint, time_updated, detected_at, added, changed, removed
             FROM mod_version WHERE mod_id = ?1 ORDER BY id",
        )?;
        let rows = st.query_map([mod_id], |r| {
            Ok(ModVersion {
                id: r.get(0)?,
                fingerprint: r.get(1)?,
                time_updated: r.get(2)?,
                detected_at: r.get(3)?,
                added: r.get(4)?,
                changed: r.get(5)?,
                removed: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_published(&self, mod_id: i64, fingerprint: &str, target: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO mod_publish(mod_id, fingerprint, published_at, target) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(mod_id) DO UPDATE SET fingerprint = excluded.fingerprint,
               published_at = excluded.published_at, target = excluded.target",
            params![mod_id, fingerprint, now(), target],
        )?;
        Ok(())
    }

    pub fn published_fingerprint(&self, mod_id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT fingerprint FROM mod_publish WHERE mod_id = ?1",
                [mod_id],
                |r| r.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_versions_publish() {
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "/m").unwrap();
        assert!(s.mod_source(m).unwrap().is_none());
        let src = ModSource {
            mod_id: m,
            workshop_id: Some(3279470465),
            local_time_updated: Some(10),
            remote_time_updated: Some(20),
            fingerprint: Some("f1".into()),
            ..Default::default()
        };
        s.put_mod_source(&src).unwrap();
        let got = s.mod_source(m).unwrap().unwrap();
        assert_eq!(got, src);
        assert!(got.remote_newer());
        s.add_mod_version(m, "f1", Some(10), (3, 0, 0)).unwrap();
        s.add_mod_version(m, "f2", Some(20), (1, 2, 1)).unwrap();
        let v = s.mod_versions(m).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[1].added, v[1].changed, v[1].removed), (1, 2, 1));
        assert_eq!(s.published_fingerprint(m).unwrap(), None);
        s.set_published(m, "f2", "/out").unwrap();
        assert_eq!(s.published_fingerprint(m).unwrap().as_deref(), Some("f2"));
    }
}
