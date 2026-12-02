//! 批量操作与查找替换。每次都建一个撤销批次，可以整批撤销。
//!
//! 每条都走和单条编辑相同的路径（状态机 + 事件日志 + 人工锁），
//! 不能做的条目跳过并说明原因，不会中断整批。

use anyhow::{Context, Result, bail};
use regex::{NoExpand, Regex, RegexBuilder};
use unilang_profiles::Registry;
use unilang_store::Store;

use crate::edit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Review,
    Finalize,
    Doubt(bool),
    /// 采用 mod 自带的译文（作为人工修改，会加锁）。
    AdoptBaseline,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Review => "批量校对通过",
            Action::Finalize => "批量定稿",
            Action::Doubt(true) => "批量标疑问",
            Action::Doubt(false) => "批量取消疑问",
            Action::AdoptBaseline => "批量采用自带版",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BulkReport {
    pub done: usize,
    /// （条目 id，原因）
    pub skipped: Vec<(i64, String)>,
    /// 可撤销的批次；一条都没改时为空。
    pub batch: Option<i64>,
}

fn lang_of(store: &Store, unit_id: i64) -> Result<(i64, String)> {
    let (mod_id, lang, _) = store
        .unit_view(unit_id)?
        .with_context(|| format!("没有条目 #{unit_id}"))?;
    Ok((mod_id, lang))
}

/// 对一批条目执行同一个动作。条目必须都属于 `mod_id`。
pub fn apply(
    store: &mut Store,
    reg: &Registry,
    mod_id: i64,
    ids: &[i64],
    action: Action,
) -> Result<BulkReport> {
    let batch = store.undo_begin(mod_id, &format!("{}（{} 条）", action.label(), ids.len()))?;
    let mut rep = BulkReport::default();
    for &id in ids {
        let (m, lang) = lang_of(store, id)?;
        if m != mod_id {
            rep.skipped.push((id, "不属于这个 mod".into()));
            continue;
        }
        store.undo_snapshot(batch, id, &lang)?;
        let r = match action {
            Action::Review => edit::review(store, id, "bulk").map(|_| ()),
            Action::Finalize => edit::finalize(store, id, "bulk").map(|_| ()),
            Action::Doubt(on) => edit::set_doubt(store, id, on, "bulk").map(|_| ()),
            Action::AdoptBaseline => match store
                .unit_view(id)?
                .and_then(|(_, _, v)| v.baseline.filter(|b| v.text.as_deref() != Some(b.as_str())))
            {
                Some(b) => edit::set_text(store, reg, id, &b, "bulk").map(|_| ()),
                None => Err(anyhow::anyhow!("没有自带译文，或已经一致")),
            },
        };
        match r {
            Ok(()) => rep.done += 1,
            Err(e) => {
                store.undo_discard(batch, id)?;
                rep.skipped.push((id, format!("{e:#}")));
            }
        }
    }
    rep.batch = (rep.done > 0).then_some(batch);
    Ok(rep)
}

#[derive(Debug, Clone)]
pub struct ReplaceSpec {
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub ignore_case: bool,
}

impl ReplaceSpec {
    fn compile(&self) -> Result<Regex> {
        if self.find.is_empty() {
            bail!("要查找的内容不能为空");
        }
        let pat = if self.regex {
            self.find.clone()
        } else {
            regex::escape(&self.find)
        };
        RegexBuilder::new(&pat)
            .case_insensitive(self.ignore_case)
            .size_limit(1 << 20)
            .build()
            .with_context(|| format!("正则写法不对：{}", self.find))
    }

    fn apply_to(&self, re: &Regex, text: &str) -> String {
        if self.regex {
            re.replace_all(text, self.replace.as_str()).into_owned()
        } else {
            re.replace_all(text, NoExpand(&self.replace)).into_owned()
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReplaceHit {
    pub unit_id: i64,
    pub key: String,
    pub old: String,
    pub new: String,
    pub locked: bool,
}

/// 只在译文里找。`ids` 是候选范围（通常是当前筛选的全部结果）。
pub fn replace_preview(
    store: &Store,
    ids: &[i64],
    spec: &ReplaceSpec,
    limit: usize,
) -> Result<(usize, Vec<ReplaceHit>)> {
    let re = spec.compile()?;
    let mut total = 0;
    let mut out = Vec::new();
    for &id in ids {
        let Some((_, _, v)) = store.unit_view(id)? else {
            continue;
        };
        let Some(text) = v.text else { continue };
        if !re.is_match(&text) {
            continue;
        }
        let new = spec.apply_to(&re, &text);
        if new == text {
            continue;
        }
        total += 1;
        if out.len() < limit {
            out.push(ReplaceHit {
                unit_id: id,
                key: v.key,
                old: text,
                new,
                locked: v.status.locked,
            });
        }
    }
    Ok((total, out))
}

/// 对勾选的条目执行替换（作为人工修改）。替换结果在服务端重新计算，不信任客户端传来的新文本。
pub fn replace_apply(
    store: &mut Store,
    reg: &Registry,
    mod_id: i64,
    ids: &[i64],
    spec: &ReplaceSpec,
) -> Result<BulkReport> {
    let re = spec.compile()?;
    let batch = store.undo_begin(
        mod_id,
        &format!("替换「{}」→「{}」", spec.find, spec.replace),
    )?;
    let mut rep = BulkReport::default();
    for &id in ids {
        let Some((m, lang, v)) = store.unit_view(id)? else {
            continue;
        };
        if m != mod_id {
            rep.skipped.push((id, "不属于这个 mod".into()));
            continue;
        }
        let Some(text) = v.text else { continue };
        let new = spec.apply_to(&re, &text);
        if new == text || new.trim().is_empty() {
            continue;
        }
        store.undo_snapshot(batch, id, &lang)?;
        match edit::set_text(store, reg, id, &new, "replace") {
            Ok(_) => rep.done += 1,
            Err(e) => {
                store.undo_discard(batch, id)?;
                rep.skipped.push((id, format!("{e:#}")));
            }
        }
    }
    rep.batch = (rep.done > 0).then_some(batch);
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unilang_core::State;

    fn setup() -> (tempfile::TempDir, Store, Registry, i64, Vec<i64>) {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("M/Texts");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(
            m.join("English.xml"),
            "<infotexts language=\"English\"><a>Suit</a><b>Old suit</b><c>Bed</c></infotexts>",
        )
        .unwrap();
        std::fs::write(
            m.join("ChineseSimplified.xml"),
            "<infotexts language=\"Simplified Chinese\"><a>潜水服</a><b>旧潜水服</b></infotexts>",
        )
        .unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let id = crate::import(
            &mut s,
            reg.get("barotrauma").unwrap(),
            &d.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;
        let ids = s
            .browse_units(
                id,
                &unilang_store::UnitFilter {
                    limit: 0,
                    ..Default::default()
                },
            )
            .unwrap()
            .items
            .iter()
            .map(|u| u.unit_id)
            .collect();
        (d, s, reg, id, ids)
    }

    #[test]
    fn bulk_review_skips_untranslated_and_undo_restores() {
        let (_d, mut s, reg, m, ids) = setup();
        let r = apply(&mut s, &reg, m, &ids, Action::Review).unwrap();
        assert_eq!((r.done, r.skipped.len()), (2, 1), "c 没有译文，不能校对");
        assert_eq!(s.counts(m).unwrap().reviewed, 2);
        assert_eq!(s.undo_apply(r.batch.unwrap(), "t").unwrap(), 2);
        let c = s.counts(m).unwrap();
        assert_eq!((c.reviewed, c.translated), (0, 2));
        assert_eq!(
            s.undo_apply(r.batch.unwrap(), "t").unwrap(),
            0,
            "不能撤销两次"
        );
    }

    #[test]
    fn replace_preview_apply_undo() {
        let (_d, mut s, reg, m, ids) = setup();
        let spec = ReplaceSpec {
            find: "潜水服".into(),
            replace: "潜水衣".into(),
            regex: false,
            ignore_case: false,
        };
        let (n, hits) = replace_preview(&s, &ids, &spec, 10).unwrap();
        assert_eq!(n, 2);
        assert_eq!(hits[1].new, "旧潜水衣");
        let only_a = [hits[0].unit_id];
        let r = replace_apply(&mut s, &reg, m, &only_a, &spec).unwrap();
        assert_eq!(r.done, 1);
        let v = s.unit_view(only_a[0]).unwrap().unwrap().2;
        assert_eq!(
            (v.text.as_deref(), v.status.state, v.status.locked),
            (Some("潜水衣"), State::Translated, true)
        );
        s.undo_apply(r.batch.unwrap(), "t").unwrap();
        let v = s.unit_view(only_a[0]).unwrap().unwrap().2;
        assert_eq!(
            (v.text.as_deref(), v.status.locked),
            (Some("潜水服"), false)
        );

        let re = ReplaceSpec {
            find: r"(\S)潜水".into(),
            replace: "$1深海".into(),
            regex: true,
            ignore_case: false,
        };
        assert_eq!(
            replace_preview(&s, &ids, &re, 10).unwrap().1[0].new,
            "旧深海服"
        );
        let lit = ReplaceSpec {
            find: "潜水服".into(),
            replace: "$1".into(),
            regex: false,
            ignore_case: false,
        };
        assert_eq!(
            replace_preview(&s, &ids, &lit, 10).unwrap().1[0].new,
            "$1",
            "非正则时 $1 按字面"
        );
        assert!(
            replace_preview(
                &s,
                &ids,
                &ReplaceSpec {
                    find: "(".into(),
                    replace: String::new(),
                    regex: true,
                    ignore_case: false
                },
                10
            )
            .is_err()
        );
    }
}
