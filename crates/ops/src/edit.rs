//! 人工编辑用例：改译文、校对、定稿、标疑问。界面和 CLI 共用。
//!
//! 每次修改都经过状态机并写事件日志；改译文时顺带做占位符与术语检查，问题随结果返回（不阻止保存）。

use anyhow::{Context, Result, bail};
use unilang_core::{Event, Origin, Status};
use unilang_formats::Entry;
use unilang_profiles::Registry;
use unilang_qa::{Finding, Options as QaOptions};
use unilang_store::{EventRec, Store, UnitView};

use crate::terms::{self, Langs};

#[derive(Debug, Clone)]
pub struct EditOutcome {
    pub unit: UnitView,
    pub findings: Vec<Finding>,
}

fn load(store: &Store, unit_id: i64) -> Result<(i64, String, UnitView)> {
    store
        .unit_view(unit_id)?
        .with_context(|| format!("没有 id 为 {unit_id} 的条目"))
}

fn qa_for(
    store: &Store,
    reg: &Registry,
    mod_id: i64,
    v: &UnitView,
    text: &str,
) -> Result<Vec<Finding>> {
    let m = store.get_mod(mod_id)?.context("条目所属的 mod 不存在")?;
    let profile = reg.get(&m.game_id)?;
    let r = store
        .resources(mod_id)?
        .into_iter()
        .find(|r| r.id == v.resource_id)
        .context("条目所属的资源不存在")?;
    let matcher = terms::matcher(
        store,
        &m.game_id,
        Some(mod_id),
        &Langs::new(&r.source_lang, &r.target_lang),
    )?;
    let src = [Entry {
        key: v.key.clone(),
        value: v.source.clone(),
        line: 0,
        is_override: false,
    }];
    let tgt = [Entry {
        key: v.key.clone(),
        value: text.to_owned(),
        line: 0,
        is_override: false,
    }];
    let ignored = store.qa_ignored(v.unit_id)?;
    Ok(unilang_qa::check(
        &src,
        &tgt,
        &[],
        &profile.placeholders,
        Some(&matcher),
        QaOptions::default(),
    )
    .into_iter()
    .filter(|f| !ignored.iter().any(|k| k == f.kind.as_str()))
    .collect())
}

/// 原文里的占位符，按出现顺序去重。给界面做编号插入（Ctrl+Shift+1~9）。
pub fn placeholders(store: &Store, reg: &Registry, unit_id: i64) -> Result<Vec<String>> {
    let (mod_id, _, v) = load(store, unit_id)?;
    let m = store.get_mod(mod_id)?.context("条目所属的 mod 不存在")?;
    let profile = reg.get(&m.game_id)?;
    Ok(placeholder_list(&v.source, &profile.placeholders))
}

/// 原文里的占位符（按出现顺序去重）。多个模式命中重叠时与遮罩层同一口径：
/// 先出现者优先、同起点取更长者。否则 `{{name}}` 会同时列出内层 `{name}`，
/// 界面编号插入会把不存在的单层形态插进译文。
fn placeholder_list(source: &str, pats: &[regex::Regex]) -> Vec<String> {
    let mut hits: Vec<(usize, usize, &str)> = pats
        .iter()
        .flat_map(|re| re.find_iter(source))
        .filter(|h| h.end() > h.start())
        .map(|h| (h.start(), h.end(), h.as_str()))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut out: Vec<String> = Vec::new();
    let mut covered_until = 0;
    for (start, end, hit) in hits {
        if start < covered_until {
            continue;
        }
        covered_until = end;
        if !out.iter().any(|h| h == hit) {
            out.push(hit.to_owned());
        }
    }
    out
}

fn apply(
    store: &mut Store,
    unit_id: i64,
    event: Event,
    text: Option<&str>,
    actor: &str,
) -> Result<UnitView> {
    let (_, lang, v) = load(store, unit_id)?;
    let cur = v.status;
    let next: Status = cur.apply(event)?;
    let new_text = match text {
        Some(t) => Some(t.to_owned()),
        None => v.text.clone(),
    };
    let origin = (event == Event::HumanEdit).then_some(Origin::Human);
    let kind = match event {
        Event::HumanEdit => "human_edit",
        Event::Review => "review",
        Event::Finalize => "finalize",
        Event::MarkDoubt => "mark_doubt",
        Event::ClearDoubt => "clear_doubt",
        _ => "edit",
    };
    store.with_tx(|s| -> Result<()> {
        s.put_translation(unit_id, &lang, new_text.as_deref(), next, origin)?;
        s.log_event(EventRec {
            unit_id: Some(unit_id),
            lang: Some(&lang),
            kind,
            actor,
            old_text: v.text.as_deref(),
            new_text: new_text.as_deref(),
        })?;
        Ok(())
    })?;
    Ok(load(store, unit_id)?.2)
}

/// 只检查不保存：给界面在编辑时显示问题。
pub fn preview(store: &Store, reg: &Registry, unit_id: i64, text: &str) -> Result<Vec<Finding>> {
    let (mod_id, _, v) = load(store, unit_id)?;
    qa_for(store, reg, mod_id, &v, text)
}

/// 人工修改译文：状态变为「已翻译」并加锁，机器流程以后不会覆盖它。
pub fn set_text(
    store: &mut Store,
    reg: &Registry,
    unit_id: i64,
    text: &str,
    actor: &str,
) -> Result<EditOutcome> {
    if text.trim().is_empty() {
        bail!("译文不能为空");
    }
    let (mod_id, _, v) = load(store, unit_id)?;
    let findings = qa_for(store, reg, mod_id, &v, text)?;
    let unit = apply(store, unit_id, Event::HumanEdit, Some(text), actor)?;
    Ok(EditOutcome { unit, findings })
}

pub fn review(store: &mut Store, unit_id: i64, actor: &str) -> Result<UnitView> {
    apply(store, unit_id, Event::Review, None, actor)
}

pub fn finalize(store: &mut Store, unit_id: i64, actor: &str) -> Result<UnitView> {
    apply(store, unit_id, Event::Finalize, None, actor)
}

pub fn set_doubt(store: &mut Store, unit_id: i64, on: bool, actor: &str) -> Result<UnitView> {
    apply(
        store,
        unit_id,
        if on {
            Event::MarkDoubt
        } else {
            Event::ClearDoubt
        },
        None,
        actor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use unilang_core::State;

    #[test]
    fn placeholder_list_drops_nested_pattern_hits() {
        let pats = vec![
            regex::Regex::new(r"\{\{[^}]+\}\}").unwrap(),
            regex::Regex::new(r"\{[A-Za-z0-9_]+\}").unwrap(),
        ];
        // 嵌套：只列外层；相邻单/双层都列；重复去重、按出现顺序。
        assert_eq!(placeholder_list("Hello {{name}}", &pats), vec!["{{name}}"]);
        assert_eq!(
            placeholder_list("{a} {{b}} {a}", &pats),
            vec!["{a}", "{{b}}"]
        );
        // 健康对照：无占位符与普通单层不变。
        assert!(placeholder_list("Hello", &pats).is_empty());
        assert_eq!(placeholder_list("Hi {name}", &pats), vec!["{name}"]);
    }

    #[test]
    fn edit_review_finalize_flow_with_qa() {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("M");
        std::fs::create_dir_all(m.join("Texts")).unwrap();
        std::fs::write(
            m.join("Texts/English.xml"),
            "<infotexts language=\"English\"><a.k>Hello [name]</a.k></infotexts>",
        )
        .unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let mod_id = crate::import(&mut s, reg.get("barotrauma").unwrap(), &m, None)
            .unwrap()
            .mod_id;
        let page = s
            .browse_units(
                mod_id,
                &unilang_store::UnitFilter {
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        let id = page.items[0].unit_id;

        assert!(set_text(&mut s, &reg, id, "  ", "me").is_err());
        let out = set_text(&mut s, &reg, id, "你好", "me").unwrap();
        assert_eq!(out.unit.status.state, State::Translated);
        assert!(out.unit.status.locked);
        assert!(
            out.findings
                .iter()
                .any(|f| f.kind == unilang_qa::Kind::PlaceholderMismatch),
            "丢了 [name] 要提示"
        );

        let ok = set_text(&mut s, &reg, id, "你好 [name]", "me").unwrap();
        assert!(ok.findings.is_empty());
        assert!(finalize(&mut s, id, "me").is_err(), "没校对不能定稿");
        assert_eq!(
            review(&mut s, id, "me").unwrap().status.state,
            State::Reviewed
        );
        assert_eq!(
            finalize(&mut s, id, "me").unwrap().status.state,
            State::Final
        );
        assert!(set_doubt(&mut s, id, true, "me").unwrap().status.doubt);
        let hist = s.unit_history(id, 10).unwrap();
        assert_eq!(hist[0].1, "mark_doubt");
        assert_eq!(hist.iter().filter(|h| h.1 == "human_edit").count(), 2);
    }
}
