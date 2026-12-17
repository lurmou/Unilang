//! 多端增量同步数据包（与本机路径解耦，按 `(game_id, mod_name)` + `source_path` + `key` 对齐）。

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Store, now};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTranslation {
    pub lang: String,
    pub text: Option<String>,
    pub state: String,
    pub origin: Option<String>,
    pub locked: bool,
    pub doubt: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncNote {
    pub note: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncUnit {
    pub seq: i64,
    pub key: String,
    pub source: String,
    pub source_hash: String,
    pub obsolete: bool,
    #[serde(default)]
    pub translations: Vec<SyncTranslation>,
    #[serde(default)]
    pub note: Option<SyncNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncResource {
    pub rule: i64,
    pub format: String,
    pub source_path: String,
    pub target_path: String,
    pub source_lang: String,
    pub target_lang: String,
    #[serde(default)]
    pub units: Vec<SyncUnit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncMod {
    pub game_id: String,
    pub game_name: String,
    pub name: String,
    #[serde(default)]
    pub resources: Vec<SyncResource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTerm {
    /// `'global'` | `'game:<id>'` | `'mod'`（当为 `'mod'` 时用 `mod_game` + `mod_name` 跨端定位）。
    pub scope: String,
    #[serde(default)]
    pub mod_game: Option<String>,
    #[serde(default)]
    pub mod_name: Option<String>,
    pub source_lang: String,
    pub target_lang: String,
    pub source: String,
    pub source_key: String,
    pub target: String,
    pub forbidden: String,
    pub note: Option<String>,
    pub approved: bool,
    pub updated_at: i64,
    /// 词性。外层 `None` 表示旧版同步包没有这个字段（应用时保留本地值），
    /// `Some(None)` 表示远端明确清空。
    #[serde(default, deserialize_with = "de_present_option")]
    pub pos: Option<Option<String>>,
    /// 是否大小写敏感。`None` 表示旧版同步包没有这个字段（保留本地值）。
    #[serde(default)]
    pub case_sensitive: Option<bool>,
}

/// 区分「字段缺失」与「字段为 null」：缺失走 `default` 得到 `None`，
/// 出现（哪怕是 null）都包一层 `Some`。
fn de_present_option<'de, D>(d: D) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncBundle {
    pub server_time: i64,
    #[serde(default)]
    pub mods: Vec<SyncMod>,
    #[serde(default)]
    pub terms: Vec<SyncTerm>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncApplyStats {
    pub mods_created: usize,
    pub units_applied: usize,
    pub notes_applied: usize,
    pub terms_applied: usize,
    pub skipped_older: usize,
    pub server_time: i64,
}

impl Store {
    /// 导出 `since`（Unix 秒）之后发生变更的 Mod/条目/译文/备注与术语；`since == 0` 导出全量。
    pub fn export_sync_bundle(&self, since: i64) -> Result<SyncBundle> {
        let server_time = now();
        let mut mod_stmt = self.conn.prepare(
            "SELECT m.id, m.game_id, g.name, m.name FROM mod m JOIN game g ON g.id = m.game_id ORDER BY m.id",
        )?;
        let mod_rows: Vec<(i64, String, String, String)> = mod_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut mod_lookup = std::collections::HashMap::new();
        for (mid, gid, _, mname) in &mod_rows {
            mod_lookup.insert(*mid, (gid.clone(), mname.clone()));
        }

        let mut mods = Vec::new();
        for (mid, game_id, game_name, name) in mod_rows {
            let mut r_stmt = self.conn.prepare(
                "SELECT id, rule, format, source_path, target_path, source_lang, target_lang
                 FROM resource WHERE mod_id = ?1 ORDER BY id",
            )?;
            let res_rows: Vec<(i64, i64, String, String, String, String, String)> = r_stmt
                .query_map([mid], |r| {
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
                .collect::<std::result::Result<Vec<_>, _>>()?;

            let mut resources = Vec::new();
            for (rid, rule, format, source_path, target_path, source_lang, target_lang) in res_rows
            {
                let mut u_stmt = if since <= 0 {
                    self.conn.prepare(
                        "SELECT id, seq, key, source, source_hash, obsolete
                         FROM unit WHERE resource_id = ?1 ORDER BY seq",
                    )?
                } else {
                    self.conn.prepare(
                        "SELECT DISTINCT u.id, u.seq, u.key, u.source, u.source_hash, u.obsolete
                         FROM unit u
                         LEFT JOIN translation t ON t.unit_id = u.id
                         LEFT JOIN unit_note n ON n.unit_id = u.id
                         WHERE u.resource_id = ?1
                           AND (COALESCE(t.updated_at, 0) > ?2 OR COALESCE(n.updated_at, 0) > ?2)
                         ORDER BY u.seq",
                    )?
                };
                let unit_rows: Vec<(i64, i64, String, String, String, i64)> = if since <= 0 {
                    u_stmt
                        .query_map([rid], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?
                } else {
                    u_stmt
                        .query_map(params![rid, since], |r| {
                            Ok((
                                r.get(0)?,
                                r.get(1)?,
                                r.get(2)?,
                                r.get(3)?,
                                r.get(4)?,
                                r.get(5)?,
                            ))
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?
                };

                if unit_rows.is_empty() && since > 0 {
                    continue;
                }

                let mut t_stmt = self.conn.prepare(
                    "SELECT lang, text, state, origin, locked, doubt, updated_at
                     FROM translation WHERE unit_id = ?1 AND updated_at > ?2",
                )?;
                let mut n_stmt = self.conn.prepare(
                    "SELECT note, updated_at FROM unit_note WHERE unit_id = ?1 AND updated_at > ?2",
                )?;

                let mut units = Vec::with_capacity(unit_rows.len());
                for (uid, seq, key, source, source_hash, obsolete) in unit_rows {
                    let translations = t_stmt
                        .query_map(params![uid, since], |r| {
                            Ok(SyncTranslation {
                                lang: r.get(0)?,
                                text: r.get(1)?,
                                state: r.get(2)?,
                                origin: r.get(3)?,
                                locked: r.get::<_, i64>(4)? != 0,
                                doubt: r.get::<_, i64>(5)? != 0,
                                updated_at: r.get(6)?,
                            })
                        })?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    let note = n_stmt
                        .query_row(params![uid, since], |r| {
                            Ok(SyncNote {
                                note: r.get(0)?,
                                updated_at: r.get(1)?,
                            })
                        })
                        .optional()?;
                    units.push(SyncUnit {
                        seq,
                        key,
                        source,
                        source_hash,
                        obsolete: obsolete != 0,
                        translations,
                        note,
                    });
                }
                resources.push(SyncResource {
                    rule,
                    format,
                    source_path,
                    target_path,
                    source_lang,
                    target_lang,
                    units,
                });
            }
            if !resources.is_empty() {
                mods.push(SyncMod {
                    game_id,
                    game_name,
                    name,
                    resources,
                });
            }
        }

        let mut term_stmt = self.conn.prepare(
            "SELECT scope, source_lang, target_lang, source, source_key, target, forbidden, note, approved, updated_at, pos, case_sensitive
             FROM term WHERE updated_at > ?1 ORDER BY id",
        )?;
        let terms = term_stmt
            .query_map([since], |r| {
                let raw_scope: String = r.get(0)?;
                let (scope, mod_game, mod_name) = if let Some(rest) = raw_scope.strip_prefix("mod:")
                    && let Ok(mid) = rest.parse::<i64>()
                    && let Some((gid, mname)) = mod_lookup.get(&mid)
                {
                    ("mod".to_owned(), Some(gid.clone()), Some(mname.clone()))
                } else {
                    (raw_scope, None, None)
                };
                Ok(SyncTerm {
                    scope,
                    mod_game,
                    mod_name,
                    source_lang: r.get(1)?,
                    target_lang: r.get(2)?,
                    source: r.get(3)?,
                    source_key: r.get(4)?,
                    target: r.get(5)?,
                    forbidden: r.get(6)?,
                    note: r.get(7)?,
                    approved: r.get::<_, i64>(8)? != 0,
                    updated_at: r.get(9)?,
                    pos: Some(r.get(10)?),
                    case_sensitive: Some(r.get::<_, i64>(11)? != 0),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(SyncBundle {
            server_time,
            mods,
            terms,
        })
    }

    /// 将远端同步包按 LWW（`updated_at` 较新者胜）合并进本机数据库。
    pub fn apply_sync_bundle(&mut self, bundle: &SyncBundle) -> Result<SyncApplyStats> {
        let tx = self.conn.transaction()?;
        let mut stats = SyncApplyStats {
            server_time: now(),
            ..Default::default()
        };

        for m in &bundle.mods {
            tx.execute(
                "INSERT INTO game (id, name) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
                params![m.game_id, m.game_name],
            )?;

            let mod_id: i64 = match tx
                .query_row(
                    "SELECT id FROM mod WHERE game_id = ?1 AND name = ?2 LIMIT 1",
                    params![m.game_id, m.name],
                    |r| r.get(0),
                )
                .optional()?
            {
                Some(id) => id,
                None => {
                    let vroot = format!("sync://{}/{}", m.game_id, m.name);
                    tx.execute(
                        "INSERT INTO mod (game_id, name, root) VALUES (?1, ?2, ?3)",
                        params![m.game_id, m.name, vroot],
                    )?;
                    stats.mods_created += 1;
                    tx.last_insert_rowid()
                }
            };

            for res in &m.resources {
                let res_id: i64 = match tx
                    .query_row(
                        "SELECT id FROM resource WHERE mod_id = ?1 AND source_path = ?2",
                        params![mod_id, res.source_path],
                        |r| r.get(0),
                    )
                    .optional()?
                {
                    Some(id) => id,
                    None => {
                        tx.execute(
                            "INSERT INTO resource (mod_id, rule, format, source_path, target_path, source_lang, target_lang)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![
                                mod_id,
                                res.rule,
                                res.format,
                                res.source_path,
                                res.target_path,
                                res.source_lang,
                                res.target_lang
                            ],
                        )?;
                        tx.last_insert_rowid()
                    }
                };

                for u in &res.units {
                    let uid: i64 = match tx
                        .query_row(
                            "SELECT id FROM unit WHERE resource_id = ?1 AND key = ?2",
                            params![res_id, u.key],
                            |r| r.get(0),
                        )
                        .optional()?
                    {
                        Some(id) => id,
                        None => {
                            tx.execute(
                                "INSERT INTO unit (resource_id, seq, key, source, source_hash, obsolete)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                                params![
                                    res_id,
                                    u.seq,
                                    u.key,
                                    u.source,
                                    u.source_hash,
                                    i64::from(u.obsolete)
                                ],
                            )?;
                            tx.last_insert_rowid()
                        }
                    };

                    for tr in &u.translations {
                        let existing_ts: Option<i64> = tx
                            .query_row(
                                "SELECT updated_at FROM translation WHERE unit_id = ?1 AND lang = ?2",
                                params![uid, tr.lang],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if existing_ts.is_some_and(|ts| ts >= tr.updated_at) {
                            stats.skipped_older += 1;
                            continue;
                        }
                        tx.execute(
                            "INSERT INTO translation (unit_id, lang, text, state, origin, locked, doubt, updated_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                             ON CONFLICT(unit_id, lang) DO UPDATE SET
                               text = excluded.text,
                               state = excluded.state,
                               origin = excluded.origin,
                               locked = excluded.locked,
                               doubt = excluded.doubt,
                               updated_at = excluded.updated_at",
                            params![
                                uid,
                                tr.lang,
                                tr.text,
                                tr.state,
                                tr.origin,
                                i64::from(tr.locked),
                                i64::from(tr.doubt),
                                tr.updated_at
                            ],
                        )?;
                        stats.units_applied += 1;
                    }

                    if let Some(n) = &u.note {
                        let existing_ts: Option<i64> = tx
                            .query_row(
                                "SELECT updated_at FROM unit_note WHERE unit_id = ?1",
                                [uid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if existing_ts.is_none_or(|ts| ts < n.updated_at) {
                            tx.execute(
                                "INSERT INTO unit_note (unit_id, note, updated_at)
                                 VALUES (?1, ?2, ?3)
                                 ON CONFLICT(unit_id) DO UPDATE SET
                                   note = excluded.note,
                                   updated_at = excluded.updated_at",
                                params![uid, n.note, n.updated_at],
                            )?;
                            stats.notes_applied += 1;
                        }
                    }
                }
            }
        }

        for t in &bundle.terms {
            let scope = if t.scope == "mod" {
                let (Some(gid), Some(mname)) = (&t.mod_game, &t.mod_name) else {
                    continue;
                };
                let Some(mid) = tx
                    .query_row(
                        "SELECT id FROM mod WHERE game_id = ?1 AND name = ?2 LIMIT 1",
                        params![gid, mname],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                else {
                    continue;
                };
                format!("mod:{mid}")
            } else {
                t.scope.clone()
            };

            let existing: Option<(i64, Option<String>, i64)> = tx
                .query_row(
                    "SELECT updated_at, pos, case_sensitive FROM term WHERE scope = ?1 AND source_lang = ?2 AND target_lang = ?3 AND source_key = ?4",
                    params![scope, t.source_lang, t.target_lang, t.source_key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if existing.as_ref().is_some_and(|(ts, _, _)| *ts >= t.updated_at) {
                stats.skipped_older += 1;
                continue;
            }
            // 旧版同步包没有 pos / case_sensitive 字段：保留本地已有值，
            // 不能用默认值把大小写敏感术语悄悄改成不敏感。
            let pos = match &t.pos {
                Some(p) => p.clone(),
                None => existing.as_ref().and_then(|(_, p, _)| p.clone()),
            };
            let case_sensitive = t
                .case_sensitive
                .unwrap_or_else(|| existing.as_ref().is_some_and(|(_, _, c)| *c != 0));
            tx.execute(
                "INSERT INTO term (scope, source_lang, target_lang, source, source_key, target, forbidden, note, approved, updated_at, pos, case_sensitive)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(scope, source_lang, target_lang, source_key) DO UPDATE SET
                   source = excluded.source,
                   target = excluded.target,
                   forbidden = excluded.forbidden,
                   note = excluded.note,
                   approved = excluded.approved,
                   updated_at = excluded.updated_at,
                   pos = excluded.pos,
                   case_sensitive = excluded.case_sensitive",
                params![
                    scope,
                    t.source_lang,
                    t.target_lang,
                    t.source,
                    t.source_key,
                    t.target,
                    t.forbidden,
                    t.note,
                    i64::from(t.approved),
                    t.updated_at,
                    pos,
                    i64::from(case_sensitive)
                ],
            )?;
            stats.terms_applied += 1;
        }

        tx.commit()?;
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unilang_termbase::Term;

    fn term(source: &str, pos: Option<&str>, case_sensitive: bool) -> Term {
        let mut t = Term::new(source, "译");
        t.pos = pos.map(str::to_owned);
        t.case_sensitive = case_sensitive;
        t
    }

    fn only_term(s: &Store) -> Term {
        let rows = s.terms("global", "en", "zh-Hans").unwrap();
        assert_eq!(rows.len(), 1);
        rows.into_iter().next().unwrap().term
    }

    #[test]
    fn synced_term_keeps_pos_and_case_sensitive_on_insert() {
        let a = Store::open_in_memory().unwrap();
        a.term_put("global", "en", "zh-Hans", &term("Core", Some("n."), true))
            .unwrap();
        // 健康对照：默认词性为空、大小写不敏感的术语照常往返。
        a.term_put("global", "en", "zh-Hans", &term("Plain", None, false))
            .unwrap();

        let mut b = Store::open_in_memory().unwrap();
        b.apply_sync_bundle(&a.export_sync_bundle(0).unwrap())
            .unwrap();

        let rows = b.terms("global", "en", "zh-Hans").unwrap();
        let core = rows.iter().find(|r| r.term.source == "Core").unwrap();
        assert_eq!(core.term.pos.as_deref(), Some("n."));
        assert!(core.term.case_sensitive);
        let plain = rows.iter().find(|r| r.term.source == "Plain").unwrap();
        assert_eq!(plain.term.pos, None);
        assert!(!plain.term.case_sensitive);
    }

    #[test]
    fn synced_term_update_propagates_pos_and_case_sensitive() {
        let a = Store::open_in_memory().unwrap();
        let mut b = Store::open_in_memory().unwrap();
        b.term_put("global", "en", "zh-Hans", &term("Core", Some("n."), true))
            .unwrap();
        // 远端把词性清空（大小写敏感不变，它参与 source_key 身份），且时间戳更新。
        a.term_put("global", "en", "zh-Hans", &term("Core", None, true))
            .unwrap();
        a.conn
            .execute("UPDATE term SET updated_at = updated_at + 10", [])
            .unwrap();

        b.apply_sync_bundle(&a.export_sync_bundle(0).unwrap())
            .unwrap();
        let t = only_term(&b);
        assert_eq!(t.pos, None, "远端清空词性应传播");
        assert!(t.case_sensitive);
    }

    #[test]
    fn old_bundle_without_pos_fields_keeps_local_values() {
        // 旧版同步包反序列化后 pos / case_sensitive 为 None。
        let mut b = Store::open_in_memory().unwrap();
        b.term_put("global", "en", "zh-Hans", &term("Core", Some("n."), true))
            .unwrap();
        let bundle = SyncBundle {
            server_time: 0,
            mods: Vec::new(),
            terms: vec![SyncTerm {
                scope: "global".into(),
                mod_game: None,
                mod_name: None,
                source_lang: "en".into(),
                target_lang: "zh-Hans".into(),
                source: "Core".into(),
                source_key: "Core".into(),
                target: "新译".into(),
                forbidden: String::new(),
                note: None,
                approved: true,
                updated_at: i64::MAX / 2,
                pos: None,
                case_sensitive: None,
            }],
        };
        b.apply_sync_bundle(&bundle).unwrap();
        let t = only_term(&b);
        assert_eq!(t.target, "新译");
        assert_eq!(t.pos.as_deref(), Some("n."), "旧包不应清掉本地词性");
        assert!(t.case_sensitive, "旧包不应把敏感术语改成不敏感");
    }
}
