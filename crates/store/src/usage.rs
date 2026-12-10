//! 引擎配额账本与翻译缓存。

use rusqlite::{OptionalExtension, params};

use crate::{Result, Store, now};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub chars: u64,
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub exhausted: bool,
    pub note: Option<String>,
}

impl Store {
    pub fn usage(&self, engine: &str, month: &str) -> Result<Usage> {
        Ok(self
            .conn
            .query_row(
                "SELECT chars, requests, prompt_tokens, completion_tokens, exhausted, note FROM engine_usage WHERE engine = ?1 AND month = ?2",
                params![engine, month],
                |r| {
                    Ok(Usage {
                        chars: r.get::<_, i64>(0)? as u64,
                        requests: r.get::<_, i64>(1)? as u64,
                        prompt_tokens: r.get::<_, i64>(2)? as u64,
                        completion_tokens: r.get::<_, i64>(3)? as u64,
                        exhausted: r.get::<_, i64>(4)? != 0,
                        note: r.get(5)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn add_usage(&self, engine: &str, month: &str, chars: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO engine_usage(engine, month, chars, requests) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(engine, month) DO UPDATE SET chars = chars + excluded.chars, requests = requests + 1",
            params![engine, month, chars as i64],
        )?;
        Ok(())
    }

    pub fn add_tokens(
        &self,
        engine: &str,
        month: &str,
        prompt: u64,
        completion: u64,
    ) -> Result<()> {
        if prompt == 0 && completion == 0 {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO engine_usage(engine, month, prompt_tokens, completion_tokens) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(engine, month) DO UPDATE SET
               prompt_tokens = prompt_tokens + excluded.prompt_tokens,
               completion_tokens = completion_tokens + excluded.completion_tokens",
            params![engine, month, prompt as i64, completion as i64],
        )?;
        Ok(())
    }

    pub fn mark_exhausted(&self, engine: &str, month: &str, note: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO engine_usage(engine, month, exhausted, note) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(engine, month) DO UPDATE SET exhausted = 1, note = excluded.note",
            params![engine, month, note],
        )?;
        Ok(())
    }

    pub fn cache_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT text FROM mt_cache WHERE key = ?1")?
            .query_row([key], |r| r.get(0))
            .optional()?)
    }

    pub fn cache_put(&self, key: &str, engine: &str, text: &str) -> Result<()> {
        self.conn.prepare_cached(
            "INSERT INTO mt_cache(key, engine, text, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET engine = excluded.engine, text = excluded.text, created_at = excluded.created_at",
        )?
        .execute(params![key, engine, text, now()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_accumulates_per_month() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.usage("deepl", "2026-12").unwrap(), Usage::default());
        s.add_usage("deepl", "2026-12", 100).unwrap();
        s.add_usage("deepl", "2026-12", 50).unwrap();
        s.add_tokens("deepl", "2026-12", 1200, 350).unwrap();
        s.add_tokens("deepl", "2026-12", 800, 150).unwrap();
        s.add_usage("deepl", "2027-01", 7).unwrap();
        let u = s.usage("deepl", "2026-12").unwrap();
        assert_eq!(
            (
                u.chars,
                u.requests,
                u.prompt_tokens,
                u.completion_tokens,
                u.exhausted
            ),
            (150, 2, 2000, 500, false)
        );
        s.mark_exhausted("deepl", "2026-12", "456").unwrap();
        assert!(s.usage("deepl", "2026-12").unwrap().exhausted);
        assert!(
            !s.usage("deepl", "2027-01").unwrap().exhausted,
            "下个月重置"
        );
    }

    #[test]
    fn cache_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.cache_get("k").unwrap(), None);
        s.cache_put("k", "deepl", "甲").unwrap();
        s.cache_put("k", "deepl", "乙").unwrap();
        assert_eq!(s.cache_get("k").unwrap().as_deref(), Some("乙"));
    }
}
