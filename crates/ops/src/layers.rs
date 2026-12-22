//! 三路对照：英文原文 × 基线（mod 自带译文）× 工作副本（我的译文）。
//!
//! - 基线在每次导入时从 mod 目录里的译文文件刷新，只读，不进状态机；
//! - 工作副本可以放在任何地方，设置后译文从那里读、写回那里；
//! - 「已修订」等差异在查询时算出来，不改变条目状态。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use unilang_core::State;
use unilang_core::loose::loose_eq;
use unilang_formats::Entry;
use unilang_profiles::{Discovered, Profile, Registry};
use unilang_qa::{Finding, Options as QaOptions, Severity};
use unilang_store::{Store, UnitFilter, UnitView};
use unilang_termbase::Matcher;

use crate::terms::{self, Langs};
use crate::{ImportReport, import_found, rel_path};

/// 和基线比较的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Diff {
    /// 和基线一致（宽松比较时忽略标点与空白）。
    Same,
    /// 我改过，和基线不同。
    Modified,
    /// 我有、基线没有（多半是新版本加的条目）。
    NoBaseline,
    /// 基线有、我没有。
    BaselineOnly,
}

impl Diff {
    pub fn as_str(self) -> &'static str {
        match self {
            Diff::Same => "same",
            Diff::Modified => "modified",
            Diff::NoBaseline => "no_baseline",
            Diff::BaselineOnly => "baseline_only",
        }
    }

    pub fn parse(s: &str) -> Option<Diff> {
        [
            Diff::Same,
            Diff::Modified,
            Diff::NoBaseline,
            Diff::BaselineOnly,
        ]
        .into_iter()
        .find(|d| d.as_str() == s)
    }
}

pub fn diff(text: Option<&str>, baseline: Option<&str>, loose: bool) -> Option<Diff> {
    match (text, baseline) {
        (Some(t), Some(b)) if t == b || (loose && loose_eq(t, b)) => Some(Diff::Same),
        (Some(_), Some(_)) => Some(Diff::Modified),
        (Some(_), None) => Some(Diff::NoBaseline),
        (None, Some(_)) => Some(Diff::BaselineOnly),
        (None, None) => None,
    }
}

const ACTIVE: [State; 6] = [
    State::Untranslated,
    State::Draft,
    State::Translated,
    State::Reviewed,
    State::Final,
    State::NeedsReview,
];

#[derive(Debug, Clone, Default)]
pub struct ReviewFilter {
    /// 状态、疑问、搜索、分页。
    pub base: UnitFilter,
    pub diff: Option<Diff>,
    /// 只看有告警（错误或警告）的。
    pub lint: bool,
    /// 可选：只看指定类型（`Kind::as_str()`）的告警。
    pub lint_kinds: Vec<String>,
    /// 比较时忽略标点与空白。
    pub loose: bool,
    /// 和哪个版本比；为空 = mod 自带。
    pub against: Option<crate::versions::Ref>,
}

/// 对照对象不是 mod 自带时，读出它的全部译文，用来替换条目里的「基线」。
fn against_map(
    store: &Store,
    mod_id: i64,
    r: Option<&crate::versions::Ref>,
) -> Result<Option<HashMap<i64, String>>> {
    match r {
        None | Some(crate::versions::Ref::Base) => Ok(None),
        Some(r) => crate::versions::texts(store, mod_id, r).map(Some),
    }
}

#[derive(Debug, Clone)]
pub struct ReviewItem {
    pub unit: UnitView,
    pub diff: Option<Diff>,
    pub lint: Vec<Finding>,
}

#[derive(Debug, Clone)]
pub struct ReviewPage {
    pub total: usize,
    pub items: Vec<ReviewItem>,
    pub next_cursor: Option<String>,
}

/// 逐条检查用的上下文（每个资源一份）。
struct Linter {
    placeholders: Vec<regex::Regex>,
    matchers: HashMap<i64, std::sync::Arc<Matcher>>,
    /// 人工忽略的检查项（原文没变才有效）。
    ignored: HashMap<i64, Vec<String>>,
}

impl Linter {
    fn new(store: &Store, reg: &Registry, mod_id: i64) -> Result<Linter> {
        let m = store
            .get_mod(mod_id)?
            .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
        let profile = reg.get(&m.game_id)?;
        let resources = store.resources(mod_id)?;
        let mut matchers = HashMap::new();
        for r in &resources {
            let l = Langs::new(&r.source_lang, &r.target_lang);
            matchers.insert(r.id, terms::matcher(store, &m.game_id, Some(mod_id), &l)?);
        }
        Ok(Linter {
            placeholders: profile.placeholders.clone(),
            matchers,
            ignored: store.qa_ignored_for_mod(mod_id)?,
        })
    }

    fn check(&self, u: &UnitView) -> Vec<Finding> {
        let Some(text) = &u.text else {
            return Vec::new();
        };
        let src = [Entry {
            key: u.key.clone(),
            value: u.source.clone(),
            line: 0,
            is_override: false,
        }];
        let tgt = [Entry {
            key: u.key.clone(),
            value: text.clone(),
            line: 0,
            is_override: false,
        }];
        unilang_qa::check(
            &src,
            &tgt,
            &[],
            &self.placeholders,
            self.matchers
                .get(&u.resource_id)
                .map(std::sync::Arc::as_ref),
            QaOptions::default(),
        )
        .into_iter()
        .filter(|f| f.severity != Severity::Info)
        .filter(|f| {
            !self
                .ignored
                .get(&u.unit_id)
                .is_some_and(|k| k.iter().any(|k| k == f.kind.as_str()))
        })
        .collect()
    }
}

/// 带三路对照与告警的条目浏览。
pub fn browse(store: &Store, reg: &Registry, mod_id: i64, f: &ReviewFilter) -> Result<ReviewPage> {
    let linter = Linter::new(store, reg, mod_id)?;
    let over = against_map(store, mod_id, f.against.as_ref())?;
    let item = |mut u: UnitView| {
        if let Some(m) = &over {
            u.baseline = m.get(&u.unit_id).cloned();
        }
        let d = diff(u.text.as_deref(), u.baseline.as_deref(), f.loose);
        let lint = linter.check(&u);
        ReviewItem {
            unit: u,
            diff: d,
            lint,
        }
    };
    if f.diff.is_none() && !f.lint && f.lint_kinds.is_empty() {
        let page = store.browse_units(mod_id, &f.base)?;
        return Ok(ReviewPage {
            total: page.total,
            items: page.items.into_iter().map(item).collect(),
            next_cursor: page.next_cursor,
        });
    }
    // 差异和告警要逐条算：取全部再筛（一个 mod 通常几千条以内）。
    let all = store.browse_units(
        mod_id,
        &UnitFilter {
            offset: 0,
            limit: 0,
            after: None,
            ..f.base.clone()
        },
    )?;
    let kept: Vec<ReviewItem> = all
        .items
        .into_iter()
        .map(item)
        .filter(|i| {
            let diff_ok = f.diff.is_none_or(|d| i.diff == Some(d));
            let lint_ok = if !f.lint_kinds.is_empty() {
                i.lint
                    .iter()
                    .any(|x| f.lint_kinds.iter().any(|k| k == x.kind.as_str()))
            } else {
                !f.lint || !i.lint.is_empty()
            };
            diff_ok && lint_ok
        })
        .collect();
    let total = kept.len();
    let limit = if f.base.limit == 0 {
        usize::MAX
    } else {
        f.base.limit.clamp(1, 500)
    };
    let items = kept.into_iter().skip(f.base.offset).take(limit).collect();
    Ok(ReviewPage {
        total,
        items,
        next_cursor: None,
    })
}

/// 按告警类型汇总当前 mod 下各告警命中的条目 id（用于定向重翻与分类筛选）。
pub fn lint_summary(store: &Store, reg: &Registry, mod_id: i64) -> Result<Vec<(String, Vec<i64>)>> {
    let linter = Linter::new(store, reg, mod_id)?;
    let all = store.browse_units(
        mod_id,
        &UnitFilter {
            states: ACTIVE.to_vec(),
            limit: 0,
            ..Default::default()
        },
    )?;
    let mut by_kind: std::collections::BTreeMap<String, Vec<i64>> =
        std::collections::BTreeMap::new();
    for u in all.items {
        let findings = linter.check(&u);
        let mut seen = std::collections::HashSet::new();
        for f in findings {
            let k = f.kind.as_str();
            if seen.insert(k) {
                by_kind.entry(k.to_owned()).or_default().push(u.unit_id);
            }
        }
    }
    let mut out: Vec<(String, Vec<i64>)> = by_kind.into_iter().collect();
    out.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    Ok(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewCounts {
    pub modified: usize,
    pub no_baseline: usize,
    pub baseline_only: usize,
    pub same: usize,
    pub lint: usize,
    /// 有基线的条目数；为 0 表示这个 mod 没有自带译文，三路对照不适用。
    pub with_baseline: usize,
}

pub fn counts(
    store: &Store,
    reg: &Registry,
    mod_id: i64,
    loose: bool,
    against: Option<&crate::versions::Ref>,
) -> Result<ReviewCounts> {
    let linter = Linter::new(store, reg, mod_id)?;
    let over = against_map(store, mod_id, against)?;
    let mut all = store.browse_units(
        mod_id,
        &UnitFilter {
            states: ACTIVE.to_vec(),
            limit: 0,
            ..Default::default()
        },
    )?;
    if let Some(m) = &over {
        for u in &mut all.items {
            u.baseline = m.get(&u.unit_id).cloned();
        }
    }
    let mut c = ReviewCounts::default();
    for u in &all.items {
        c.with_baseline += u.baseline.is_some() as usize;
        match diff(u.text.as_deref(), u.baseline.as_deref(), loose) {
            Some(Diff::Same) => c.same += 1,
            Some(Diff::Modified) => c.modified += 1,
            Some(Diff::NoBaseline) => c.no_baseline += 1,
            Some(Diff::BaselineOnly) => c.baseline_only += 1,
            None => {}
        }
        c.lint += !linter.check(u).is_empty() as usize;
    }
    Ok(c)
}

/// 按库里登记的资源重新导入一个 mod（加上配置新发现的文件）。
pub fn reimport(store: &mut Store, reg: &Registry, mod_id: i64) -> Result<ImportReport> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let profile: &Profile = reg.get(&m.game_id)?;
    let root = PathBuf::from(&m.root);
    let found = merged_resources(store, profile, mod_id, &root)?;
    if found.is_empty() {
        bail!("{} 里找不到原文文件", root.display());
    }
    import_found(store, profile, &root, Some(&m.name), &found)
}

/// 库里登记的资源 + 配置重新发现的结果。同一原文以新发现的译文路径为准
/// （旧版本记下的路径可能是推错的，例如 Baroverhaul 记成了不存在的 ChineseSimplified.xml）。
pub fn merged_resources(
    store: &Store,
    profile: &Profile,
    mod_id: i64,
    root: &Path,
) -> Result<Vec<Discovered>> {
    let fresh = profile.discover(root)?;
    let mut found: Vec<Discovered> = store
        .resources(mod_id)?
        .into_iter()
        .filter(|r| rel_path(root, &r.source_path).exists())
        .map(|r| {
            let target = fresh
                .iter()
                .find(|d| d.source_rel == r.source_path)
                .map_or(r.target_path, |d| d.target_rel.clone());
            Discovered {
                rule: r.rule,
                source_rel: r.source_path,
                target_rel: target,
            }
        })
        .collect();
    for d in fresh {
        if !found.iter().any(|f| f.source_rel == d.source_rel) {
            found.push(d);
        }
    }
    Ok(found)
}

#[derive(Debug, Clone)]
pub struct WorkingReport {
    pub resource: String,
    pub path: Option<PathBuf>,
    /// 工作副本原来不存在，从 mod 自带的译文复制了一份。
    pub copied_from_baseline: bool,
    pub import: ImportReport,
}

/// 切换工作副本前的预检：按 reimport 将要走的路径，把全部资源的
/// 原文、自带译文与工作副本（本次切换的资源用新路径，其余用已
/// 登记的路径）先解析一遍。任一文件读不了/解析不了、或本次切换
/// 的资源原文已不存在，都在清译文与切换路径之前报错。
fn preflight_reimport(
    store: &Store,
    profile: &Profile,
    mod_id: i64,
    root: &Path,
    switch_source: &str,
    switch_working: Option<&Path>,
) -> Result<()> {
    let found = merged_resources(store, profile, mod_id, root)?;
    if found.is_empty() {
        bail!("{} 里找不到原文文件", root.display());
    }
    if !found.iter().any(|d| d.source_rel == switch_source) {
        bail!("原文文件 {switch_source} 已不存在，无法切换工作副本");
    }
    let working: HashMap<String, String> = store
        .resources(mod_id)?
        .into_iter()
        .filter_map(|r| r.working_path.map(|w| (r.source_path, w)))
        .collect();
    for d in &found {
        let rule = profile
            .rules
            .get(d.rule)
            .context("游戏配置缺少这条资源规则")?;
        crate::parse_file(rule.format, &rel_path(root, &d.source_rel))?;
        let tpath = rel_path(root, &d.target_rel);
        if tpath.exists() {
            crate::parse_file(rule.format, &tpath)?;
        }
        if d.source_rel == switch_source {
            if let Some(p) = switch_working {
                crate::parse_file(rule.format, p)?;
            }
        } else if let Some(w) = working.get(&d.source_rel) {
            // 与 import_found 一致：其他资源的工作副本暂时找不到
            // 不算失败（记 working_missing），存在但损坏才失败。
            if Path::new(w).exists() {
                crate::parse_file(rule.format, Path::new(w))?;
            }
        }
    }
    Ok(())
}

/// 设置（或清除）工作副本，然后重新导入。
///
/// `resource_id` 为空时要求 mod 只有一个资源。工作副本不存在时，从 mod 自带的译文复制一份；
/// mod 也没有自带译文时，用配置的模板新建。
pub fn set_working(
    store: &mut Store,
    reg: &Registry,
    mod_id: i64,
    resource_id: Option<i64>,
    path: Option<&Path>,
) -> Result<WorkingReport> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let profile = reg.get(&m.game_id)?;
    let resources = store.resources(mod_id)?;
    let r = match resource_id {
        Some(id) => resources
            .iter()
            .find(|r| r.id == id)
            .with_context(|| format!("mod #{mod_id} 没有资源 #{id}"))?,
        None if resources.len() == 1 => &resources[0],
        None => bail!(
            "mod #{mod_id} 有 {} 个文本文件，请指定是哪一个（资源 id）",
            resources.len()
        ),
    };
    let mut copied = false;
    let stored = match path {
        Some(p) => {
            if !p.exists() {
                if let Some(dir) = p.parent() {
                    std::fs::create_dir_all(dir)
                        .with_context(|| format!("创建 {}", dir.display()))?;
                }
                let upstream = rel_path(Path::new(&m.root), &r.target_path);
                if upstream.exists() {
                    std::fs::copy(&upstream, p).with_context(|| {
                        format!("复制 {} 到 {}", upstream.display(), p.display())
                    })?;
                    copied = true;
                } else {
                    let rule = profile
                        .rules
                        .get(r.rule)
                        .context("游戏配置缺少这条资源规则")?;
                    let tpl = rule
                        .template()
                        .context("没有自带译文，配置也没有模板，无法新建工作副本")?;
                    std::fs::write(p, tpl).with_context(|| format!("写入 {}", p.display()))?;
                }
            }
            let full =
                std::fs::canonicalize(p).with_context(|| format!("找不到 {}", p.display()))?;
            // Windows 的 canonicalize 会加 `\\?\` 前缀：去掉，路径给人看、给别的程序用都更正常。
            let s = full.to_string_lossy();
            Some(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)))
        }
        None => None,
    };
    if let Some(p) = &stored {
        if !p.is_file() {
            bail!("工作副本 {} 不是文件", p.display());
        }
    }
    // 预检必须排在清译文/切换路径之前：新工作副本损坏、原文已删或
    // 其他资源文件解析不了时，reimport 会失败；若先 reset 再失败，
    // 之前导入的译文已被清掉、路径还指向坏文件，失败的操作留下了
    // 破坏。预检镜像 import_found 的解析阶段（它本身解析失败时不
    // 动数据库），通过后 reimport 的解析阶段不会再因文件问题失败。
    preflight_reimport(
        store,
        profile,
        mod_id,
        Path::new(&m.root),
        &r.source_path,
        stored.as_deref(),
    )?;
    // 换了译文来源：先清掉之前从文件导入、没人动过的译文，再从新来源导入；
    // 否则新来源里没有的条目会残留旧文件的文字，看起来像「一致」。
    store.reset_imported(r.id, &r.target_lang, "working_switch")?;
    store.set_working_path(
        r.id,
        stored.as_ref().map(|p| p.to_string_lossy()).as_deref(),
    )?;
    let import = reimport(store, reg, mod_id)?;
    Ok(WorkingReport {
        resource: r.source_path.clone(),
        path: stored,
        copied_from_baseline: copied,
        import,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_cases() {
        assert_eq!(
            diff(Some("耐压 6200。"), Some("耐压6200."), true),
            Some(Diff::Same)
        );
        assert_eq!(
            diff(Some("耐压 6200。"), Some("耐压6200."), false),
            Some(Diff::Modified)
        );
        assert_eq!(diff(Some("a"), None, true), Some(Diff::NoBaseline));
        assert_eq!(diff(None, Some("a"), true), Some(Diff::BaselineOnly));
        assert_eq!(diff(None, None, true), None);
    }

    /// Baroverhaul 式布局：中文叫 SimplifiedChinese.xml；工作副本在别处；改了一条、英文改了一条。
    #[test]
    fn three_way_flow() {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("Mod/Localization");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(m.join("English.xml"), "<infotexts language=\"English\">\n  <a>Depth 6200</a>\n  <b>Bed</b>\n  <c>New thing</c>\n</infotexts>\n").unwrap();
        std::fs::write(m.join("SimplifiedChinese.xml"), "<infotexts language=\"Simplified Chinese\">\n  <a>耐压 6200</a>\n  <b>床</b>\n  <gone>旧条目</gone>\n</infotexts>\n").unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let r = crate::import(
            &mut s,
            reg.get("barotrauma").unwrap(),
            &d.path().join("Mod"),
            None,
        )
        .unwrap();
        assert_eq!(
            (r.imported, r.baseline),
            (2, 2),
            "按 language 属性找到了中文文件"
        );

        let work = d.path().join("work/SimplifiedChinese.xml");
        let w = set_working(&mut s, &reg, r.mod_id, None, Some(&work)).unwrap();
        assert!(w.copied_from_baseline && work.exists());
        std::fs::write(&work, "<infotexts language=\"Simplified Chinese\">\n  <a>耐压 6200</a>\n  <b>睡床</b>\n  <c>新东西</c>\n</infotexts>\n").unwrap();
        reimport(&mut s, &reg, r.mod_id).unwrap();

        let c = counts(&s, &reg, r.mod_id, true, None).unwrap();
        assert_eq!(
            (c.same, c.modified, c.no_baseline, c.baseline_only),
            (1, 1, 1, 0),
            "{c:?}"
        );
        let page = browse(
            &s,
            &reg,
            r.mod_id,
            &ReviewFilter {
                diff: Some(Diff::Modified),
                loose: true,
                base: UnitFilter {
                    limit: 50,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(page.items[0].unit.key, "b");
        assert_eq!(page.items[0].unit.baseline.as_deref(), Some("床"));
        let res = &s.resources(r.mod_id).unwrap()[0];
        assert_eq!(
            s.orphans(res.id).unwrap(),
            vec![("gone".to_owned(), "旧条目".to_owned())]
        );
        // mod 目录里的文件没被动过。
        assert!(
            std::fs::read_to_string(m.join("SimplifiedChinese.xml"))
                .unwrap()
                .contains("<b>床</b>")
        );
    }

    /// 切换失败不得留下破坏：新工作副本损坏/是目录、原文已删时，
    /// 之前导入的译文与已登记路径都必须原样保留；健康切换照常。
    #[test]
    fn failed_working_switch_keeps_imported_text_and_path() {
        let setup = || {
            let d = tempfile::tempdir().unwrap();
            let m = d.path().join("Mod/Localization");
            std::fs::create_dir_all(&m).unwrap();
            std::fs::write(
                m.join("English.xml"),
                "<infotexts language=\"English\">\n  <a>Depth</a>\n</infotexts>\n",
            )
            .unwrap();
            std::fs::write(
                m.join("SimplifiedChinese.xml"),
                "<infotexts language=\"Simplified Chinese\">\n  <a>深度</a>\n</infotexts>\n",
            )
            .unwrap();
            let reg = Registry::builtin().unwrap();
            let mut s = Store::open_in_memory().unwrap();
            let r = crate::import(
                &mut s,
                reg.get("barotrauma").unwrap(),
                &d.path().join("Mod"),
                None,
            )
            .unwrap();
            (d, reg, s, r.mod_id)
        };
        let assert_kept = |s: &Store, reg: &Registry, mod_id: i64| {
            let c = counts(s, reg, mod_id, true, None).unwrap();
            assert_eq!((c.same, c.baseline_only), (1, 0), "导入译文应保留：{c:?}");
            assert_eq!(
                s.resources(mod_id).unwrap()[0].working_path,
                None,
                "失败的切换不应登记新路径"
            );
        };

        // 形态一：新工作副本是损坏的 XML。
        let (d, reg, mut s, mod_id) = setup();
        let bad = d.path().join("bad.xml");
        std::fs::write(&bad, "<infotexts>\n<a>x</b>\n</infotexts>\n").unwrap();
        assert!(set_working(&mut s, &reg, mod_id, None, Some(&bad)).is_err());
        assert_kept(&s, &reg, mod_id);

        // 形态二：新工作副本路径是目录。
        let (d, reg, mut s, mod_id) = setup();
        let dir = d.path().join("adir");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(set_working(&mut s, &reg, mod_id, None, Some(&dir)).is_err());
        assert_kept(&s, &reg, mod_id);

        // 形态三：原文已删，此时切换（或清除）都应在清译文前失败。
        let (d, reg, mut s, mod_id) = setup();
        std::fs::remove_file(d.path().join("Mod/Localization/English.xml")).unwrap();
        let good = d.path().join("good.xml");
        std::fs::write(
            &good,
            "<infotexts language=\"Simplified Chinese\">\n  <a>深</a>\n</infotexts>\n",
        )
        .unwrap();
        assert!(set_working(&mut s, &reg, mod_id, None, Some(&good)).is_err());
        assert_kept(&s, &reg, mod_id);
        assert!(set_working(&mut s, &reg, mod_id, None, None).is_err());
        assert_kept(&s, &reg, mod_id);

        // 健康形态：有效工作副本照常切换，译文从新文件读。
        let (d, reg, mut s, mod_id) = setup();
        let good = d.path().join("good.xml");
        std::fs::write(
            &good,
            "<infotexts language=\"Simplified Chinese\">\n  <a>深</a>\n</infotexts>\n",
        )
        .unwrap();
        let w = set_working(&mut s, &reg, mod_id, None, Some(&good)).unwrap();
        assert!(!w.copied_from_baseline);
        let c = counts(&s, &reg, mod_id, true, None).unwrap();
        assert_eq!((c.same, c.modified), (0, 1), "{c:?}");
        assert!(s.resources(mod_id).unwrap()[0].working_path.is_some());
    }
}
