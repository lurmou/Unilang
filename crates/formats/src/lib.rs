//! 格式层：把游戏文本文件解析成 `key → value` 条目，并无损写回。
//!
//! # 无损写回的实现方式（M1）
//! 解析时记录每条译文在原文件中的字节区间；写回时只把变化的区间换成新内容，
//! 其余字节（空白、注释、属性顺序、换行风格、BOM）逐字节保持不变。
//! 新增 key 插在同一父节点末尾，缩进与换行风格从文件推断。
//!
//! 架构文档 §3 的 rowan 无损语法树面向「结构性编辑」（移动、删除、重排节点），
//! 留到需要时再引入；本模块的公开接口（`parse` / `write`）不随之改变。

mod ini;
mod json;
mod paradox_yaml;
mod text;
mod xml;

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FormatKind {
    /// 根元素下一层子元素：元素名是 key，文本是 value。
    /// 覆盖 Barotrauma `infotexts`、RimWorld `LanguageData` 等。
    XmlKeyed,
    /// JSON / JSONC。字符串叶子是条目，嵌套路径用 `/` 连接（JSON Pointer 转义）。
    /// 覆盖 Minecraft lang、i18next / vue-i18n 等应用语言文件。
    Json,
    /// Paradox Interactive 本地化 YAML（`l_english:` / `key:0 "value"`）。
    /// 覆盖 Stellaris、HOI4、EU4、CK3、Victoria 3。
    ParadoxYaml,
    /// INI / Properties / Key=Value（支持 `[Section]` 分节与注释无损保留）。
    Ini,
}

impl FormatKind {
    pub fn parse_name(name: &str) -> Option<FormatKind> {
        match name {
            "xml-keyed" => Some(FormatKind::XmlKeyed),
            "json" => Some(FormatKind::Json),
            "paradox-yaml" => Some(FormatKind::ParadoxYaml),
            "ini" => Some(FormatKind::Ini),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FormatKind::XmlKeyed => "xml-keyed",
            FormatKind::Json => "json",
            FormatKind::ParadoxYaml => "paradox-yaml",
            FormatKind::Ini => "ini",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub value: String,
    /// 1 起始的行号，用于报错与 QA 定位。
    pub line: usize,
    /// Barotrauma `<Override>` 容器内的条目：游戏里覆盖普通条目（见 ops 个人模式）。
    /// 其他格式恒为 false。
    pub is_override: bool,
}

/// 解析时跳过、不作为条目的节点（例如含子元素的 XML 节点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub key: String,
    pub line: usize,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    pub entries: Vec<Entry>,
    /// 同一文件里出现多次的 key（写回只更新第一次出现）。
    pub duplicates: Vec<String>,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub text: String,
    pub updated: usize,
    pub inserted: usize,
}

impl WriteOutcome {
    pub fn changed(&self) -> bool {
        self.updated + self.inserted > 0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("第 {line} 行解析失败：{msg}")]
    Syntax { line: usize, msg: String },
    #[error("key `{0}` 不能作为 XML 元素名")]
    InvalidXmlName(String),
    #[error("key `{key}` 与已有节点冲突：{msg}")]
    PathConflict { key: String, msg: String },
    #[error("文件没有可插入新条目的根节点")]
    NoRoot,
}

pub use xml::set_root_attrs as set_xml_root_attrs;

pub fn parse(kind: FormatKind, text: &str) -> Result<Parsed, FormatError> {
    match kind {
        FormatKind::XmlKeyed => xml::parse(text).map(|d| d.parsed),
        FormatKind::Json => json::parse(text).map(|d| d.parsed),
        FormatKind::ParadoxYaml => paradox_yaml::parse(text),
        FormatKind::Ini => ini::parse(text),
    }
}

/// 把 `updates` 写进 `text`：已有 key 改值，没有的 key 新增。值相同的条目不动。
pub fn write(
    kind: FormatKind,
    text: &str,
    updates: &[(String, String)],
) -> Result<WriteOutcome, FormatError> {
    match kind {
        FormatKind::XmlKeyed => xml::write(text, updates),
        FormatKind::Json => json::write(text, updates),
        FormatKind::ParadoxYaml => paradox_yaml::write(text, updates),
        FormatKind::Ini => ini::write(text, updates),
    }
}

/// 一处字节替换。
pub(crate) struct Splice {
    pub range: Range<usize>,
    pub with: String,
}

/// 按区间从后往前替换，保证前面的偏移不失效。区间不得重叠。
pub(crate) fn apply_splices(text: &str, mut splices: Vec<Splice>) -> String {
    splices.sort_by_key(|s| std::cmp::Reverse(s.range.start));
    let mut out = text.to_owned();
    for s in splices {
        out.replace_range(s.range, &s.with);
    }
    out
}
