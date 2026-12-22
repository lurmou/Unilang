//! 游戏配置（架构文档 §6）：用 TOML 描述一个游戏的文本在哪、什么格式、占位符是什么、
//! 译文写到哪。加一个游戏只需要加一份 TOML，不用改代码。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};
use regex::Regex;
use serde::Deserialize;
use unilang_formats::FormatKind;

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("配置 {file} 无效：{msg}")]
    Invalid { file: String, msg: String },
    #[error("找不到游戏配置 `{0}`")]
    NotFound(String),
    #[error("读取 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

const DEFAULT_SKIP_DIRS: &[&str] = &[
    ".git",
    ".svn",
    "node_modules",
    "target",
    "bin",
    "obj",
    "build",
    "dist",
    ".gradle",
    ".idea",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    id: String,
    name: String,
    steam_appid: Option<u32>,
    #[serde(default)]
    binary_adapter: Option<String>,
    #[serde(default)]
    skip_dirs: Vec<String>,
    #[serde(default, rename = "resource")]
    resources: Vec<RawRule>,
    #[serde(default)]
    placeholders: RawPlaceholders,
    #[serde(default)]
    llm: RawLlm,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    format: String,
    source: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    rename: RawRename,
    source_lang: String,
    target_lang: String,
    target_template: Option<String>,
    on_create_note: Option<String>,
    target_lang_attr: Option<String>,
    #[serde(default)]
    mirror_root_attrs: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRename {
    from: String,
    to: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPlaceholders {
    #[serde(default)]
    patterns: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLlm {
    #[serde(default)]
    brief: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub steam_appid: Option<u32>,
    /// 二进制格式适配器标识（如 `"kenshi"`）；为空表示基于文本文件 `rules` 发现。
    pub binary_adapter: Option<String>,
    pub rules: Vec<Rule>,
    /// 占位符 / 标签正则：译文中必须与原文一一对应。
    pub placeholders: Vec<Regex>,
    /// 语言无关的静态英文世界观与概念消歧说明（作为 `LlmContext.game_brief` 默认兜底）。
    pub llm_brief: Option<String>,
    skip_dirs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub format: FormatKind,
    include: GlobSet,
    exclude: GlobSet,
    pub rename_from: String,
    pub rename_to: String,
    pub source_lang: String,
    pub target_lang: String,
    pub target_template: Option<String>,
    pub on_create_note: Option<String>,
    /// 按文件名推不出译文文件时，在原文同目录里找根元素 `language` 属性等于这个值的文件。
    pub target_lang_attr: Option<String>,
    /// 按原文结构导出时要改的根元素属性（如 `language`、`translatedname`）。
    pub mirror_root_attrs: BTreeMap<String, String>,
}

impl Rule {
    /// 由原文相对路径推导译文相对路径（`/` 分隔）。
    ///
    /// `rename.from` 是语言标记而非任意子串：目录段只在整段相等时替换
    /// （`English/Items.xml` → `ChineseSimplified/Items.xml`，但
    /// `EnglishTexts/English.xml` 的目录名不改）；文件名段只替换有边界的
    /// 标记（非 ASCII 字母数字相邻、驼峰大小写转换或数字相邻），如
    /// `x_l_english.yml`、`EnglishFoo.xml`、`English (1).xml`。含 `/` 的 `from`
    /// （如 `locales/en.json`）本身已是路径片段，保持原样替换。
    pub fn target_for(&self, rel: &str) -> String {
        if self.rename_from.contains('/') {
            return rel.replace(&self.rename_from, &self.rename_to);
        }
        let segs: Vec<&str> = rel.split('/').collect();
        segs.iter()
            .enumerate()
            .map(|(i, seg)| {
                if i + 1 < segs.len() {
                    if *seg == self.rename_from {
                        self.rename_to.clone()
                    } else {
                        seg.to_string()
                    }
                } else {
                    replace_token(seg, &self.rename_from, &self.rename_to)
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// 新建目标文件时的初始内容。
    pub fn template(&self) -> Option<&str> {
        match (&self.target_template, self.format) {
            (Some(t), _) => Some(t.as_str()),
            (None, FormatKind::Json) => Some("{\n}\n"),
            (None, FormatKind::ParadoxYaml) => Some("\u{feff}l_simp_chinese:\n"),
            (None, FormatKind::Ini) => Some(""),
            (None, FormatKind::XmlKeyed) => None,
        }
    }
}

/// 在 mod 目录里发现的一对「原文文件 → 译文文件」。路径相对 mod 根目录，用 `/` 分隔。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub rule: usize,
    pub source_rel: String,
    pub target_rel: String,
}

/// 标记一侧是否构成词边界：相邻字符不是 ASCII 字母数字（空格、括号、
/// `+`、CJK 等都算分隔，不只 `_-.`），或数字与字母相邻，或驼峰大小写
/// 转换（`EnglishFoo`、`fooEnglish`）。同为 ASCII 字母且无大小写转换时
/// 是词内子串（`Englishfoo`、`token` 里的 `en`），不算边界。
fn token_boundary(adjacent: Option<char>, edge: char, before: bool) -> bool {
    match adjacent {
        None => true,
        Some(c) if !c.is_ascii_alphanumeric() || !edge.is_ascii_alphanumeric() => true,
        Some(c) if c.is_ascii_digit() != edge.is_ascii_digit() => true,
        Some(c) if before => c.is_lowercase() && edge.is_uppercase(),
        Some(c) => c.is_uppercase() && edge.is_lowercase(),
    }
}

/// 只替换文件名里有词边界的 `from` 标记（见 [`token_boundary`]）。
fn replace_token(s: &str, from: &str, to: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    let mut prev_char: Option<char> = None;
    while let Some(pos) = rest.find(from) {
        let prev = if pos > 0 {
            rest[..pos].chars().next_back()
        } else {
            prev_char
        };
        let after = &rest[pos + from.len()..];
        let next = after.chars().next();
        let prev_ok = from
            .chars()
            .next()
            .is_some_and(|edge| token_boundary(prev, edge, true));
        let next_ok = from
            .chars()
            .next_back()
            .is_some_and(|edge| token_boundary(next, edge, false));
        out.push_str(&rest[..pos]);
        out.push_str(if prev_ok && next_ok { to } else { from });
        prev_char = from.chars().next_back();
        rest = after;
    }
    out.push_str(rest);
    out
}

fn build_globs(file: &str, pats: &[String]) -> Result<GlobSet, ProfileError> {
    let mut b = GlobSetBuilder::new();
    for p in pats {
        let g = Glob::new(p).map_err(|e| ProfileError::Invalid {
            file: file.to_owned(),
            msg: format!("glob `{p}`：{e}"),
        })?;
        b.add(g);
    }
    b.build().map_err(|e| ProfileError::Invalid {
        file: file.to_owned(),
        msg: e.to_string(),
    })
}

impl Profile {
    pub fn from_toml(file: &str, text: &str) -> Result<Profile, ProfileError> {
        let invalid = |msg: String| ProfileError::Invalid {
            file: file.to_owned(),
            msg,
        };
        let raw: RawProfile = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
        if raw.resources.is_empty() && raw.binary_adapter.is_none() {
            return Err(invalid("至少需要一个 [[resource]]".into()));
        }
        let mut rules = Vec::new();
        for r in raw.resources {
            let format = FormatKind::parse_name(&r.format)
                .ok_or_else(|| invalid(format!("未知格式 `{}`", r.format)))?;
            if r.rename.from.is_empty() || r.rename.from == r.rename.to {
                return Err(invalid("rename.from 不能为空，且不能等于 rename.to".into()));
            }
            if format == FormatKind::XmlKeyed && r.target_template.is_none() {
                return Err(invalid("xml-keyed 资源必须提供 target_template".into()));
            }
            rules.push(Rule {
                format,
                include: build_globs(file, &r.source)?,
                exclude: build_globs(file, &r.exclude)?,
                rename_from: r.rename.from,
                rename_to: r.rename.to,
                source_lang: r.source_lang,
                target_lang: r.target_lang,
                target_template: r.target_template,
                on_create_note: r.on_create_note,
                target_lang_attr: r.target_lang_attr,
                mirror_root_attrs: r.mirror_root_attrs,
            });
        }
        let placeholders = raw
            .placeholders
            .patterns
            .iter()
            .map(|p| Regex::new(p).map_err(|e| invalid(format!("占位符正则 `{p}`：{e}"))))
            .collect::<Result<_, _>>()?;
        let mut skip_dirs: Vec<String> = DEFAULT_SKIP_DIRS.iter().map(|s| s.to_string()).collect();
        skip_dirs.extend(raw.skip_dirs);
        let llm_brief = raw
            .llm
            .brief
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok(Profile {
            id: raw.id,
            name: raw.name,
            steam_appid: raw.steam_appid,
            binary_adapter: raw.binary_adapter,
            rules,
            placeholders,
            llm_brief,
            skip_dirs,
        })
    }

    /// 遍历 mod 目录，按规则找出原文文件并推导译文路径。结果按路径排序，保证可复现。
    pub fn discover(&self, root: &Path) -> Result<Vec<Discovered>, ProfileError> {
        let mut out = Vec::new();
        let walker = walkdir::WalkDir::new(root).into_iter().filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !self
                    .skip_dirs
                    .iter()
                    .any(|d| e.file_name().to_string_lossy() == d.as_str())
        });
        for entry in walker {
            let entry = entry.map_err(|e| ProfileError::Io {
                path: root.to_path_buf(),
                source: e.into(),
            })?;
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(root)
                .expect("walkdir 只产出 root 之下的路径")
                .to_string_lossy()
                .replace('\\', "/");
            for (i, rule) in self.rules.iter().enumerate() {
                if rule.include.is_match(&rel) && !rule.exclude.is_match(&rel) {
                    let mut target = rule.target_for(&rel);
                    if let Some(want) = &rule.target_lang_attr
                        && !root.join(&target).exists()
                        && let Some(found) = find_by_lang(root, &rel, want)
                    {
                        target = found;
                    }
                    if target != rel {
                        out.push(Discovered {
                            rule: i,
                            source_rel: rel.clone(),
                            target_rel: target,
                        });
                    }
                    break;
                }
            }
        }
        out.sort_by(|a, b| a.source_rel.cmp(&b.source_rel));
        Ok(out)
    }
}

/// 在原文同目录里找根元素声明了目标语言的 XML 文件（只看文件开头，不解析全文）。
/// 例：Baroverhaul 的中文叫 `SimplifiedChinese.xml`，按 `English → ChineseSimplified` 推不出来。
fn find_by_lang(root: &Path, source_rel: &str, want: &str) -> Option<String> {
    let dir_rel = source_rel.rsplit_once('/').map_or("", |(d, _)| d);
    let dir = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir_rel)
    };
    let re = Regex::new(r#"(?is)<infotexts\b[^>]*?\blanguage\s*=\s*"([^"]*)""#).ok()?;
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_ascii_lowercase().ends_with(".xml"))
        .collect();
    names.sort();
    names.into_iter().find_map(|n| {
        let mut head = vec![0u8; 1024];
        let len =
            std::io::Read::read(&mut std::fs::File::open(dir.join(&n)).ok()?, &mut head).ok()?;
        let text = String::from_utf8_lossy(&head[..len]);
        let lang = re.captures(&text)?.get(1)?.as_str().trim().to_owned();
        lang.eq_ignore_ascii_case(want).then(|| {
            if dir_rel.is_empty() {
                n
            } else {
                format!("{dir_rel}/{n}")
            }
        })
    })
}

const BUILTIN: &[(&str, &str)] = &[
    (
        "barotrauma.toml",
        include_str!("../../../profiles/barotrauma.toml"),
    ),
    ("kenshi.toml", include_str!("../../../profiles/kenshi.toml")),
    (
        "minecraft.toml",
        include_str!("../../../profiles/minecraft.toml"),
    ),
    (
        "stellaris.toml",
        include_str!("../../../profiles/stellaris.toml"),
    ),
    (
        "app-json.toml",
        include_str!("../../../profiles/app-json.toml"),
    ),
];

/// 游戏配置注册表：内置配置 + 用户目录里的配置（同 id 时用户配置覆盖内置）。
#[derive(Debug, Clone, Default)]
pub struct Registry {
    profiles: BTreeMap<String, Profile>,
}

impl Registry {
    pub fn builtin() -> Result<Registry, ProfileError> {
        let mut r = Registry::default();
        for (file, text) in BUILTIN {
            r.insert(Profile::from_toml(file, text)?);
        }
        Ok(r)
    }

    pub fn load_dir(&mut self, dir: &Path) -> Result<(), ProfileError> {
        let rd = std::fs::read_dir(dir).map_err(|e| ProfileError::Io {
            path: dir.into(),
            source: e,
        })?;
        for entry in rd {
            let path = entry
                .map_err(|e| ProfileError::Io {
                    path: dir.into(),
                    source: e,
                })?
                .path();
            if path.extension().is_some_and(|x| x == "toml") {
                let text = std::fs::read_to_string(&path).map_err(|e| ProfileError::Io {
                    path: path.clone(),
                    source: e,
                })?;
                self.insert(Profile::from_toml(&path.to_string_lossy(), &text)?);
            }
        }
        Ok(())
    }

    pub fn insert(&mut self, p: Profile) {
        self.profiles.insert(p.id.clone(), p);
    }

    pub fn get(&self, id: &str) -> Result<&Profile, ProfileError> {
        self.profiles
            .get(id)
            .ok_or_else(|| ProfileError::NotFound(id.to_owned()))
    }

    pub fn all(&self) -> impl Iterator<Item = &Profile> {
        self.profiles.values()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profiles_load() {
        let r = Registry::builtin().unwrap();
        let ids: Vec<_> = r.all().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["app-json", "barotrauma", "kenshi", "minecraft", "stellaris"]
        );
        let kenshi = r.get("kenshi").unwrap();
        assert_eq!(kenshi.binary_adapter.as_deref(), Some("kenshi"));
        assert!(!kenshi.placeholders.is_empty());
    }

    #[test]
    fn discover_maps_targets_and_skips_dirs() {
        let dir = std::env::temp_dir().join(format!("unilang-prof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for f in [
            "Content/Texts/English.xml",
            "Content/Texts/ChineseSimplified.xml",
            "bin/Content/Texts/English.xml",
            "EnglishTexts/English.xml",
        ] {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "<infotexts></infotexts>").unwrap();
        }
        let r = Registry::builtin().unwrap();
        let found = r.get("barotrauma").unwrap().discover(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            found,
            vec![
                Discovered {
                    rule: 0,
                    source_rel: "Content/Texts/English.xml".into(),
                    target_rel: "Content/Texts/ChineseSimplified.xml".into(),
                },
                Discovered {
                    rule: 0,
                    source_rel: "EnglishTexts/English.xml".into(),
                    target_rel: "EnglishTexts/ChineseSimplified.xml".into(),
                },
            ]
        );
    }

    #[test]
    fn rename_replaces_tokens_not_substrings() {
        let r = Registry::builtin().unwrap();
        let b = &r.get("barotrauma").unwrap().rules[0];
        // 健康形态：文件名、整段目录、目录+文件名、驼峰与下划线后缀。
        assert_eq!(
            b.target_for("Content/Texts/English.xml"),
            "Content/Texts/ChineseSimplified.xml"
        );
        assert_eq!(
            b.target_for("Content/Texts/English/Items.xml"),
            "Content/Texts/ChineseSimplified/Items.xml"
        );
        assert_eq!(
            b.target_for("Content/Texts/English/English.xml"),
            "Content/Texts/ChineseSimplified/ChineseSimplified.xml"
        );
        assert_eq!(
            b.target_for("Texts/EnglishFoo.xml"),
            "Texts/ChineseSimplifiedFoo.xml"
        );
        assert_eq!(
            b.target_for("Texts/English_Foo.xml"),
            "Texts/ChineseSimplified_Foo.xml"
        );
        // 目录名只是含语言词子串时不改，只改文件名标记。
        assert_eq!(
            b.target_for("EnglishTexts/English.xml"),
            "EnglishTexts/ChineseSimplified.xml"
        );
        assert_eq!(
            b.target_for("MyEnglishMod/Texts/English.xml"),
            "MyEnglishMod/Texts/ChineseSimplified.xml"
        );
        let s = &r.get("stellaris").unwrap().rules[0];
        assert_eq!(
            s.target_for("localisation/english/x_l_english.yml"),
            "localisation/simp_chinese/x_l_simp_chinese.yml"
        );
        assert_eq!(
            s.target_for("localisation/x_l_english.yml"),
            "localisation/x_l_simp_chinese.yml"
        );
        assert_eq!(
            s.target_for("english_patch/localisation/english/x_l_english.yml"),
            "english_patch/localisation/simp_chinese/x_l_simp_chinese.yml"
        );
        // 非 `_-.` 分隔符相邻也算边界：`English (1).xml` 这类文件能被
        // `**/English*.xml` 发现，推导不出译文路径时会被整条跳过。
        for (src, want) in [
            ("Texts/English (1).xml", "Texts/ChineseSimplified (1).xml"),
            ("Texts/English+Patch.xml", "Texts/ChineseSimplified+Patch.xml"),
            (
                "Texts/English[Patch].xml",
                "Texts/ChineseSimplified[Patch].xml",
            ),
            ("Texts/English中文.xml", "Texts/ChineseSimplified中文.xml"),
            ("Texts/2English.xml", "Texts/2ChineseSimplified.xml"),
            ("Texts/中文English.xml", "Texts/中文ChineseSimplified.xml"),
            ("Texts/[English].xml", "Texts/[ChineseSimplified].xml"),
        ] {
            assert_eq!(b.target_for(src), want, "{src}");
        }
        // 健康对照：词内子串仍不替换。
        assert_eq!(b.target_for("Texts/Englishfoo.xml"), "Texts/Englishfoo.xml");
        assert_eq!(
            s.target_for("localisation/fooenglish.yml"),
            "localisation/fooenglish.yml"
        );
        let m = &r.get("minecraft").unwrap().rules[0];
        assert_eq!(
            m.target_for("assets/mod/lang/en_us.json"),
            "assets/mod/lang/zh_cn.json"
        );
        assert_eq!(
            m.target_for("assets/mod/lang/xen_us.json"),
            "assets/mod/lang/xen_us.json"
        );
        let a = &r.get("app-json").unwrap().rules[0];
        assert_eq!(
            a.target_for("renderer/locales/en.json"),
            "renderer/locales/zh.json"
        );
    }

    #[test]
    fn rejects_bad_profile() {
        let bad = "id='x'\nname='x'\n[[resource]]\nformat='nope'\nsource=['*']\nrename={from='a',to='b'}\nsource_lang='en'\ntarget_lang='zh'\n";
        assert!(Profile::from_toml("bad.toml", bad).is_err());
    }
}
