//! Barotrauma 适配。
//!
//! - 启用列表：游戏目录 `config_player.xml` 的 `<contentpackages>`：`<corepackage>` + `<regularpackages>/<package path=...>`，
//!   顺序即加载顺序。路径可以是相对游戏目录（`LocalMods/X/filelist.xml`），也可以是绝对路径
//!   （创意工坊条目装在 `%LOCALAPPDATA%/Daedalic Entertainment GmbH/Barotrauma/WorkshopMods/Installed/<id>/`）。
//! - 每个包的 `filelist.xml` 列出 `<Text file="%ModDir%/...">`；文本文件根元素 `language` 属性标明语言。
//! - 文本 key 在所有包之间是全局的：别的包（或本体）已经提供了中文的 key，就不再翻译。
//! - 汉化包：`LocalMods/UnilangAutoCN/`，加到 `<regularpackages>` 末尾。

use std::path::{Path, PathBuf};

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

use crate::{
    EnabledMod, EntityRef, EntityRole, Game, GameError, GameMeta, InstallReport, PACK_MARKER,
    PackFile, Result, TextFile, backup, io, write_atomic,
};

pub const PACK_FOLDER: &str = "UnilangAutoCN";
pub const PACK_NAME: &str = "Unilang 自动汉化";
const PACK_REL: &str = "LocalMods/UnilangAutoCN/filelist.xml";
const TEMPLATE: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<infotexts language=\"Simplified Chinese\" nowhitespace=\"true\" translatedname=\"中文(简体)\">\n</infotexts>\n";

pub struct Barotrauma {
    dir: PathBuf,
    game_version: Option<String>,
    processes: &'static [&'static str],
}

const PROCESSES: &[&str] = &["barotrauma.exe", "barotrauma", "dedicatedserver.exe"];

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.into_inner().eq_ignore_ascii_case(name))
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

/// 读取 XML 文件里第一个满足 `pick` 的元素的属性。读不到返回 `None`。
fn first_element<T>(
    path: &Path,
    mut pick: impl FnMut(&BytesStart<'_>) -> Option<T>,
) -> Result<Option<T>> {
    let text = read_text(path)?;
    let mut r = Reader::from_str(&text);
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if let Some(v) = pick(&e) {
                    return Ok(Some(v));
                }
            }
            Ok(Event::Eof) => return Ok(None),
            Err(e) => {
                return Err(GameError::Format {
                    path: path.into(),
                    msg: e.to_string(),
                });
            }
            _ => {}
        }
    }
}

fn read_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(io(path))?;
    let s = String::from_utf8_lossy(&bytes).into_owned();
    Ok(s.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(s))
}

type EntityMember = (&'static str, EntityRole, &'static str);
type EntityFamily = (&'static str, &'static [EntityMember]);

/// 潜渊症官方 Text XML 标签家族：(类别名, [(前缀, 角色, 中文标签)])。
/// 严格按游戏规范配对，不做模糊词干猜测。
const ENTITY_FAMILIES: &[EntityFamily] = &[
    (
        "entity",
        &[
            ("entityname", EntityRole::Name, "物品名称"),
            ("entitydescription", EntityRole::Description, "物品描述"),
        ],
    ),
    (
        "affliction",
        &[
            ("afflictionname", EntityRole::Name, "病症名称"),
            ("afflictiondescription", EntityRole::Description, "病症描述"),
            ("afflictioncauseofdeath", EntityRole::Detail, "病症死因"),
            ("afflictioncauseofdeathself", EntityRole::Detail, "自致死因"),
        ],
    ),
    (
        "talent",
        &[
            ("talentname", EntityRole::Name, "天赋名称"),
            ("talentdescription", EntityRole::Description, "天赋描述"),
        ],
    ),
    (
        "job",
        &[
            ("jobname", EntityRole::Name, "职业名称"),
            ("jobdescription", EntityRole::Description, "职业描述"),
        ],
    ),
    (
        "skill",
        &[
            ("skillname", EntityRole::Name, "技能名称"),
            ("skilldescription", EntityRole::Description, "技能描述"),
        ],
    ),
    (
        "mission",
        &[
            ("missionname", EntityRole::Name, "任务名称"),
            ("missiondescription", EntityRole::Description, "任务描述"),
            ("missionsuccess", EntityRole::Detail, "任务成功"),
            ("missionfailure", EntityRole::Detail, "任务失败"),
        ],
    ),
    (
        "upgrade",
        &[
            ("upgradename", EntityRole::Name, "升级名称"),
            ("upgradedescription", EntityRole::Description, "升级描述"),
        ],
    ),
    (
        "character",
        &[
            ("charactername", EntityRole::Name, "角色名称"),
            ("character", EntityRole::Name, "角色名称"),
            ("characterdescription", EntityRole::Description, "角色描述"),
        ],
    ),
];

/// 按潜渊症官方 XML 标签规范解析同实体归属。
pub fn entity_ref(key: &str) -> Option<EntityRef> {
    let trimmed = key.trim();
    let (prefix, rest) = trimmed.split_once('.')?;
    let id_raw = rest.trim();
    if id_raw.is_empty() {
        return None;
    }
    let p_low = prefix.to_ascii_lowercase();
    let id_low = id_raw.to_ascii_lowercase();

    // 派系标签使用 `faction.<id>` / `faction.<id>.shortdescription` / `faction.<id>.description`
    if p_low == "faction" {
        if let Some(stem) = id_low.strip_suffix(".shortdescription")
            && !stem.is_empty()
        {
            return Some(EntityRef {
                entity_id: format!("faction:{stem}"),
                role: EntityRole::Description,
                label: "派系简介",
            });
        }
        if let Some(stem) = id_low.strip_suffix(".description")
            && !stem.is_empty()
        {
            return Some(EntityRef {
                entity_id: format!("faction:{stem}"),
                role: EntityRole::Description,
                label: "派系描述",
            });
        }
        if !id_low.contains('.') {
            return Some(EntityRef {
                entity_id: format!("faction:{id_low}"),
                role: EntityRole::Name,
                label: "派系名称",
            });
        }
        return None;
    }

    for (cat, members) in ENTITY_FAMILIES {
        for (mp, role, label) in *members {
            if p_low == *mp {
                return Some(EntityRef {
                    entity_id: format!("{cat}:{id_low}"),
                    role: *role,
                    label,
                });
            }
        }
    }
    None
}

/// 返回潜渊症中与 `key` 同实体的其他精确候选 key（全部小写，不含自身）。
pub fn related_keys(key: &str) -> Vec<String> {
    let trimmed = key.trim();
    let Some((prefix, rest)) = trimmed.split_once('.') else {
        return Vec::new();
    };
    let id_low = rest.trim().to_ascii_lowercase();
    if id_low.is_empty() {
        return Vec::new();
    }
    let p_low = prefix.to_ascii_lowercase();
    let self_low = format!("{p_low}.{id_low}");

    if p_low == "faction" {
        let stem = id_low
            .strip_suffix(".shortdescription")
            .or_else(|| id_low.strip_suffix(".description"))
            .unwrap_or(&id_low);
        if stem.is_empty() || stem.contains('.') {
            return Vec::new();
        }
        return [
            format!("faction.{stem}"),
            format!("faction.{stem}.shortdescription"),
            format!("faction.{stem}.description"),
        ]
        .into_iter()
        .filter(|k| k != &self_low)
        .collect();
    }

    for (_cat, members) in ENTITY_FAMILIES {
        if members.iter().any(|(mp, _, _)| p_low == *mp) {
            return members
                .iter()
                .map(|(mp, _, _)| format!("{mp}.{id_low}"))
                .filter(|k| k != &self_low)
                .collect();
        }
    }
    Vec::new()
}

/// 潜渊症静态元信息实现（统一收口实体配对、交稿分组名与专有名词前缀）。
pub struct BarotraumaMeta;

pub static BAROTRAUMA_META: BarotraumaMeta = BarotraumaMeta;

impl GameMeta for BarotraumaMeta {
    fn id(&self) -> &'static str {
        "barotrauma"
    }

    fn entity_ref(&self, key: &str) -> Option<EntityRef> {
        entity_ref(key)
    }

    fn related_keys(&self, key: &str) -> Vec<String> {
        related_keys(key)
    }

    fn key_group_label(&self, key: &str) -> Option<&'static str> {
        let prefix = key.split('.').next().unwrap_or(key).to_ascii_lowercase();
        match prefix.as_str() {
            "entityname" => Some("物品名称"),
            "entitydescription" => Some("物品描述"),
            "talentname" => Some("天赋名称"),
            "talentdescription" => Some("天赋描述"),
            "afflictionname" => Some("病症名称"),
            "afflictiondescription" => Some("病症描述"),
            "afflictioncauseofdeath" | "afflictioncauseofdeathself" => Some("死因"),
            "jobname" | "jobdescription" => Some("职业"),
            "skillname" | "skilldescription" => Some("技能"),
            "missionname" | "missiondescription" | "missionsuccess" | "missionfailure" => {
                Some("任务")
            }
            "upgradename" | "upgradedescription" => Some("升级"),
            "eventtext" => Some("事件"),
            "npcconversation" | "dialog" => Some("对话"),
            _ => None,
        }
    }

    fn is_proper_noun_key(&self, key: &str) -> bool {
        let low = key.trim().to_ascii_lowercase();
        matches!(
            low.split('.').next(),
            Some(
                "entityname"
                    | "talentname"
                    | "afflictionname"
                    | "jobname"
                    | "skillname"
                    | "charactername"
            )
        )
    }
}

/// Barotrauma 的语言名 → 规范标签。
///
/// 与全仓同一口径委托 `unilang_core::lang::canonical`（架构文档：语言标签
/// 统一用 canonical），不在这里维护第二张小表：此前只认六种语言名，
/// `German`/`French` 等本体语言名原样小写保留、代码形态 `zh-Hans`/`pt-BR`
/// 也被小写化，与调用方 canonical 后的 `de`/`fr`/`zh-Hans`/`pt-BR` 永远
/// 对不上，个人模式的源/目标文件筛选与官译导入会整批漏掉这些文本。
pub fn lang_tag(name: &str) -> String {
    unilang_core::lang::canonical(name)
}

struct Package {
    name: String,
    root: PathBuf,
    workshop_id: Option<u64>,
    core: bool,
    texts: Vec<String>,
}

impl Barotrauma {
    pub fn new(dir: PathBuf) -> Result<Barotrauma> {
        if !dir.join("config_player.xml").exists() && !dir.join("Content").is_dir() {
            return Err(GameError::NotFound(format!(
                "{} 不像 Barotrauma 游戏目录",
                dir.display()
            )));
        }
        let vanilla = dir.join("Content/ContentPackages/Vanilla.xml");
        let game_version = if vanilla.exists() {
            first_element(&vanilla, |e| {
                (e.name().into_inner() == "contentpackage")
                    .then(|| attr(e, "gameversion"))
                    .flatten()
            })?
        } else {
            None
        };
        Ok(Barotrauma {
            dir,
            game_version,
            processes: PROCESSES,
        })
    }

    /// 换一组进程名（测试用一个不存在的名字，避免开着游戏时测试失败）。生产代码用 [`Barotrauma::new`]。
    pub fn with_processes(mut self, names: &'static [&'static str]) -> Self {
        self.processes = names;
        self
    }

    fn config(&self) -> PathBuf {
        self.dir.join("config_player.xml")
    }

    fn resolve(&self, p: &str) -> PathBuf {
        let path = PathBuf::from(p);
        if path.is_absolute() {
            path
        } else {
            p.split(['/', '\\'])
                .fold(self.dir.clone(), |a, s| a.join(s))
        }
    }

    /// `config_player.xml` 里的包路径，按顺序；第一个是本体。
    fn package_paths(&self) -> Result<Vec<(String, bool)>> {
        let path = self.config();
        let text = read_text(&path)?;
        let mut r = Reader::from_str(&text);
        let mut out = Vec::new();
        let mut in_regular = false;
        loop {
            match r.read_event() {
                Ok(Event::Start(e)) if e.name().into_inner() == "regularpackages" => {
                    in_regular = true
                }
                Ok(Event::End(e)) if e.name().into_inner() == "regularpackages" => {
                    in_regular = false
                }
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    let n = e.name().into_inner().to_owned();
                    if n == "corepackage" {
                        if let Some(p) = attr(&e, "path") {
                            out.push((p, true));
                        }
                    } else if n == "package"
                        && in_regular
                        && let Some(p) = attr(&e, "path")
                    {
                        out.push((p, false));
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => {
                    return Err(GameError::Format {
                        path,
                        msg: e.to_string(),
                    });
                }
                _ => {}
            }
        }
        Ok(out)
    }

    fn read_package(&self, filelist: &Path, core: bool) -> Result<Package> {
        let text = read_text(filelist)?;
        let mut r = Reader::from_str(&text);
        let root = filelist.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut pkg = Package {
            name: String::new(),
            root,
            workshop_id: None,
            core,
            texts: Vec::new(),
        };
        loop {
            match r.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.name().into_inner() {
                    "contentpackage" => {
                        pkg.name = attr(&e, "name").unwrap_or_default();
                        pkg.workshop_id = attr(&e, "steamworkshopid")
                            .and_then(|v| v.parse().ok())
                            .filter(|&v| v != 0);
                    }
                    "Text" | "text" => {
                        if let Some(f) = attr(&e, "file") {
                            pkg.texts.push(f);
                        }
                    }
                    _ => {}
                },
                Ok(Event::Eof) => break,
                Err(e) => {
                    return Err(GameError::Format {
                        path: filelist.into(),
                        msg: e.to_string(),
                    });
                }
                _ => {}
            }
        }
        if pkg.name.is_empty() {
            pkg.name = pkg
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        Ok(pkg)
    }

    /// `%ModDir%/x/y.xml` → mod 内相对路径；本体包的路径相对游戏目录。
    fn text_rel(&self, pkg: &Package, file: &str) -> Option<String> {
        let f = file.replace('\\', "/");
        if let Some(rest) = f
            .strip_prefix("%ModDir%/")
            .or_else(|| f.strip_prefix("%moddir%/"))
        {
            return Some(rest.to_owned());
        }
        if pkg.core {
            // 本体：路径相对游戏目录，把 root 视为游戏目录。
            return Some(f);
        }
        let abs = self.resolve(&f);
        abs.strip_prefix(&pkg.root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    }
}

impl Game for Barotrauma {
    fn id(&self) -> &str {
        "barotrauma"
    }

    fn game_dir(&self) -> &Path {
        &self.dir
    }

    fn process_names(&self) -> &[&str] {
        self.processes
    }

    fn enabled_mods(&self) -> Result<Vec<EnabledMod>> {
        let mut out = Vec::new();
        for (order, (p, core)) in self.package_paths()?.into_iter().enumerate() {
            let filelist = self.resolve(&p);
            if !filelist.exists() {
                continue;
            }
            let mut pkg = self.read_package(&filelist, core)?;
            if pkg.name == PACK_NAME
                || filelist
                    .parent()
                    .and_then(|d| d.file_name())
                    .is_some_and(|n| n == PACK_FOLDER)
            {
                continue;
            }
            if core {
                pkg.root = self.dir.clone();
            }
            let mut texts = Vec::new();
            for f in &pkg.texts {
                let Some(rel) = self.text_rel(&pkg, f) else {
                    continue;
                };
                let abs = rel.split('/').fold(pkg.root.clone(), |a, s| a.join(s));
                if !abs.exists() {
                    continue;
                }
                let lang = first_element(&abs, |e| {
                    (e.name().into_inner() == "infotexts")
                        .then(|| attr(e, "language"))
                        .flatten()
                })
                .ok()
                .flatten()
                .map(|l| lang_tag(&l))
                .unwrap_or_default();
                texts.push(TextFile { rel, lang });
            }
            out.push(EnabledMod {
                name: pkg.name,
                root: pkg.root,
                workshop_id: pkg.workshop_id,
                order,
                core,
                texts,
            });
        }
        Ok(out)
    }

    fn pack_dir(&self) -> PathBuf {
        self.dir.join("LocalMods").join(PACK_FOLDER)
    }

    fn pack_text_path(&self, m: &EnabledMod, source_rel: &str) -> String {
        let slug: String = m
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let file: String = source_rel
            .trim_end_matches(".xml")
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        format!("Texts/{:03}_{slug}/{file}.xml", m.order)
    }

    fn pack_manifest(&self, text_files: &[String]) -> Vec<PackFile> {
        let gv = self.game_version.as_deref().unwrap_or("1.0.0.0");
        let mut s = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<contentpackage name=\"{PACK_NAME}\" modversion=\"1.0.0\" corepackage=\"False\" gameversion=\"{gv}\">\n"
        );
        for f in text_files {
            s.push_str(&format!("  <Text file=\"%ModDir%/{f}\" />\n"));
        }
        s.push_str("</contentpackage>\n");
        vec![
            PackFile { rel: "filelist.xml".into(), content: s },
            PackFile {
                rel: PACK_MARKER.into(),
                content: "由 Unilang 生成的个人汉化包。用 `unilang play remove` 卸载；不要手动放其他文件进来。\n".into(),
            },
        ]
    }

    fn text_template(&self) -> &str {
        TEMPLATE
    }

    fn install(&self, files: &[PackFile], backup_dir: &Path) -> Result<InstallReport> {
        let dir = self.pack_dir();
        if dir.exists() && !dir.join(PACK_MARKER).exists() {
            return Err(GameError::Refused(format!(
                "{} 已存在且不是 Unilang 生成的，不覆盖",
                dir.display()
            )));
        }
        if !same_files(&dir, files) {
            // 整包重建：先写到临时目录，再替换，避免留下旧版本的残余文件。
            let staging = dir.with_file_name(format!("{PACK_FOLDER}.unilang-staging"));
            if staging.exists() {
                std::fs::remove_dir_all(&staging).map_err(io(&staging))?;
            }
            for f in files {
                write_atomic(
                    &f.rel.split('/').fold(staging.clone(), |a, s| a.join(s)),
                    &f.content,
                )?;
            }
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(io(&dir))?;
            }
            std::fs::rename(&staging, &dir).map_err(io(&dir))?;
        }

        let cfg = self.config();
        let text = read_text(&cfg)?;
        let (new_text, enabled_now) =
            enable_in_config(&text, PACK_REL).ok_or_else(|| GameError::Format {
                path: cfg.clone(),
                msg: "找不到 <contentpackages>".into(),
            })?;
        let backup = if enabled_now {
            let b = backup(&cfg, backup_dir, 10)?;
            write_atomic(&cfg, &new_text)?;
            Some(b)
        } else {
            None
        };
        Ok(InstallReport {
            pack_dir: dir,
            files: files.len(),
            enabled_now,
            backup,
        })
    }

    fn uninstall(&self, backup_dir: &Path) -> Result<bool> {
        let mut changed = false;
        let cfg = self.config();
        let text = read_text(&cfg)?;
        if let Some(t) = disable_in_config(&text, PACK_REL) {
            backup(&cfg, backup_dir, 10)?;
            write_atomic(&cfg, &t)?;
            changed = true;
        }
        let dir = self.pack_dir();
        if dir.join(PACK_MARKER).exists() {
            std::fs::remove_dir_all(&dir).map_err(io(&dir))?;
            changed = true;
        }
        Ok(changed)
    }
}

/// 包目录里的文件集合与内容是否和 `files` 完全一致（一致就不重写，游戏和 Steam 看到的文件时间不变）。
fn same_files(dir: &Path, files: &[PackFile]) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            return false;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                count += 1;
            }
        }
    }
    count == files.len()
        && files.iter().all(|f| {
            std::fs::read_to_string(f.rel.split('/').fold(dir.to_path_buf(), |a, s| a.join(s)))
                .is_ok_and(|c| c == f.content)
        })
}

fn newline(t: &str) -> &'static str {
    if t.contains("\r\n") { "\r\n" } else { "\n" }
}

/// 配置文件里与汉化包启停有关的真实元素位置（字节偏移）。
///
/// 启停只认 `<regularpackages>` 里的 `<package path=...>` 元素本身：
/// 注释、CDATA、corepackage 或其他属性里出现同样的路径字符串都不算已启用，
/// 单引号、反斜杠、大小写不同的 path 则都算（Windows 上是同一个文件）。
/// 用字符串搜索定位会把注释里的 `</regularpackages>` 当插入点、
/// 把整行（可能含其他包）当删除范围，所以这里按 XML 事件偏移定位。
#[derive(Default)]
struct ConfigScan {
    /// 汉化包 `<package>` 元素的完整跨度（可能有重复条目，全部记录）。
    pack_spans: Vec<(usize, usize)>,
    /// 第一个 `</regularpackages>` 的起始偏移。
    regular_end: Option<usize>,
    /// 自闭合 `<regularpackages ... />` 的跨度。
    regular_empty: Option<(usize, usize)>,
    /// 第一个 `</contentpackages>` 的起始偏移。
    content_end: Option<usize>,
    /// 自闭合 `<contentpackages ... />` 的跨度。
    content_empty: Option<(usize, usize)>,
}

fn path_matches(value: &str, rel: &str) -> bool {
    let mut v = value.trim().replace('\\', "/");
    while let Some(rest) = v.strip_prefix("./") {
        v = rest.to_owned();
    }
    v.eq_ignore_ascii_case(rel)
}

fn scan_config(text: &str, rel: &str) -> Option<ConfigScan> {
    let mut r = Reader::from_str(text);
    {
        let cfg = r.config_mut();
        cfg.trim_text(false);
        cfg.check_end_names = true;
        cfg.expand_empty_elements = false;
    }
    let mut scan = ConfigScan::default();
    let mut stack: Vec<String> = Vec::new();
    // 非自闭合的汉化包 <package> 起始偏移与其在栈中的深度，等它的 </package>。
    let mut pending_pack: Option<(usize, usize)> = None;
    loop {
        let before = r.buffer_position() as usize;
        let ev = r.read_event().ok()?;
        let after = r.buffer_position() as usize;
        match ev {
            Event::Start(e) => {
                let name = e.name().into_inner().to_owned();
                if name == "package"
                    && stack.iter().any(|n| n == "regularpackages")
                    && attr(&e, "path").is_some_and(|v| path_matches(&v, rel))
                    && pending_pack.is_none()
                {
                    pending_pack = Some((before, stack.len() + 1));
                }
                stack.push(name);
            }
            Event::Empty(e) => {
                let name = e.name().into_inner();
                match name {
                    "package"
                        if stack.iter().any(|n| n == "regularpackages")
                            && attr(&e, "path").is_some_and(|v| path_matches(&v, rel)) =>
                    {
                        scan.pack_spans.push((before, after));
                    }
                    "regularpackages" if scan.regular_empty.is_none() => {
                        scan.regular_empty = Some((before, after));
                    }
                    "contentpackages" if scan.content_empty.is_none() => {
                        scan.content_empty = Some((before, after));
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let name = e.name().into_inner();
                if name == "package"
                    && let Some((start, depth)) = pending_pack
                    && depth == stack.len()
                {
                    scan.pack_spans.push((start, after));
                    pending_pack = None;
                }
                match name {
                    "regularpackages" if scan.regular_end.is_none() => {
                        scan.regular_end = Some(before);
                    }
                    "contentpackages" if scan.content_end.is_none() => {
                        scan.content_end = Some(before);
                    }
                    _ => {}
                }
                stack.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Some(scan)
}

/// 在 `<regularpackages>` 末尾加入汉化包。已存在返回 `(原文, false)`。只做字符串插入，其余内容不动。
pub fn enable_in_config(text: &str, rel: &str) -> Option<(String, bool)> {
    let scan = scan_config(text, rel)?;
    if !scan.pack_spans.is_empty() {
        return Some((text.to_owned(), false));
    }
    let nl = newline(text);
    if let Some(end) = scan.regular_end {
        let line_start = text[..end].rfind('\n').map_or(0, |i| i + 1);
        let closing_indent = &text[line_start..end];
        // 闭合标签独占一行（含行首）时插到该行之前；与内容同行时才需要先补换行。
        let (at, indent, inline) = if closing_indent.chars().all(|c| c == ' ' || c == '\t') {
            (line_start, format!("{closing_indent}  "), false)
        } else {
            (end, "  ".to_owned(), true)
        };
        let mut block = format!(
            "{indent}<!--{PACK_NAME}-->{nl}{indent}<package{nl}{indent}  path=\"{rel}\" />{nl}"
        );
        if inline {
            block.insert_str(0, nl);
        }
        let mut out = text.to_owned();
        out.insert_str(at, &block);
        return Some((out, true));
    }
    // `<regularpackages ... />` 或完全没有：补一段。自闭合标签上的属性保留。
    let block =
        format!("<regularpackages>{nl}      <package path=\"{rel}\" />{nl}    </regularpackages>");
    if let Some((a, b)) = scan.regular_empty {
        let open = text[a..b].trim_end().trim_end_matches("/>").trim_end();
        let mut out = text.to_owned();
        out.replace_range(
            a..b,
            &format!("{open}>{nl}      <package path=\"{rel}\" />{nl}    </regularpackages>"),
        );
        return Some((out, true));
    }
    if let Some(end) = scan.content_end {
        let mut out = text.to_owned();
        out.insert_str(end, &format!("  {block}{nl}  "));
        return Some((out, true));
    }
    if let Some((a, b)) = scan.content_empty {
        let open = text[a..b].trim_end().trim_end_matches("/>").trim_end();
        let mut out = text.to_owned();
        out.replace_range(
            a..b,
            &format!("{open}>{nl}  {block}{nl}</contentpackages>"),
        );
        return Some((out, true));
    }
    None
}

/// 从加载列表移除汉化包（连同我们加的注释行，重复条目一并移除）。不在列表里返回 `None`。
pub fn disable_in_config(text: &str, rel: &str) -> Option<String> {
    let scan = scan_config(text, rel)?;
    if scan.pack_spans.is_empty() {
        return None;
    }
    let marker = format!("<!--{PACK_NAME}-->");
    let mut spans: Vec<(usize, usize)> = scan
        .pack_spans
        .into_iter()
        .map(|(mut start, mut end)| {
            // 我们插入时在元素前放的标记注释一并删掉。
            let before = text[..start].trim_end();
            if before.ends_with(&marker) {
                start = before.len() - marker.len();
            }
            // 元素独占整行时连同缩进与换行一起删，恢复插入前的逐字节形态；
            // 与其他包同行时只删元素本身，不碰同行内容。
            let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
            if text[line_start..start]
                .chars()
                .all(|c| c == ' ' || c == '\t')
            {
                let bytes = text.as_bytes();
                let mut e = end;
                while e < bytes.len() && matches!(bytes[e], b' ' | b'\t' | b'\r') {
                    e += 1;
                }
                if e == bytes.len() || bytes[e] == b'\n' {
                    start = line_start;
                    end = if e < bytes.len() { e + 1 } else { e };
                }
            }
            (start, end)
        })
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.0 <= last.1
        {
            last.1 = last.1.max(span.1);
        } else {
            merged.push(span);
        }
    }
    let mut out = text.to_owned();
    for (a, b) in merged.into_iter().rev() {
        out.replace_range(a..b, "");
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = "<config>\r\n  <contentpackages>\r\n    <!--Vanilla-->\r\n    <corepackage\r\n      path=\"Content/ContentPackages/Vanilla.xml\" />\r\n    <regularpackages>\r\n      <!--A-->\r\n      <package\r\n        path=\"LocalMods/A/filelist.xml\" />\r\n      <package\r\n        path=\"WS/123/filelist.xml\" />\r\n    </regularpackages>\r\n  </contentpackages>\r\n</config>\r\n";

    #[test]
    fn enable_disable_roundtrip_is_exact() {
        let (on, added) = enable_in_config(CFG, PACK_REL).unwrap();
        assert!(added);
        assert!(on.contains("      <!--Unilang 自动汉化-->\r\n      <package\r\n        path=\"LocalMods/UnilangAutoCN/filelist.xml\" />\r\n    </regularpackages>"), "{on}");
        let (again, added2) = enable_in_config(&on, PACK_REL).unwrap();
        assert!(!added2);
        assert_eq!(again, on);
        assert_eq!(
            disable_in_config(&on, PACK_REL).unwrap(),
            CFG,
            "卸载后逐字节恢复"
        );
        assert_eq!(disable_in_config(CFG, PACK_REL), None);
    }

    #[test]
    fn enable_handles_empty_and_self_closing() {
        let empty =
            "<contentpackages>\n  <regularpackages>\n  </regularpackages>\n</contentpackages>\n";
        let (t, _) = enable_in_config(empty, PACK_REL).unwrap();
        assert!(t.contains("    <package\n      path=\"LocalMods/UnilangAutoCN/filelist.xml\" />\n  </regularpackages>"), "{t}");
        let sc = "<contentpackages>\n  <regularpackages />\n</contentpackages>\n";
        let (t, _) = enable_in_config(sc, PACK_REL).unwrap();
        assert!(t.contains("<package path=\"LocalMods/UnilangAutoCN/filelist.xml\" />"));
        assert!(disable_in_config(&t, PACK_REL).is_some());
    }

    #[test]
    fn enable_disable_only_recognise_real_package_elements() {
        // 单引号、反斜杠、大小写不同的 path 都是已启用，不重复添加；卸载能删掉。
        for form in [
            format!("<package path='{PACK_REL}' />"),
            "<package path=\"LocalMods\\UnilangAutoCN\\filelist.xml\" />".to_owned(),
            "<package path=\"localmods/unilangautocn/filelist.xml\" />".to_owned(),
            format!("<package path=\"{PACK_REL}\"></package>"),
        ] {
            let cfg = format!(
                "<contentpackages><regularpackages>{form}</regularpackages></contentpackages>"
            );
            let (out, added) = enable_in_config(&cfg, PACK_REL).unwrap();
            assert!(!added, "{form}");
            assert_eq!(out, cfg);
            let off = disable_in_config(&cfg, PACK_REL).unwrap();
            assert!(!off.contains("UnilangAutoCN"), "{form}: {off}");
        }

        // 注释 / corepackage 里出现路径不算已启用，卸载也不动它们。
        let commented = format!(
            "<contentpackages>\n<!-- old: \"{PACK_REL}\" -->\n<corepackage path=\"{PACK_REL}\" />\n<regularpackages>\n</regularpackages>\n</contentpackages>"
        );
        assert_eq!(disable_in_config(&commented, PACK_REL), None);
        let (on, added) = enable_in_config(&commented, PACK_REL).unwrap();
        assert!(added);
        assert!(on.contains(&format!("<!-- old: \"{PACK_REL}\" -->")), "{on}");
        assert_eq!(disable_in_config(&on, PACK_REL).unwrap(), commented);

        // 注释里的 </regularpackages> 不是插入点，注释保持完整、包进真正的列表。
        let trap = "<contentpackages>\n<!-- </regularpackages> -->\n<regularpackages>\n</regularpackages>\n</contentpackages>";
        let (on, added) = enable_in_config(trap, PACK_REL).unwrap();
        assert!(added);
        assert!(on.contains("<!-- </regularpackages> -->"), "{on}");
        assert!(
            on.find("<regularpackages>").unwrap() < on.find(PACK_REL).unwrap(),
            "{on}"
        );
        assert_eq!(disable_in_config(&on, PACK_REL).unwrap(), trap);
    }

    #[test]
    fn disable_removes_only_the_pack_element() {
        // 全部包挤在一行：只删汉化包元素，其他包与列表结构保留。
        let one_line = format!(
            "<contentpackages><regularpackages><package path=\"LocalMods/A/filelist.xml\" /><package path=\"{PACK_REL}\" /></regularpackages></contentpackages>\n"
        );
        let off = disable_in_config(&one_line, PACK_REL).unwrap();
        assert!(off.contains("LocalMods/A/filelist.xml"), "{off}");
        assert!(!off.contains("UnilangAutoCN"), "{off}");
        assert!(off.contains("</regularpackages>"), "{off}");

        // path 之后还有属性行：整个元素删干净，不留孤儿属性。
        let attrs = format!(
            "<regularpackages>\n<package\n  path=\"{PACK_REL}\"\n  foo=\"1\" />\n</regularpackages>"
        );
        let off = disable_in_config(&attrs, PACK_REL).unwrap();
        assert!(!off.contains("foo"), "{off}");
        assert!(!off.contains("<package"), "{off}");

        // 旧版本误加的重复条目一并移除。
        let dup = format!(
            "<regularpackages>\n<package path=\"{PACK_REL}\" />\n<package path=\"{PACK_REL}\" />\n</regularpackages>"
        );
        let off = disable_in_config(&dup, PACK_REL).unwrap();
        assert!(!off.contains("UnilangAutoCN"), "{off}");
    }

    #[test]
    fn enable_handles_self_closing_variants() {
        for form in [
            "<regularpackages  />",
            "<regularpackages foo=\"1\"/>",
            "<regularpackages/>",
        ] {
            let cfg = format!("<contentpackages>{form}</contentpackages>");
            let (on, added) = enable_in_config(&cfg, PACK_REL).unwrap();
            assert!(added, "{form}");
            assert_eq!(on.matches("<regularpackages").count(), 1, "{form}: {on}");
            if form.contains("foo") {
                assert!(on.contains("foo=\"1\""), "{on}");
            }
            let off = disable_in_config(&on, PACK_REL).unwrap();
            assert!(!off.contains("UnilangAutoCN"), "{off}");
        }
        // 连 contentpackages 都是自闭合时也能启用。
        let cfg = "<config><contentpackages /></config>";
        let (on, added) = enable_in_config(cfg, PACK_REL).unwrap();
        assert!(added);
        assert!(on.contains(PACK_REL), "{on}");
        assert_eq!(on.matches("<contentpackages").count(), 1, "{on}");
    }

    fn game(d: &Path) -> Barotrauma {
        let w = |rel: &str, s: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        w(
            "Content/ContentPackages/Vanilla.xml",
            "<contentpackage name=\"Vanilla\" corepackage=\"true\" gameversion=\"1.15.33.2\">\n  <Text file=\"Content/Texts/English.xml\" />\n  <Text file=\"Content/Texts/Chinese.xml\" />\n  <Text file=\"Content/Texts/German.xml\" />\n</contentpackage>",
        );
        w(
            "Content/Texts/English.xml",
            "<infotexts language=\"English\"><v.k>V</v.k></infotexts>",
        );
        w(
            "Content/Texts/Chinese.xml",
            "<infotexts language=\"Simplified Chinese\"><v.k>本</v.k></infotexts>",
        );
        w(
            "Content/Texts/German.xml",
            "<infotexts language=\"German\"><v.k>本</v.k></infotexts>",
        );
        w(
            "LocalMods/A/filelist.xml",
            "<contentpackage name=\"Mod A\" steamworkshopid=\"0\">\n  <Text file=\"%ModDir%/Texts/English.xml\" />\n</contentpackage>",
        );
        w(
            "LocalMods/A/Texts/English.xml",
            "<infotexts language=\"English\"><a.k>A</a.k></infotexts>",
        );
        w(
            "WS/123/filelist.xml",
            "<contentpackage name=\"Mod B\" steamworkshopid=\"123\">\n  <Text file=\"%ModDir%/Loc/English.xml\" />\n  <Text file=\"%ModDir%/Loc/SimplifiedChinese.xml\" />\n  <Text file=\"%ModDir%/Loc/Missing.xml\" />\n</contentpackage>",
        );
        w(
            "WS/123/Loc/English.xml",
            "<infotexts language=\"English\"><b.k>B</b.k></infotexts>",
        );
        w(
            "WS/123/Loc/SimplifiedChinese.xml",
            "<infotexts language=\"Simplified Chinese\"><b.k>乙</b.k></infotexts>",
        );
        w("config_player.xml", CFG);
        Barotrauma::new(d.to_path_buf())
            .unwrap()
            .with_processes(&["unilang-test-no-such-process"])
    }

    #[test]
    fn reads_enabled_mods_languages_and_order() {
        let d = tempfile::tempdir().unwrap();
        let g = game(d.path());
        let mods = g.enabled_mods().unwrap();
        let names: Vec<_> = mods
            .iter()
            .map(|m| (m.name.as_str(), m.core, m.workshop_id))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Vanilla", true, None),
                ("Mod A", false, None),
                ("Mod B", false, Some(123))
            ]
        );
        assert_eq!(
            mods[2].texts,
            vec![
                TextFile {
                    rel: "Loc/English.xml".into(),
                    lang: "en".into()
                },
                TextFile {
                    rel: "Loc/SimplifiedChinese.xml".into(),
                    lang: "zh-Hans".into()
                },
            ]
        );
        // 本体德语文本的 language="German" 须归一成 de，
        // 否则与调用方 canonical 后的源/目标标签对不上、整批漏检。
        assert!(
            mods[0]
                .texts
                .iter()
                .any(|t| t.rel == "Content/Texts/German.xml" && t.lang == "de"),
            "{:?}",
            mods[0].texts
        );
        assert_eq!(mods[0].root, d.path());
        assert_eq!(g.game_version.as_deref(), Some("1.15.33.2"));
    }

    #[test]
    fn install_and_uninstall_pack() {
        let d = tempfile::tempdir().unwrap();
        let g = game(d.path());
        let bk = d.path().join("bk");
        let mut files = g.pack_manifest(&["Texts/001_Mod_A/Texts_English.xml".into()]);
        files.push(PackFile {
            rel: "Texts/001_Mod_A/Texts_English.xml".into(),
            content: TEMPLATE.into(),
        });
        let r = g.install(&files, &bk).unwrap();
        assert!(r.enabled_now && r.backup.is_some());
        assert!(g.pack_dir().join("filelist.xml").exists());
        assert!(
            std::fs::read_to_string(g.pack_dir().join("filelist.xml"))
                .unwrap()
                .contains("gameversion=\"1.15.33.2\"")
        );
        // 汉化包自己不出现在「启用的 mod」里。
        assert_eq!(g.enabled_mods().unwrap().len(), 3);
        // 再装一次：不重复加入加载列表，不再备份。
        let r2 = g.install(&files, &bk).unwrap();
        assert!(!r2.enabled_now && r2.backup.is_none());
        assert!(g.uninstall(&bk).unwrap());
        assert!(!g.pack_dir().exists());
        assert_eq!(
            std::fs::read_to_string(d.path().join("config_player.xml")).unwrap(),
            CFG
        );
        assert!(!g.uninstall(&bk).unwrap());
    }

    #[test]
    fn refuses_foreign_pack_dir() {
        let d = tempfile::tempdir().unwrap();
        let g = game(d.path());
        std::fs::create_dir_all(g.pack_dir()).unwrap();
        std::fs::write(g.pack_dir().join("mine.txt"), "x").unwrap();
        assert!(matches!(
            g.install(&g.pack_manifest(&[]), &d.path().join("bk")),
            Err(GameError::Refused(_))
        ));
        assert!(g.pack_dir().join("mine.txt").exists());
    }

    #[test]
    fn pack_paths_are_unique_per_mod_and_file() {
        let d = tempfile::tempdir().unwrap();
        let g = game(d.path());
        let mods = g.enabled_mods().unwrap();
        let a = g.pack_text_path(&mods[1], "Texts/English.xml");
        let b = g.pack_text_path(&mods[2], "Loc/English.xml");
        assert_eq!(a, "Texts/001_Mod_A/Texts_English.xml");
        assert_ne!(a, b);
    }

    #[test]
    fn lang_tag_matches_canonical_for_all_name_and_code_forms() {
        // 修复前：lang_tag 只认六种语言名，其余名称原样小写保留，
        // 代码形态还会被小写化，与 canonical 的输出对不上。
        for (name, want) in [
            // 此前漏掉的语言名（本体/Steam 语言名全集与 canonical 同表）。
            ("German", "de"),
            ("French", "fr"),
            ("Spanish", "es"),
            ("Polish", "pl"),
            ("Turkish", "tr"),
            ("Italian", "it"),
            ("Portuguese Brazil", "pt-BR"),
            ("Brazilian", "pt-BR"),
            ("Ukrainian", "uk"),
            ("Czech", "cs"),
            ("Swedish", "sv"),
            ("Koreana", "ko"),
            // 无分隔/下划线连写的中文名。
            ("SimplifiedChinese", "zh-Hans"),
            ("ChineseSimplified", "zh-Hans"),
            ("simplified_chinese", "zh-Hans"),
            ("TraditionalChinese", "zh-Hant"),
            // 代码形态：规范大小写与地区归一，不再被小写化。
            ("zh-Hans", "zh-Hans"),
            ("zh-CN", "zh-Hans"),
            ("zh-TW", "zh-Hant"),
            ("pt-BR", "pt-BR"),
            ("en-US", "en"),
            ("de-DE", "de"),
            // 健康对照：此前已认的六种与未知语言不变。
            ("English", "en"),
            ("Simplified Chinese", "zh-Hans"),
            ("Traditional Chinese", "zh-Hant"),
            ("Japanese", "ja"),
            ("Korean", "ko"),
            ("Russian", "ru"),
            ("Klingon", "klingon"),
            ("", ""),
        ] {
            assert_eq!(lang_tag(name), want, "{name}");
            assert_eq!(lang_tag(name), unilang_core::lang::canonical(name), "{name}");
        }
    }

    #[test]
    fn entity_ref_and_related_keys_follow_barotrauma_spec() {
        let name = entity_ref("EntityName.DivingSuit").unwrap();
        let desc = entity_ref("entitydescription.divingsuit").unwrap();
        assert_eq!(name.entity_id, "entity:divingsuit");
        assert_eq!(name.role, EntityRole::Name);
        assert_eq!(desc.entity_id, name.entity_id);
        assert_eq!(desc.role, EntityRole::Description);
        assert_eq!(
            related_keys("entityname.divingsuit"),
            vec!["entitydescription.divingsuit"]
        );

        // 病症家族含死因提示
        let aff = related_keys("afflictionname.burn");
        assert_eq!(
            aff,
            vec![
                "afflictiondescription.burn",
                "afflictioncauseofdeath.burn",
                "afflictioncauseofdeathself.burn"
            ]
        );

        // 派系标签
        let fac = entity_ref("faction.coalition.shortdescription").unwrap();
        assert_eq!(fac.entity_id, "faction:coalition");
        assert_eq!(fac.role, EntityRole::Description);
        assert!(
            related_keys("faction.coalition").contains(&"faction.coalition.description".to_owned())
        );

        // 未声明的普通 UI key 与其他游戏一律返回 None / 空
        assert!(entity_ref("sp.button.start").is_none());
        assert!(entity_ref("entityname.").is_none());
        assert!(crate::entity_ref("rimworld", "entityname.divingsuit").is_none());
    }
}
