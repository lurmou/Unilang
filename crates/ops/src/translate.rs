//! 批量翻译流水线（架构文档 §6）：
//!
//! ```text
//! 待翻译单元 → 机翻引擎链（缓存 → 配额 → 调用 → 遮罩还原）→ 术语检查
//!            → 大模型精修（候选 + 术语 + TM 参考；没过检查时带原因重试一次）→ 写回
//! ```
//!
//! 每批处理完立即写库，中断后重跑只处理剩下的。结果都是「机翻草稿」；
//! 没通过术语检查但仍写入的，会标上「有疑问」交给人工。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use unilang_core::lang::canonical;
use unilang_core::{Event, Origin, State, Status, source_hash};
use unilang_mt::engines::utc_month_now;
use unilang_mt::llm::{Context, Item, OpenAiCompat};
use unilang_mt::mask::to_brackets;
use unilang_mt::{
    Batch, Engine, EngineConfig, EngineError, MaskStyle, Masked, Masker, translate_with_retry,
};
use unilang_profiles::Profile;
use unilang_store::{EventRec, Store};
use unilang_termbase::{Matcher, Violation};

use crate::terms::{self, Langs};
use crate::tm::{self, Query};

/// 参与本次翻译的一个机翻引擎。
pub struct MtEngine {
    pub config: EngineConfig,
    pub engine: Rc<dyn Engine>,
}

/// 负责精修的大模型。
pub struct LlmEngine {
    pub config: EngineConfig,
    pub engine: Rc<OpenAiCompat>,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// 每批条数（会再按各引擎上限切分）。
    pub batch: usize,
    /// 最多处理多少条（试跑用）。
    pub limit: Option<usize>,
    /// 只统计，不调用引擎、不写库。
    pub dry_run: bool,
    /// 只翻译这些条目（界面里勾选的）；为空表示不限。
    pub only: Option<std::collections::HashSet<i64>>,
    /// 给大模型看哪些上下文。
    pub context: ContextOpts,
}

/// 大模型上下文开关。全开最准，关掉能省输入字数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextOpts {
    /// 命中的术语。
    pub terms: bool,
    /// 翻译记忆里相似的已有译文。
    pub examples: bool,
    /// 同一文件里前后相邻的条目。
    pub neighbors: bool,
}

impl Default for ContextOpts {
    fn default() -> Self {
        ContextOpts {
            terms: true,
            examples: true,
            neighbors: true,
        }
    }
}

impl ContextOpts {
    fn tag(self) -> String {
        format!(
            "t{}e{}n{}",
            self.terms as u8, self.examples as u8, self.neighbors as u8
        )
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            batch: 20,
            limit: None,
            dry_run: false,
            only: None,
            context: ContextOpts::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub considered: usize,
    pub chars: u64,
    pub mt_filled: usize,
    pub llm_filled: usize,
    /// 写入了，但没通过术语检查，已标「有疑问」。
    pub doubtful: usize,
    pub cache_hits: usize,
    /// 每个引擎本次实际发送的字符数。
    pub sent: BTreeMap<String, u64>,
    /// 被跳过 / 停用的引擎及原因（每个引擎只记第一次）。
    pub skipped: Vec<(String, String)>,
    /// 没能产出可用译文的条目：(key, 原因)。
    pub failed: Vec<(String, String)>,
}

impl Report {
    fn skip(&mut self, engine: &str, why: String) {
        if !self.skipped.iter().any(|(e, _)| e == engine) {
            self.skipped.push((engine.to_owned(), why));
        }
    }
}

#[derive(Clone)]
struct Pending {
    unit_id: i64,
    key: String,
    source: String,
    status: Status,
    old: Option<String>,
    /// 前后相邻条目：「原文」或「原文 → 已有译文」。
    nearby: Vec<String>,
}

/// 一条候选：来源引擎、`⟦n⟧` 风格的遮罩译文、还原后的译文、术语问题。
#[derive(Clone)]
struct Candidate {
    engine: String,
    bracketed: String,
    text: String,
    violations: Vec<Violation>,
}

fn describe(v: &[Violation]) -> String {
    v.iter()
        .map(|x| match x {
            Violation::Missing { source, expected } => {
                format!("「{source}」必须译为「{expected}」")
            }
            Violation::Forbidden {
                source,
                used,
                expected,
            } => {
                format!("「{source}」不能译为「{used}」，应为「{expected}」")
            }
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn cache_key(parts: &[&str]) -> String {
    source_hash(&parts.join("\u{1f}"))
}

/// 一个资源处理期间不变的上下文。
struct Ctx<'a> {
    store: &'a Store,
    month: &'a str,
    sl: String,
    tl: String,
    game: &'a str,
    mod_name: &'a str,
    term_version: String,
    matcher: &'a Matcher,
    masker: &'a Masker,
    context: ContextOpts,
}

/// 本次运行中出了不可恢复错误（鉴权、额度、网络重试耗尽）的引擎，后续批次不再调用。
type Down = HashSet<String>;

fn stop(err: EngineError, id: &str, cx: &Ctx<'_>, down: &mut Down, rep: &mut Report) -> Result<()> {
    if let EngineError::Quota(msg) = &err {
        cx.store.mark_exhausted(id, cx.month, msg)?;
        rep.skip(id, format!("额度用完：{msg}"));
    } else {
        rep.skip(id, err.to_string());
    }
    down.insert(id.to_owned());
    Ok(())
}

/// 用一个机翻引擎翻译还没有候选的条目。
async fn run_mt(
    e: &MtEngine,
    items: &[Pending],
    cands: &mut [Option<Candidate>],
    cx: &Ctx<'_>,
    down: &mut Down,
    rep: &mut Report,
) -> Result<()> {
    let id = e.config.id.as_str();
    if down.contains(id) {
        return Ok(());
    }
    let todo: Vec<usize> = (0..items.len()).filter(|&i| cands[i].is_none()).collect();
    if todo.is_empty() {
        return Ok(());
    }
    let usage = cx.store.usage(id, cx.month)?;
    if usage.exhausted {
        rep.skip(
            id,
            format!("本月额度已用完（{}）", usage.note.unwrap_or_default()),
        );
        down.insert(id.to_owned());
        return Ok(());
    }
    let style = e.engine.mask_style();
    let fp = e.engine.fingerprint();
    let masked: Vec<Masked> = todo
        .iter()
        .map(|&i| cx.masker.mask(&items[i].source, style))
        .collect();
    let keys: Vec<String> = masked
        .iter()
        .map(|m| cache_key(&["mt", &fp, &cx.sl, &cx.tl, &m.text]))
        .collect();

    let mut raw: Vec<Option<String>> = Vec::with_capacity(todo.len());
    for k in &keys {
        let hit = cx.store.cache_get(k)?;
        rep.cache_hits += hit.is_some() as usize;
        raw.push(hit);
    }
    let miss: Vec<usize> = (0..todo.len()).filter(|&j| raw[j].is_none()).collect();
    let need: u64 = miss
        .iter()
        .map(|&j| masked[j].text.chars().count() as u64)
        .sum();
    let over = e
        .config
        .monthly_chars
        .is_some_and(|l| need > 0 && usage.chars + need > l);
    if over {
        rep.skip(
            id,
            format!(
                "本月已用 {} / {} 字符",
                usage.chars,
                e.config.monthly_chars.unwrap_or(0)
            ),
        );
        down.insert(id.to_owned());
    } else {
        for chunk in miss.chunks(e.engine.max_batch().max(1)) {
            let batch = Batch {
                texts: chunk.iter().map(|&j| masked[j].text.clone()).collect(),
                source_lang: cx.sl.clone(),
                target_lang: cx.tl.clone(),
            };
            match translate_with_retry(e.engine.as_ref(), &batch, 3).await {
                Ok(out) => {
                    let chars = batch.chars();
                    cx.store.add_usage(id, cx.month, chars)?;
                    *rep.sent.entry(id.into()).or_insert(0) += chars;
                    for (&j, t) in chunk.iter().zip(out) {
                        cx.store.cache_put(&keys[j], id, &t)?;
                        raw[j] = Some(t);
                    }
                }
                Err(err) => {
                    stop(err, id, cx, down, rep)?;
                    break;
                }
            }
        }
    }
    for (j, &i) in todo.iter().enumerate() {
        let Some(r) = &raw[j] else { continue };
        match Masker::unmask(r, &masked[j], style) {
            Ok(text) => {
                let violations = unilang_termbase::check(cx.matcher, &items[i].source, &text);
                cands[i] = Some(Candidate {
                    engine: id.into(),
                    bracketed: to_brackets(r, style),
                    text,
                    violations,
                });
            }
            Err(err) => rep
                .failed
                .push((items[i].key.clone(), format!("{id}：{err}"))),
        }
    }
    Ok(())
}

/// 本批共享给大模型的上下文：命中的术语 + 每条最像的一条已有译文。
fn llm_context(items: &[Pending], cx: &Ctx<'_>) -> Result<Context> {
    let mut seen = HashSet::new();
    let mut ctx = Context {
        game: Some(cx.game.into()),
        mod_name: Some(cx.mod_name.into()),
        ..Default::default()
    };
    for p in items {
        if cx.context.terms {
            for t in cx.matcher.relevant(&p.source) {
                if ctx.terms.len() < 40 && seen.insert(t.source.to_lowercase()) {
                    ctx.terms.push((t.source.clone(), t.target.clone()));
                }
            }
        }
        if cx.context.examples && ctx.examples.len() < 10 {
            let q = Query {
                source: &p.source,
                source_lang: &cx.sl,
                target_lang: &cx.tl,
                game_id: cx.game,
                key: None,
            };
            if let Some(best) = tm::lookup(cx.store, q, 75, 1)?.into_iter().next()
                && best.score < 100
            {
                ctx.examples.push((best.hit.source, best.hit.target));
            }
        }
    }
    Ok(ctx)
}

async fn refine_with_retry(
    e: &OpenAiCompat,
    items: &[Item],
    cx: &Ctx<'_>,
    ctx: &Context,
) -> Result<HashMap<String, String>, EngineError> {
    let mut delay = std::time::Duration::from_millis(800);
    let mut attempt = 1;
    loop {
        match e.refine(items, &cx.sl, &cx.tl, ctx).await {
            Err(err) if err.retryable() && attempt < 3 => {
                tokio::time::sleep(delay).await;
                delay *= 2;
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// 大模型精修 / 翻译：返回 条目下标 → 候选。
async fn run_llm(
    l: &LlmEngine,
    items: &[Pending],
    mt: &[Option<Candidate>],
    cx: &Ctx<'_>,
    down: &mut Down,
    rep: &mut Report,
) -> Result<HashMap<usize, Candidate>> {
    let id = l.config.id.as_str();
    let mut out: HashMap<usize, Candidate> = HashMap::new();
    if down.contains(id) {
        return Ok(out);
    }
    if cx.store.usage(id, cx.month)?.exhausted {
        rep.skip(id, "本月额度已用完".into());
        down.insert(id.to_owned());
        return Ok(out);
    }
    let fp = l.engine.fingerprint();
    let masked: Vec<Masked> = items
        .iter()
        .map(|p| cx.masker.mask(&p.source, MaskStyle::Brackets))
        .collect();
    let ctx = llm_context(items, cx)?;
    let mut problems: HashMap<usize, String> = mt
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            c.as_ref()
                .filter(|c| !c.violations.is_empty())
                .map(|c| (i, describe(&c.violations)))
        })
        .collect();
    let mut todo: Vec<usize> = (0..items.len()).collect();

    for round in 0..2 {
        let mut retry = Vec::new();
        for chunk in todo.chunks(l.engine.max_batch().max(1)) {
            // (下标, 请求, 缓存键)
            let reqs: Vec<(usize, Item, String)> = chunk
                .iter()
                .map(|&i| {
                    let item = Item {
                        id: i.to_string(),
                        source: masked[i].text.clone(),
                        candidates: mt[i].iter().map(|c| c.bracketed.clone()).collect(),
                        problem: problems.get(&i).cloned(),
                        key: Some(items[i].key.clone()),
                        nearby: if cx.context.neighbors {
                            items[i].nearby.clone()
                        } else {
                            Vec::new()
                        },
                    };
                    let key = cache_key(&[
                        "llm",
                        &fp,
                        &cx.sl,
                        &cx.tl,
                        &cx.term_version,
                        &cx.context.tag(),
                        &item.source,
                        &item.candidates.join("\u{1e}"),
                        item.problem.as_deref().unwrap_or(""),
                        &item.nearby.join("\u{1e}"),
                    ]);
                    (i, item, key)
                })
                .collect();
            let mut got: HashMap<usize, String> = HashMap::new();
            let mut ask: Vec<Item> = Vec::new();
            for (i, item, key) in &reqs {
                match cx.store.cache_get(key)? {
                    Some(t) => {
                        rep.cache_hits += 1;
                        got.insert(*i, t);
                    }
                    None => ask.push(item.clone()),
                }
            }
            if !ask.is_empty() {
                match refine_with_retry(&l.engine, &ask, cx, &ctx).await {
                    Ok(m) => {
                        let chars: u64 = ask.iter().map(|r| r.source.chars().count() as u64).sum();
                        cx.store.add_usage(id, cx.month, chars)?;
                        *rep.sent.entry(id.into()).or_insert(0) += chars;
                        for (i, _, key) in &reqs {
                            if let Some(t) = m.get(&i.to_string()) {
                                cx.store.cache_put(key, id, t)?;
                                got.insert(*i, t.clone());
                            }
                        }
                    }
                    Err(err) => {
                        stop(err, id, cx, down, rep)?;
                        return Ok(out);
                    }
                }
            }
            for &i in chunk {
                let Some(t) = got.get(&i) else {
                    problems.insert(i, "上一次漏掉了这一条".into());
                    retry.push(i);
                    continue;
                };
                match Masker::unmask(t, &masked[i], MaskStyle::Brackets) {
                    Ok(text) => {
                        let violations =
                            unilang_termbase::check(cx.matcher, &items[i].source, &text);
                        if !violations.is_empty() {
                            problems.insert(i, describe(&violations));
                            retry.push(i);
                        }
                        let better = out.get(&i).is_none_or(|old| !old.violations.is_empty());
                        if better {
                            out.insert(
                                i,
                                Candidate {
                                    engine: id.into(),
                                    bracketed: t.clone(),
                                    text,
                                    violations,
                                },
                            );
                        }
                    }
                    Err(err) => {
                        problems.insert(i, format!("{err}；占位符 ⟦n⟧ 必须全部原样保留"));
                        retry.push(i);
                    }
                }
            }
        }
        if round == 0 {
            todo = retry;
            if todo.is_empty() {
                break;
            }
        }
    }
    Ok(out)
}

/// 从候选里挑结果：通过检查的大模型 > 通过检查的机翻 > 大模型（有疑问）> 机翻（有疑问）。
fn pick(llm: Option<&Candidate>, mt: Option<&Candidate>) -> Option<(Candidate, Origin)> {
    let l = llm.cloned().map(|c| (c, Origin::Llm));
    let t = mt.cloned().map(|c| (c, Origin::Mt));
    let ok =
        |x: &Option<(Candidate, Origin)>| x.as_ref().is_some_and(|(c, _)| c.violations.is_empty());
    if ok(&l) {
        l
    } else if ok(&t) {
        t
    } else {
        l.or(t)
    }
}

/// 翻译一个 mod 的未翻译 / 需复核（且未锁定）条目。
pub fn translate(
    store: &mut Store,
    profile: &Profile,
    mod_id: i64,
    mt: &[MtEngine],
    llm: &[LlmEngine],
    opts: &Options,
) -> Result<Report> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("启动异步运行时")?;
    let masker = Masker::new(profile.placeholders.clone());
    let month = utc_month_now();
    let mut rep = Report::default();
    let mut down = Down::new();
    let mut budget = opts.limit.unwrap_or(usize::MAX);

    for r in store.resources(mod_id)? {
        if budget == 0 {
            break;
        }
        let langs = Langs::new(&r.source_lang, &r.target_lang);
        let matcher = terms::matcher(store, &m.game_id, Some(mod_id), &langs)?;
        let scopes = [
            "global".to_owned(),
            format!("game:{}", m.game_id),
            format!("mod:{mod_id}"),
        ];
        let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
        let term_version = store.term_version(&scope_refs, &langs.source, &langs.target)?;
        let all = store.units_with_translation(r.id, &r.target_lang)?;
        // 相邻条目只给一行摘要，太长的截断，免得撑大请求。
        let brief = |i: usize| -> Option<String> {
            let u = all.get(i)?;
            let cut = |s: &str| s.chars().take(120).collect::<String>();
            if u.source.trim().is_empty() {
                return None;
            }
            Some(match u.tr.as_ref().and_then(|t| t.text.as_deref()) {
                Some(t) if !t.trim().is_empty() => format!("{} → {}", cut(&u.source), cut(t)),
                _ => cut(&u.source),
            })
        };
        let pending: Vec<Pending> = all
            .iter()
            .enumerate()
            .filter_map(|(i, u)| {
                let (status, old) = match &u.tr {
                    Some(t) => (t.status, t.text.clone()),
                    None => (Status::NEW, None),
                };
                let open = matches!(status.state, State::Untranslated | State::NeedsReview)
                    && !status.locked;
                let picked = opts.only.as_ref().is_none_or(|o| o.contains(&u.unit_id));
                (open && picked && !u.source.trim().is_empty()).then(|| Pending {
                    unit_id: u.unit_id,
                    key: u.key.clone(),
                    source: u.source.clone(),
                    status,
                    old,
                    nearby: i
                        .checked_sub(1)
                        .and_then(brief)
                        .into_iter()
                        .chain(brief(i + 1))
                        .collect(),
                })
            })
            .take(budget)
            .collect();
        budget -= pending.len();
        rep.considered += pending.len();
        rep.chars += pending
            .iter()
            .map(|p| p.source.chars().count() as u64)
            .sum::<u64>();
        if opts.dry_run || pending.is_empty() {
            continue;
        }

        for chunk in pending.chunks(opts.batch.max(1)) {
            let (picks, failed_keys) = {
                let cx = Ctx {
                    store,
                    month: &month,
                    sl: canonical(&r.source_lang),
                    tl: canonical(&r.target_lang),
                    game: &m.game_id,
                    mod_name: &m.name,
                    term_version: term_version.clone(),
                    matcher: &matcher,
                    masker: &masker,
                    context: opts.context,
                };
                let mut cands: Vec<Option<Candidate>> = vec![None; chunk.len()];
                for e in mt {
                    rt.block_on(run_mt(e, chunk, &mut cands, &cx, &mut down, &mut rep))?;
                }
                // 大模型按顺序：前一个停用（出错、额度用完）后，没精修到的条目交给下一个。
                let mut refined: HashMap<usize, Candidate> = HashMap::new();
                for l in llm {
                    if down.contains(&l.config.id) {
                        continue;
                    }
                    let rest: Vec<usize> =
                        (0..chunk.len()).filter(|i| !refined.contains_key(i)).collect();
                    if rest.is_empty() {
                        break;
                    }
                    let sub: Vec<Pending> = rest.iter().map(|&i| chunk[i].clone()).collect();
                    let sub_mt: Vec<Option<Candidate>> =
                        rest.iter().map(|&i| cands[i].clone()).collect();
                    let got =
                        rt.block_on(run_llm(l, &sub, &sub_mt, &cx, &mut down, &mut rep))?;
                    for (j, c) in got {
                        refined.insert(rest[j], c);
                    }
                    if !down.contains(&l.config.id) {
                        break;
                    }
                }
                let picks: Vec<Option<(Candidate, Origin)>> = (0..chunk.len())
                    .map(|i| pick(refined.get(&i), cands[i].as_ref()))
                    .collect();
                let failed: HashSet<String> = rep.failed.iter().map(|(k, _)| k.clone()).collect();
                (picks, failed)
            };

            store.with_tx(|s| -> Result<()> {
                for (p, choice) in chunk.iter().zip(&picks) {
                    let Some((c, origin)) = choice else {
                        if !failed_keys.contains(&p.key) {
                            rep.failed
                                .push((p.key.clone(), "没有引擎产出可用译文".into()));
                        }
                        continue;
                    };
                    let mut next = p.status.apply(Event::MachineFill)?;
                    if !c.violations.is_empty() {
                        next = next.apply(Event::MarkDoubt)?;
                        rep.doubtful += 1;
                    }
                    s.put_translation(
                        p.unit_id,
                        &r.target_lang,
                        Some(&c.text),
                        next,
                        Some(*origin),
                    )?;
                    s.log_event(EventRec {
                        unit_id: Some(p.unit_id),
                        lang: Some(&r.target_lang),
                        kind: if *origin == Origin::Llm {
                            "llm_fill"
                        } else {
                            "mt_fill"
                        },
                        actor: &c.engine,
                        old_text: p.old.as_deref(),
                        new_text: Some(&c.text),
                    })?;
                    if *origin == Origin::Llm {
                        rep.llm_filled += 1;
                    } else {
                        rep.mt_filled += 1;
                    }
                    // 某个引擎失败但别的引擎补上了：不算失败。
                    rep.failed.retain(|(k, _)| k != &p.key);
                }
                Ok(())
            })?;
            if mt.iter().all(|e| down.contains(&e.config.id))
                && llm.iter().all(|l| down.contains(&l.config.id))
            {
                return Ok(rep);
            }
        }
    }
    Ok(rep)
}

#[cfg(test)]
#[path = "translate_tests.rs"]
mod tests;
