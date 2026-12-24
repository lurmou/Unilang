//! 存储层（架构文档 §2）：SQLite 是唯一事实源。
//!
//! 只做持久化，不判断状态转换是否合法（那是 `unilang_core::state` 的职责）。
//! 每次译文变化都写 `event` 表，用于撤销、审计和日后的协作同步。

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use unilang_core::{Origin, State, StateCounts, Status};

pub use rusqlite::Error as SqlError;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("数据库版本 {found} 比本程序支持的 {supported} 新，请升级 Unilang")]
    TooNew { found: i64, supported: i64 },
    #[error("数据损坏：{0}")]
    Corrupt(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// 搜索用大小写折叠：逐字符 Unicode 小写 + 词尾 `ς` 折成 `σ`，
/// 与 termbase 的 `fold_case` 同一口径（`ß` 不折成 `ss`）。
///
/// SQLite 内置 `lower()` 与 `LIKE` 只折 ASCII 字母：`lower('Énergie')`
/// 的 `É` 原样保留。browse 的 ≥3 字符查询走 FTS5 trigram（默认大小写
/// 不敏感、折非 ASCII），<3 字符回退 `instr(lower(...))` 与 concordance
/// 的 `LIKE` 却只认 ASCII——同一搜索框输入 `éne` 能查到 `Énergie`、
/// 输入 `én` 查不到，划词反查 `énergie` 也查不到。把本函数注册成 SQL
/// 标量函数 `unilang_fold` 后，三条路径共用同一折叠口径。
pub(crate) fn fold_case(s: &str) -> String {
    s.chars()
        .flat_map(|c| if c == 'ς' { 'σ'.to_lowercase() } else { c.to_lowercase() })
        .collect()
}

/// 在连接上注册 `unilang_fold`（见 [`fold_case`]）。每个连接都要注册：
/// 读写连接走 `init`，只读连接池走 `open_readonly`，漏一个那条连接上
/// 的搜索就会报 no such function。NULL 进 NULL 出，保持原有语义。
fn register_fold(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "unilang_fold",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let v: Option<String> = ctx.get(0)?;
            Ok(v.map(|s| fold_case(&s)))
        },
    )?;
    Ok(())
}

const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE game (
    id   TEXT PRIMARY KEY,
    name TEXT NOT NULL
) STRICT;

CREATE TABLE mod (
    id      INTEGER PRIMARY KEY,
    game_id TEXT NOT NULL REFERENCES game(id),
    name    TEXT NOT NULL,
    root    TEXT NOT NULL,
    UNIQUE (game_id, root)
) STRICT;

CREATE TABLE resource (
    id          INTEGER PRIMARY KEY,
    mod_id      INTEGER NOT NULL REFERENCES mod(id) ON DELETE CASCADE,
    rule        INTEGER NOT NULL,
    format      TEXT NOT NULL,
    source_path TEXT NOT NULL,
    target_path TEXT NOT NULL,
    source_lang TEXT NOT NULL,
    target_lang TEXT NOT NULL,
    UNIQUE (mod_id, source_path)
) STRICT;

CREATE TABLE unit (
    id          INTEGER PRIMARY KEY,
    resource_id INTEGER NOT NULL REFERENCES resource(id) ON DELETE CASCADE,
    seq         INTEGER NOT NULL,
    key         TEXT NOT NULL,
    source      TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    obsolete    INTEGER NOT NULL DEFAULT 0,
    UNIQUE (resource_id, key)
) STRICT;

CREATE TABLE translation (
    unit_id    INTEGER NOT NULL REFERENCES unit(id) ON DELETE CASCADE,
    lang       TEXT NOT NULL,
    text       TEXT,
    state      TEXT NOT NULL,
    origin     TEXT,
    locked     INTEGER NOT NULL DEFAULT 0,
    doubt      INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (unit_id, lang)
) STRICT;

CREATE TABLE event (
    id       INTEGER PRIMARY KEY,
    at       INTEGER NOT NULL,
    unit_id  INTEGER,
    lang     TEXT,
    kind     TEXT NOT NULL,
    actor    TEXT NOT NULL,
    old_text TEXT,
    new_text TEXT
) STRICT;

CREATE INDEX event_unit ON event(unit_id, at);
"#,
    r#"
-- 翻译记忆：跨游戏共享，语言用规范标签（unilang_core::lang::canonical）。
CREATE TABLE tm_entry (
    id          INTEGER PRIMARY KEY,
    source_lang TEXT NOT NULL,
    target_lang TEXT NOT NULL,
    source      TEXT NOT NULL,
    norm        TEXT NOT NULL,
    norm_hash   TEXT NOT NULL,
    target      TEXT NOT NULL,
    game_id     TEXT NOT NULL DEFAULT '',
    mod_name    TEXT,
    key         TEXT,
    quality     TEXT NOT NULL,
    origin      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    UNIQUE (norm_hash, source_lang, target_lang, target, game_id)
) STRICT;
CREATE INDEX tm_exact ON tm_entry(norm_hash, source_lang, target_lang);

-- 模糊召回：trigram 全文索引（外部内容表，触发器同步）。
CREATE VIRTUAL TABLE tm_fts USING fts5(norm, content = 'tm_entry', content_rowid = 'id', tokenize = 'trigram');
CREATE TRIGGER tm_ai AFTER INSERT ON tm_entry BEGIN
    INSERT INTO tm_fts(rowid, norm) VALUES (new.id, new.norm);
END;
CREATE TRIGGER tm_ad AFTER DELETE ON tm_entry BEGIN
    INSERT INTO tm_fts(tm_fts, rowid, norm) VALUES ('delete', old.id, old.norm);
END;

-- 术语库：scope 为 'global' | 'game:<id>' | 'mod:<id>'，从宽到窄覆盖。
CREATE TABLE term (
    id             INTEGER PRIMARY KEY,
    scope          TEXT NOT NULL,
    source_lang    TEXT NOT NULL,
    target_lang    TEXT NOT NULL,
    source         TEXT NOT NULL,
    source_key     TEXT NOT NULL,
    target         TEXT NOT NULL,
    pos            TEXT,
    note           TEXT,
    forbidden      TEXT NOT NULL DEFAULT '',
    case_sensitive INTEGER NOT NULL DEFAULT 0,
    approved       INTEGER NOT NULL DEFAULT 1,
    updated_at     INTEGER NOT NULL,
    UNIQUE (scope, source_lang, target_lang, source_key)
) STRICT;
"#,
    r#"
-- 引擎配额账本：按自然月（UTC，YYYY-MM）累计字符数；收到额度错误后本月标记用尽。
CREATE TABLE engine_usage (
    engine    TEXT NOT NULL,
    month     TEXT NOT NULL,
    chars     INTEGER NOT NULL DEFAULT 0,
    requests  INTEGER NOT NULL DEFAULT 0,
    exhausted INTEGER NOT NULL DEFAULT 0,
    note      TEXT,
    PRIMARY KEY (engine, month)
) STRICT;

-- 翻译缓存：键 = (遮罩后原文, 语言对, 引擎指纹, 术语库版本, 提示词版本) 的哈希。
CREATE TABLE mt_cache (
    key        TEXT PRIMARY KEY,
    engine     TEXT NOT NULL,
    text       TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;
"#,
    r#"
-- 维护引擎：每个 mod 的来源与最近一次检查结果。
CREATE TABLE mod_source (
    mod_id              INTEGER PRIMARY KEY REFERENCES mod(id) ON DELETE CASCADE,
    workshop_id         INTEGER,
    appid               INTEGER,
    title               TEXT,
    -- 本地已下载版本的更新时间（Steam 清单）与远程最新更新时间（Web API）。
    local_time_updated  INTEGER,
    remote_time_updated INTEGER,
    remote_missing      INTEGER NOT NULL DEFAULT 0,
    -- 最近一次导入时原文文件的指纹。
    fingerprint         TEXT,
    last_checked        INTEGER
) STRICT;

-- 每次检测到原文变化记一个版本。
CREATE TABLE mod_version (
    id           INTEGER PRIMARY KEY,
    mod_id       INTEGER NOT NULL REFERENCES mod(id) ON DELETE CASCADE,
    fingerprint  TEXT NOT NULL,
    time_updated INTEGER,
    detected_at  INTEGER NOT NULL,
    added        INTEGER NOT NULL,
    changed      INTEGER NOT NULL,
    removed      INTEGER NOT NULL
) STRICT;
CREATE INDEX mod_version_mod ON mod_version(mod_id, id);

-- 最近一次导出 / 打包时对应的原文指纹，用于判断「已发布」。
CREATE TABLE mod_publish (
    mod_id       INTEGER PRIMARY KEY REFERENCES mod(id) ON DELETE CASCADE,
    fingerprint  TEXT NOT NULL,
    published_at INTEGER NOT NULL,
    target       TEXT NOT NULL
) STRICT;
"#,
    r#"
-- 工作副本：译文从这里读写；mod 目录里的译文文件只作基线（原作者手里的版本）。
ALTER TABLE resource ADD COLUMN working_path TEXT;

-- 基线：mod 目录里自带的译文（每次导入时刷新）。只读，不参与状态机。
CREATE TABLE baseline_text (
    unit_id    INTEGER PRIMARY KEY REFERENCES unit(id) ON DELETE CASCADE,
    text       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

-- 基线里有、但英文里已经没有的 key（交给作者时算「移除」）。
CREATE TABLE baseline_orphan (
    resource_id INTEGER NOT NULL REFERENCES resource(id) ON DELETE CASCADE,
    key         TEXT NOT NULL,
    text        TEXT NOT NULL,
    PRIMARY KEY (resource_id, key)
) STRICT;

-- 交稿记录：每次「导出给作者」时的英文与译文快照。
CREATE TABLE delivery (
    id     INTEGER PRIMARY KEY,
    mod_id INTEGER NOT NULL REFERENCES mod(id) ON DELETE CASCADE,
    at     INTEGER NOT NULL,
    note   TEXT
) STRICT;
CREATE TABLE delivery_unit (
    delivery_id INTEGER NOT NULL REFERENCES delivery(id) ON DELETE CASCADE,
    unit_id     INTEGER NOT NULL,
    key         TEXT NOT NULL,
    source      TEXT NOT NULL,
    text        TEXT,
    PRIMARY KEY (delivery_id, unit_id)
) STRICT;
"#,
    r#"
-- 被人工忽略的检查项（误报）。记下忽略时的原文哈希：原文一变，忽略自动失效。
CREATE TABLE qa_ignore (
    unit_id     INTEGER NOT NULL REFERENCES unit(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    at          INTEGER NOT NULL,
    PRIMARY KEY (unit_id, kind)
) STRICT;
"#,
    r#"
-- 批量操作与查找替换的撤销记录：改之前的译文与状态。
CREATE TABLE undo_batch (
    id     INTEGER PRIMARY KEY,
    mod_id INTEGER NOT NULL REFERENCES mod(id) ON DELETE CASCADE,
    at     INTEGER NOT NULL,
    label  TEXT NOT NULL,
    undone INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE undo_unit (
    batch_id INTEGER NOT NULL REFERENCES undo_batch(id) ON DELETE CASCADE,
    unit_id  INTEGER NOT NULL,
    lang     TEXT NOT NULL,
    text     TEXT,
    state    TEXT NOT NULL,
    origin   TEXT,
    locked   INTEGER NOT NULL,
    doubt    INTEGER NOT NULL,
    PRIMARY KEY (batch_id, unit_id)
) STRICT;
"#,
    r#"
-- 只读的参考版本：导入的别人的汉化、旧稿，或「设为当前」前自动存下的我的译文。
-- mod 自带译文仍在 baseline_text，上次交稿仍在 delivery_unit；界面把它们一并当作版本显示。
CREATE TABLE version (
    id          INTEGER PRIMARY KEY,
    mod_id      INTEGER NOT NULL REFERENCES mod(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    kind        TEXT NOT NULL,            -- import / snapshot
    source_path TEXT,                     -- 导入来源；快照为空
    fingerprint TEXT,                     -- 来源文件的大小与修改时间，用来提示「文件已变」
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;
CREATE TABLE version_text (
    version_id INTEGER NOT NULL REFERENCES version(id) ON DELETE CASCADE,
    unit_id    INTEGER NOT NULL REFERENCES unit(id) ON DELETE CASCADE,
    text       TEXT NOT NULL,
    PRIMARY KEY (version_id, unit_id)
) STRICT;
"#,
    r#"
-- 大模型真实 Token 用量统计（按自然月累计输入 / 输出 Token）。
ALTER TABLE engine_usage ADD COLUMN prompt_tokens INTEGER NOT NULL DEFAULT 0;
ALTER TABLE engine_usage ADD COLUMN completion_tokens INTEGER NOT NULL DEFAULT 0;
"#,
    r#"
-- 条目级校对备注（供校对记录疑点、上下文或待确认事项）。
CREATE TABLE unit_note (
    unit_id    INTEGER PRIMARY KEY REFERENCES unit(id) ON DELETE CASCADE,
    note       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
"#,
    r#"
-- 高频查询索引：同原文查重、同实体大小写不敏感查 key、资源内排序与状态/疑问筛选。
CREATE INDEX IF NOT EXISTS unit_source_hash ON unit(source_hash);
CREATE INDEX IF NOT EXISTS unit_resource_seq ON unit(resource_id, obsolete, seq);
CREATE INDEX IF NOT EXISTS unit_resource_key_lower ON unit(resource_id, lower(key));
CREATE INDEX IF NOT EXISTS translation_lang_state ON translation(lang, state, doubt);
"#,
    r#"
-- Mod 级背景与翻译风格说明（注入该 Mod 的大模型 Prompt，辅助稳定画风与世界观）。
CREATE TABLE mod_brief (
    mod_id     INTEGER PRIMARY KEY REFERENCES mod(id) ON DELETE CASCADE,
    brief      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
"#,
    r#"
-- 游戏级官方背景说明（可从 Steam 商店拉取，所有同游戏 Mod 共享注入大模型 Prompt）。
CREATE TABLE game_brief (
    game_id    TEXT PRIMARY KEY,
    brief      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
"#,
    r#"
-- 大 Mod 毫秒级子串全文索引：FTS5 trigram 覆盖 unit(key, source) 与 translation(text)。
CREATE VIRTUAL TABLE unit_fts USING fts5(
    key,
    source,
    content = 'unit',
    content_rowid = 'id',
    tokenize = 'trigram'
);
CREATE TRIGGER unit_fts_ai AFTER INSERT ON unit BEGIN
    INSERT INTO unit_fts(rowid, key, source) VALUES (new.id, new.key, new.source);
END;
CREATE TRIGGER unit_fts_ad AFTER DELETE ON unit BEGIN
    INSERT INTO unit_fts(unit_fts, rowid, key, source) VALUES ('delete', old.id, old.key, old.source);
END;
CREATE TRIGGER unit_fts_au AFTER UPDATE OF key, source ON unit BEGIN
    INSERT INTO unit_fts(unit_fts, rowid, key, source) VALUES ('delete', old.id, old.key, old.source);
    INSERT INTO unit_fts(rowid, key, source) VALUES (new.id, new.key, new.source);
END;
INSERT INTO unit_fts(unit_fts) VALUES ('rebuild');

CREATE VIRTUAL TABLE translation_fts USING fts5(
    unit_id UNINDEXED,
    text,
    tokenize = 'trigram'
);
CREATE TRIGGER translation_fts_ai AFTER INSERT ON translation
WHEN new.text IS NOT NULL AND new.text != '' BEGIN
    INSERT INTO translation_fts(rowid, unit_id, text) VALUES (new.rowid, new.unit_id, new.text);
END;
CREATE TRIGGER translation_fts_ad AFTER DELETE ON translation
WHEN old.text IS NOT NULL AND old.text != '' BEGIN
    DELETE FROM translation_fts WHERE rowid = old.rowid;
END;
CREATE TRIGGER translation_fts_au AFTER UPDATE OF text ON translation BEGIN
    DELETE FROM translation_fts WHERE rowid = old.rowid;
    INSERT INTO translation_fts(rowid, unit_id, text)
    SELECT new.rowid, new.unit_id, new.text
    WHERE new.text IS NOT NULL AND new.text != '';
END;
INSERT INTO translation_fts(rowid, unit_id, text)
SELECT rowid, unit_id, text FROM translation WHERE text IS NOT NULL AND text != '';
"#,
    r#"
-- 外部参考 TM 批量导入的幂等哈希记录（按 source_key 跳过未变更的官方/社区汉化源）。
CREATE TABLE tm_import_source (
    source_key   TEXT PRIMARY KEY,
    game_id      TEXT NOT NULL,
    target_lang  TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    entry_count  INTEGER NOT NULL DEFAULT 0,
    updated_at   INTEGER NOT NULL
) STRICT;
"#,
];

mod versions;
pub use versions::VersionRow;

mod undo;
pub use undo::UndoBatch;

mod layers;
pub use layers::{Delivery, DeliveryUnit, Sibling};

mod tracking;
pub use tracking::{ModSource, ModVersion};

mod browse;
pub use browse::{
    ConcordanceHit, NeighborUnit, RelatedUnit, UnitCursor, UnitFilter, UnitPage, UnitView,
};

mod usage;
pub use usage::Usage;

mod tmterm;
pub use tmterm::{HarvestRow, TermRow, TmHit, TmNew, UnitWithTranslation};

mod sync_bundle;
pub use sync_bundle::{
    SyncApplyStats, SyncBundle, SyncMod, SyncNote, SyncResource, SyncTerm, SyncTranslation,
    SyncUnit,
};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModRow {
    pub id: i64,
    pub game_id: String,
    pub name: String,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceRow {
    pub id: i64,
    pub mod_id: i64,
    pub rule: usize,
    pub format: String,
    pub source_path: String,
    pub target_path: String,
    pub source_lang: String,
    pub target_lang: String,
    /// 工作副本（绝对路径）。设置后译文从这里读、导出写到这里；mod 目录里的译文文件只作基线。
    pub working_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitRow {
    pub id: i64,
    pub seq: i64,
    pub key: String,
    pub source: String,
    pub source_hash: String,
    pub obsolete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationRow {
    pub text: Option<String>,
    pub status: Status,
    pub origin: Option<String>,
}

/// Read-only projection row for exporting a static Translation Hub pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubExportRow {
    pub source: String,
    pub target: String,
    pub state: String,
    pub origin: Option<String>,
    pub locked: bool,
    pub updated_at: i64,
}

/// 写一条事件所需的信息。
pub struct EventRec<'a> {
    pub unit_id: Option<i64>,
    pub lang: Option<&'a str>,
    pub kind: &'a str,
    pub actor: &'a str,
    pub old_text: Option<&'a str>,
    pub new_text: Option<&'a str>,
}

use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MEM_ID: AtomicU64 = AtomicU64::new(1);

pub struct Store {
    conn: Connection,
    cache_id: String,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let id = path
            .canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned();
        Store::init(Connection::open(path)?, id, Some(path))
    }

    /// 打开只读连接（供 WAL 并发读池使用：跳过迁移、强制 `query_only = ON`，不阻塞写连接）。
    pub fn open_readonly(path: &Path) -> Result<Store> {
        let id = path
            .canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -16000)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        register_fold(&conn)?;
        Ok(Store { conn, cache_id: id })
    }

    pub fn open_in_memory() -> Result<Store> {
        let id = format!("mem:{}", NEXT_MEM_ID.fetch_add(1, Ordering::Relaxed));
        Store::init(Connection::open_in_memory()?, id, None)
    }

    /// 用 SQLite 原生 `VACUUM INTO` 生成一份一致性紧致快照（WAL 安全）。
    ///
    /// 先写同目录临时文件、成功后 rename 替换 dest：VACUUM 失败（磁盘满等）
    /// 或中途崩溃时旧备份原样保留，不会先删旧的再写不出新的。
    /// `std::fs::rename` 在 Windows 上同样替换已有文件，无需预先删除 dest。
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "backup.db".into());
        let tmp = dest.with_file_name(format!("{name}.tmp"));
        // 清理上次残留：VACUUM INTO 要求目标不存在。
        let _ = std::fs::remove_file(&tmp);
        let tmp_str = tmp.to_string_lossy();
        if let Err(e) = self.conn.execute("VACUUM INTO ?1", [tmp_str.as_ref()]) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Err(e) = std::fs::rename(&tmp, dest) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }

    /// 当前数据库 Schema 版本号。
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    /// 数据库基础统计：(mod 数, 词条数, 译文数)。
    pub fn db_stats(&self) -> Result<(i64, i64, i64)> {
        let mods: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM mod", [], |r| r.get(0))?;
        let units: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM unit", [], |r| r.get(0))?;
        let translations: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM translation", [], |r| r.get(0))?;
        Ok((mods, units, translations))
    }

    /// Query non-obsolete translated units for static Hub pack export.
    ///
    /// When `mod_ref` is provided, matches `mod.root = mod_ref OR mod.name = mod_ref`
    /// (useful for external imports without a recorded `mod_source.workshop_id`).
    /// Otherwise filters by `CAST(mod_source.workshop_id AS TEXT) = workshop_id`.
    pub fn hub_export_rows(
        &self,
        game_id: &str,
        target_lang: &str,
        workshop_id: Option<&str>,
        mod_ref: Option<&str>,
    ) -> Result<Vec<HubExportRow>> {
        let mut rows = Vec::new();
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<HubExportRow> {
            let locked_i: i64 = r.get(4)?;
            Ok(HubExportRow {
                source: r.get(0)?,
                target: r.get(1)?,
                state: r.get(2)?,
                origin: r.get(3)?,
                locked: locked_i != 0,
                updated_at: r.get(5)?,
            })
        };
        if let Some(mref) = mod_ref.map(str::trim).filter(|s| !s.is_empty()) {
            let mut stmt = self.conn.prepare(
                "SELECT u.source, t.text, t.state, t.origin, t.locked, t.updated_at \
                 FROM unit u \
                 JOIN resource r ON u.resource_id = r.id \
                 JOIN mod m ON r.mod_id = m.id \
                 JOIN translation t ON t.unit_id = u.id \
                 WHERE m.game_id = ?1 \
                   AND t.lang = ?2 \
                   AND (m.root = ?3 OR m.name = ?3) \
                   AND u.obsolete = 0 \
                   AND t.state IN ('translated', 'reviewed', 'final') \
                   AND t.text IS NOT NULL \
                   AND trim(t.text) != '' \
                 ORDER BY t.updated_at ASC, u.id ASC",
            )?;
            let iter = stmt.query_map(params![game_id, target_lang, mref], map_row)?;
            for item in iter {
                rows.push(item?);
            }
        } else {
            let ws = workshop_id.map(str::trim).unwrap_or("");
            let mut stmt = self.conn.prepare(
                "SELECT u.source, t.text, t.state, t.origin, t.locked, t.updated_at \
                 FROM unit u \
                 JOIN resource r ON u.resource_id = r.id \
                 JOIN mod m ON r.mod_id = m.id \
                 JOIN mod_source ms ON ms.mod_id = m.id \
                 JOIN translation t ON t.unit_id = u.id \
                 WHERE m.game_id = ?1 \
                   AND t.lang = ?2 \
                   AND CAST(ms.workshop_id AS TEXT) = ?3 \
                   AND u.obsolete = 0 \
                   AND t.state IN ('translated', 'reviewed', 'final') \
                   AND t.text IS NOT NULL \
                   AND trim(t.text) != '' \
                 ORDER BY t.updated_at ASC, u.id ASC",
            )?;
            let iter = stmt.query_map(params![game_id, target_lang, ws], map_row)?;
            for item in iter {
                rows.push(item?);
            }
        }
        Ok(rows)
    }

    /// 数据库实例标识：同一文件的读写连接共享相同标识，内存库彼此隔离，供上层进程内缓存分桶。
    pub fn cache_id(&self) -> &str {
        &self.cache_id
    }

    /// 优雅退出前执行 SQLite 统计优化与 WAL 截断合并，防止 `.db-wal` 长期膨胀并保持最优索引规划。
    pub fn optimize_and_checkpoint(&self) {
        let _ = self
            .conn
            .execute_batch("PRAGMA optimize; PRAGMA wal_checkpoint(TRUNCATE);");
    }

    fn init(conn: Connection, cache_id: String, db_path: Option<&Path>) -> Result<Store> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -16000)?;
        // 后台服务与 CLI 可能同时写库：等锁最多 5 秒，而不是立刻报 SQLITE_BUSY。
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        register_fold(&conn)?;
        let mut s = Store { conn, cache_id };
        s.migrate(db_path)?;
        Ok(s)
    }

    fn auto_backup_before_migration(&self, db_path: &Path, from_v: i64, to_v: i64) {
        let Some(parent) = db_path.parent() else {
            return;
        };
        let dir = parent.join("backups");
        let dest = dir.join(format!("unilang-pre-v{from_v}-to-v{to_v}-{}.db", now()));
        if self.backup_to(&dest).is_err() {
            return;
        }
        // 仅保留最近 5 份迁移前自动备份，避免长期占盘。
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut snaps: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("unilang-pre-") && name.ends_with(".db") {
                        let mtime = e
                            .metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .unwrap_or(UNIX_EPOCH);
                        Some((mtime, e.path()))
                    } else {
                        None
                    }
                })
                .collect();
            snaps.sort_by_key(|a| std::cmp::Reverse(a.0));
            for (_, old) in snaps.into_iter().skip(5) {
                let _ = std::fs::remove_file(old);
            }
        }
    }

    fn migrate(&mut self, db_path: Option<&Path>) -> Result<()> {
        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        let supported = MIGRATIONS.len() as i64;
        if version > supported {
            return Err(StoreError::TooNew {
                found: version,
                supported,
            });
        }
        if version > 0
            && version < supported
            && let Some(p) = db_path
        {
            self.auto_backup_before_migration(p, version, supported);
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(())
    }

    /// 在一个事务里执行 `f`；`f` 出错则整体回滚。
    pub fn with_tx<T, E>(
        &mut self,
        f: impl FnOnce(&Store) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<StoreError>,
    {
        self.conn
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| E::from(StoreError::from(e)))?;
        match f(self) {
            Ok(v) => {
                self.conn
                    .execute_batch("COMMIT")
                    .map_err(|e| E::from(StoreError::from(e)))?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// 在 savepoint 里执行 `f`：出错只回滚 `f` 的改动，不取消外层事务。
    ///
    /// 供 `&self` 的多行写方法自带原子性：调用方包了 `with_tx` 时 savepoint
    /// 嵌套在其中；没包时 savepoint 本身就是事务边界，RELEASE 即提交。
    /// 没有这层保护时，逐行 autocommit 的批量写中途失败（约束冲突、磁盘满、
    /// 进程被杀）会留下半成品，且可能成为「上一次」被后续逻辑当完整快照用。
    pub(crate) fn atomic<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("SAVEPOINT unilang_atomic")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("RELEASE unilang_atomic")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO unilang_atomic; RELEASE unilang_atomic");
                Err(e)
            }
        }
    }

    pub fn upsert_game(&self, id: &str, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO game(id, name) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn upsert_mod(&self, game_id: &str, name: &str, root: &str) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO mod(game_id, name, root) VALUES (?1, ?2, ?3)
             ON CONFLICT(game_id, root) DO UPDATE SET name = excluded.name",
            params![game_id, name, root],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM mod WHERE game_id = ?1 AND root = ?2",
            params![game_id, root],
            |r| r.get(0),
        )?)
    }

    pub fn mods(&self) -> Result<Vec<ModRow>> {
        let mut st = self
            .conn
            .prepare("SELECT id, game_id, name, root FROM mod ORDER BY id")?;
        let rows = st.query_map([], |r| {
            Ok(ModRow {
                id: r.get(0)?,
                game_id: r.get(1)?,
                name: r.get(2)?,
                root: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn get_mod(&self, id: i64) -> Result<Option<ModRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, game_id, name, root FROM mod WHERE id = ?1",
                [id],
                |r| {
                    Ok(ModRow {
                        id: r.get(0)?,
                        game_id: r.get(1)?,
                        name: r.get(2)?,
                        root: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_resource(
        &self,
        mod_id: i64,
        rule: usize,
        format: &str,
        source_path: &str,
        target_path: &str,
        source_lang: &str,
        target_lang: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO resource(mod_id, rule, format, source_path, target_path, source_lang, target_lang)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(mod_id, source_path) DO UPDATE SET
               rule = excluded.rule, format = excluded.format, target_path = excluded.target_path,
               source_lang = excluded.source_lang, target_lang = excluded.target_lang",
            params![mod_id, rule as i64, format, source_path, target_path, source_lang, target_lang],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM resource WHERE mod_id = ?1 AND source_path = ?2",
            params![mod_id, source_path],
            |r| r.get(0),
        )?)
    }

    pub fn resources(&self, mod_id: i64) -> Result<Vec<ResourceRow>> {
        let mut st = self.conn.prepare(
            "SELECT id, mod_id, rule, format, source_path, target_path, source_lang, target_lang, working_path
             FROM resource WHERE mod_id = ?1 ORDER BY source_path",
        )?;
        let rows = st.query_map([mod_id], |r| {
            Ok(ResourceRow {
                id: r.get(0)?,
                mod_id: r.get(1)?,
                rule: r.get::<_, i64>(2)? as usize,
                format: r.get(3)?,
                source_path: r.get(4)?,
                target_path: r.get(5)?,
                source_lang: r.get(6)?,
                target_lang: r.get(7)?,
                working_path: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn units(&self, resource_id: i64) -> Result<Vec<UnitRow>> {
        let mut st = self.conn.prepare(
            "SELECT id, seq, key, source, source_hash, obsolete FROM unit
             WHERE resource_id = ?1 ORDER BY seq",
        )?;
        let rows = st.query_map([resource_id], |r| {
            Ok(UnitRow {
                id: r.get(0)?,
                seq: r.get(1)?,
                key: r.get(2)?,
                source: r.get(3)?,
                source_hash: r.get(4)?,
                obsolete: r.get::<_, i64>(5)? != 0,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn insert_unit(
        &self,
        resource_id: i64,
        seq: i64,
        key: &str,
        source: &str,
        hash: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO unit(resource_id, seq, key, source, source_hash) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![resource_id, seq, key, source, hash],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_unit(
        &self,
        id: i64,
        seq: i64,
        source: &str,
        hash: &str,
        obsolete: bool,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE unit SET seq = ?2, source = ?3, source_hash = ?4, obsolete = ?5 WHERE id = ?1",
            params![id, seq, source, hash, obsolete as i64],
        )?;
        Ok(())
    }

    pub fn translation(&self, unit_id: i64, lang: &str) -> Result<Option<TranslationRow>> {
        let row = self
            .conn
            .query_row(
                "SELECT text, state, origin, locked, doubt FROM translation WHERE unit_id = ?1 AND lang = ?2",
                params![unit_id, lang],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, i64>(4)? != 0,
                    ))
                },
            )
            .optional()?;
        row.map(|(text, state, origin, locked, doubt)| {
            let state = State::parse(&state)
                .ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{state}`")))?;
            Ok(TranslationRow {
                status: Status {
                    state,
                    locked,
                    doubt,
                    has_text: text.is_some(),
                },
                text,
                origin,
            })
        })
        .transpose()
    }

    pub fn put_translation(
        &self,
        unit_id: i64,
        lang: &str,
        text: Option<&str>,
        status: Status,
        origin: Option<Origin>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO translation(unit_id, lang, text, state, origin, locked, doubt, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(unit_id, lang) DO UPDATE SET
               text = excluded.text, state = excluded.state,
               origin = COALESCE(excluded.origin, translation.origin),
               locked = excluded.locked, doubt = excluded.doubt, updated_at = excluded.updated_at",
            params![
                unit_id,
                lang,
                text,
                status.state.as_str(),
                origin.map(Origin::as_str),
                status.locked as i64,
                status.doubt as i64,
                now()
            ],
        )?;
        Ok(())
    }

    pub fn log_event(&self, e: EventRec<'_>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO event(at, unit_id, lang, kind, actor, old_text, new_text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                now(),
                e.unit_id,
                e.lang,
                e.kind,
                e.actor,
                e.old_text,
                e.new_text
            ],
        )?;
        Ok(())
    }

    pub fn event_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM event", [], |r| r.get(0))?)
    }

    /// 可写进游戏文件的译文，按原文顺序。
    pub fn exportable(&self, resource_id: i64, lang: &str) -> Result<Vec<(String, String, State)>> {
        let mut st = self.conn.prepare(
            "SELECT u.key, t.text, t.state FROM unit u
             JOIN translation t ON t.unit_id = u.id AND t.lang = ?2
             WHERE u.resource_id = ?1 AND u.obsolete = 0 AND t.text IS NOT NULL
             ORDER BY u.seq",
        )?;
        let rows = st.query_map(params![resource_id, lang], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (k, t, s) = row?;
            let state =
                State::parse(&s).ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{s}`")))?;
            if state.exportable() {
                out.push((k, t, state));
            }
        }
        Ok(out)
    }

    /// 一个 mod 的状态计数。没有译文行的单元算「未翻译」，已废弃单元单独计。
    pub fn counts(&self, mod_id: i64) -> Result<StateCounts> {
        let mut st = self.conn.prepare(
            "SELECT CASE WHEN u.obsolete = 1 THEN 'obsolete' ELSE COALESCE(t.state, 'untranslated') END AS s,
                    COUNT(*)
             FROM unit u
             JOIN resource r ON r.id = u.resource_id
             LEFT JOIN translation t ON t.unit_id = u.id AND t.lang = r.target_lang
             WHERE r.mod_id = ?1
             GROUP BY s",
        )?;
        let mut c = StateCounts::default();
        let rows = st.query_map([mod_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (s, n) = row?;
            let state =
                State::parse(&s).ok_or_else(|| StoreError::Corrupt(format!("未知状态 `{s}`")))?;
            c.add(state, n as u64);
        }
        Ok(c)
    }

    pub fn unit_note(&self, unit_id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT note FROM unit_note WHERE unit_id = ?1",
                [unit_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_unit_note(&self, unit_id: i64, note: &str) -> Result<()> {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            self.conn
                .execute("DELETE FROM unit_note WHERE unit_id = ?1", [unit_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO unit_note(unit_id, note, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(unit_id) DO UPDATE SET note = excluded.note, updated_at = excluded.updated_at",
                params![unit_id, trimmed, now()],
            )?;
        }
        Ok(())
    }

    pub fn mod_brief(&self, mod_id: i64) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT brief FROM mod_brief WHERE mod_id = ?1",
                [mod_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_mod_brief(&self, mod_id: i64, brief: &str) -> Result<()> {
        let trimmed = brief.trim();
        if trimmed.is_empty() {
            self.conn
                .execute("DELETE FROM mod_brief WHERE mod_id = ?1", [mod_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO mod_brief(mod_id, brief, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(mod_id) DO UPDATE SET brief = excluded.brief, updated_at = excluded.updated_at",
                params![mod_id, trimmed, now()],
            )?;
        }
        Ok(())
    }

    pub fn game_brief(&self, game_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT brief FROM game_brief WHERE game_id = ?1",
                [game_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_game_brief(&self, game_id: &str, brief: &str) -> Result<()> {
        let trimmed = brief.trim();
        if trimmed.is_empty() {
            self.conn
                .execute("DELETE FROM game_brief WHERE game_id = ?1", [game_id])?;
        } else {
            self.conn.execute(
                "INSERT INTO game_brief(game_id, brief, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(game_id) DO UPDATE SET brief = excluded.brief, updated_at = excluded.updated_at",
                params![game_id, trimmed, now()],
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_is_idempotent_and_versioned() {
        let dir = std::env::temp_dir().join(format!("unilang-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let _ = std::fs::remove_file(&path);
        drop(Store::open(&path).unwrap());
        let s = Store::open(&path).unwrap();
        let v: i64 = s
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len() as i64);
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn roundtrip_rows_and_counts() {
        let mut s = Store::open_in_memory().unwrap();
        s.with_tx(|s| -> Result<()> {
            s.upsert_game("g", "G")?;
            let m = s.upsert_mod("g", "M", "/m")?;
            assert_eq!(s.upsert_mod("g", "M2", "/m")?, m, "同一路径复用同一 mod");
            let r = s.upsert_resource(m, 0, "json", "en.json", "zh.json", "en", "zh")?;
            let u1 = s.insert_unit(r, 0, "a", "A", "h1")?;
            let u2 = s.insert_unit(r, 1, "b", "B", "h2")?;
            s.insert_unit(r, 2, "c", "C", "h3")?;
            let st = Status::NEW.apply(unilang_core::Event::Import).unwrap();
            s.put_translation(u1, "zh", Some("甲"), st, Some(Origin::Import))?;
            s.put_translation(u2, "zh", None, Status::NEW, None)?;
            let got = s.translation(u1, "zh")?.unwrap();
            assert_eq!(got.text.as_deref(), Some("甲"));
            assert_eq!(got.status.state, State::Translated);
            assert_eq!(
                s.exportable(r, "zh")?,
                vec![("a".into(), "甲".into(), State::Translated)]
            );
            let c = s.counts(m)?;
            assert_eq!((c.translated, c.untranslated), (1, 2));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn backup_to_replaces_existing_and_keeps_old_on_failure() {
        let dir = std::env::temp_dir().join(format!(
            "unilang-store-backup-replace-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("snap.db");
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        s.upsert_mod("g", "M", "/m").unwrap();

        // 健康路径：覆盖已有文件，得到有效快照，临时文件不残留。
        std::fs::write(&dest, "OLD").unwrap();
        s.backup_to(&dest).unwrap();
        let snap = Store::open_readonly(&dest).unwrap();
        assert_eq!(snap.db_stats().unwrap().0, 1);
        drop(snap);
        assert!(!dir.join("snap.db.tmp").exists());

        // 失败路径：临时路径被目录占用导致 VACUUM 失败，旧备份必须原样保留。
        std::fs::write(&dest, "OLD-BACKUP").unwrap();
        std::fs::create_dir(dir.join("snap.db.tmp")).unwrap();
        assert!(s.backup_to(&dest).is_err());
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "OLD-BACKUP");

        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tx_rolls_back_on_error() {
        let mut s = Store::open_in_memory().unwrap();
        let r: Result<()> = s.with_tx(|s| {
            s.upsert_game("g", "G")?;
            Err(StoreError::Corrupt("boom".into()))
        });
        assert!(r.is_err());
        assert!(s.mods().unwrap().is_empty());
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM game", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn atomic_rolls_back_only_its_own_writes() {
        let mut s = Store::open_in_memory().unwrap();
        // 无外层事务：失败后半成品不留库。
        let r: Result<()> = s.atomic(|s| {
            s.upsert_game("g", "G")?;
            Err(StoreError::Corrupt("boom".into()))
        });
        assert!(r.is_err());
        assert!(s.mods().unwrap().is_empty());
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM game", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        // 嵌在 with_tx 里：内层失败被调用方吞掉后，外层其余改动仍可提交，
        // 内层改动不跟着进来。
        s.with_tx(|s| -> Result<()> {
            s.upsert_game("outer", "Outer")?;
            let r: Result<()> = s.atomic(|s| {
                s.upsert_game("inner", "Inner")?;
                Err(StoreError::Corrupt("boom".into()))
            });
            assert!(r.is_err());
            Ok(())
        })
        .unwrap();
        let games: Vec<String> = {
            let mut st = s.conn.prepare("SELECT id FROM game ORDER BY id").unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(games, vec!["outer".to_owned()]);
    }
}
