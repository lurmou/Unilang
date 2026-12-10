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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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

/// 译前 / 译后替换规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceRule {
    pub pattern: String,
    pub replace: String,
    pub regex: bool,
}

/// 编译用户自定义文本保护正则（每条非空行按正则编译，用于送翻前掩码、译后无损还原）。
pub fn compile_protect(patterns: &[String]) -> Result<Vec<regex::Regex>> {
    let mut out = Vec::new();
    for raw in patterns {
        let p = raw.trim();
        if p.is_empty() {
            continue;
        }
        let re = regex::RegexBuilder::new(p)
            .size_limit(1 << 20)
            .build()
            .with_context(|| format!("文本保护正则无效：{p}"))?;
        out.push(re);
    }
    Ok(out)
}

/// 校验并编译替换规则中的正则（给设置保存前做校验）。
pub fn validate_replace_rules(rules: &[ReplaceRule]) -> Result<()> {
    for r in rules {
        if r.regex && !r.pattern.is_empty() {
            regex::RegexBuilder::new(&r.pattern)
                .size_limit(1 << 20)
                .build()
                .with_context(|| format!("替换规则正则无效：{}", r.pattern))?;
        }
    }
    Ok(())
}

/// 已预编译的替换规则（避免在批量翻译热循环中逐条重复编译正则）。
enum CompiledRule {
    Literal { pattern: String, replace: String },
    Regex { re: regex::Regex, replace: String },
}

fn compile_replace_rules(rules: &[ReplaceRule]) -> Vec<CompiledRule> {
    let mut out = Vec::with_capacity(rules.len());
    for r in rules {
        if r.pattern.is_empty() {
            continue;
        }
        if r.regex {
            if let Ok(re) = regex::RegexBuilder::new(&r.pattern)
                .size_limit(1 << 20)
                .build()
            {
                out.push(CompiledRule::Regex {
                    re,
                    replace: r.replace.clone(),
                });
            }
        } else {
            out.push(CompiledRule::Literal {
                pattern: r.pattern.clone(),
                replace: r.replace.clone(),
            });
        }
    }
    out
}

fn apply_compiled_rules(text: &str, rules: &[CompiledRule]) -> String {
    if rules.is_empty() {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for r in rules {
        match r {
            CompiledRule::Regex { re, replace } => {
                out = re.replace_all(&out, replace.as_str()).into_owned();
            }
            CompiledRule::Literal { pattern, replace } => {
                out = out.replace(pattern, replace);
            }
        }
    }
    out
}

/// 顺序应用一组译前或译后替换规则。
pub fn apply_rules(text: &str, rules: &[ReplaceRule]) -> String {
    if rules.is_empty() {
        return text.to_owned();
    }
    let compiled = compile_replace_rules(rules);
    apply_compiled_rules(text, &compiled)
}

/// 翻译进度回调包装（保留 `Options` 的 `Debug + Clone` 能力）。
#[derive(Clone)]
pub struct ProgressHook(pub Arc<dyn Fn(usize, usize, String) + Send + Sync>);

impl std::fmt::Debug for ProgressHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressHook(..)")
    }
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
    /// 同批相同原文是否合并只发一次给大模型（默认 true 省 Token；关闭时每条按各自上下文独立翻译）。
    pub dedup_source: bool,
    /// 外部取消信号：置为 true 后在当前批次结束后安全停跑（已完成批次已落库）。
    pub cancel: Option<Arc<AtomicBool>>,
    /// 额外的自定义文本保护正则（与游戏内置占位符一起掩码保护）。
    pub extra_protect: Vec<regex::Regex>,
    /// 译前替换规则（送翻前作用于原文）。
    pub pre_replace: Vec<ReplaceRule>,
    /// 译后替换规则（还原占位符后、写库前作用于译文）。
    pub post_replace: Vec<ReplaceRule>,
    /// 仅重翻已标 `doubt = true` 且未锁定的 `draft` / `translated` 条目（不动已校对/定稿/未译条目）。
    pub only_doubt: bool,
    /// 可选进度回调：`(已完成条数, 总待处理条数, 阶段摘要)`。
    pub on_progress: Option<ProgressHook>,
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
    /// 同实体关联条目（仅对适配器显式声明的游戏生效，如潜渊症；默认关闭以防 Token 膨胀与 Prompt 干扰）。
    pub related: bool,
}

impl Default for ContextOpts {
    fn default() -> Self {
        ContextOpts {
            terms: true,
            examples: true,
            neighbors: true,
            related: false,
        }
    }
}

impl ContextOpts {
    fn tag(self) -> String {
        let base = format!(
            "t{}e{}n{}",
            self.terms as u8, self.examples as u8, self.neighbors as u8
        );
        if self.related {
            format!("{base}r1")
        } else {
            base
        }
    }
}

/// 把一条同实体关联词条压缩为单行只读参考摘要（截断长度，避免撑大 Prompt）。
pub fn format_related_snippet(label: &str, source: &str, translation: Option<&str>) -> String {
    let clean = |s: &str, limit: usize| -> String {
        let flat = s
            .replace("\r\n", " ")
            .replace('\n', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut out: String = flat.chars().take(limit).collect();
        if flat.chars().count() > limit {
            out.push('…');
        }
        out
    };
    let src = clean(source, 160);
    match translation.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("[{label}] {src} → {}", clean(t, 80)),
        None => format!("[{label}] {src}"),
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
            dedup_source: true,
            cancel: None,
            extra_protect: Vec::new(),
            pre_replace: Vec::new(),
            post_replace: Vec::new(),
            only_doubt: false,
            on_progress: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub considered: usize,
    pub chars: u64,
    pub glossary_filled: usize,
    pub tm_filled: usize,
    pub mt_filled: usize,
    pub llm_filled: usize,
    /// 写入了，但没通过术语检查，已标「有疑问」。
    pub doubtful: usize,
    pub cache_hits: usize,
    /// 因模型安全策略拒答而被隔离的条目数。
    pub refused: usize,
    /// 是否被用户中途取消。
    pub cancelled: bool,
    /// 每个引擎本次实际发送的字符数。
    pub sent: BTreeMap<String, u64>,
    /// 大模型本次实际消耗的输入 / 输出 Token 数。
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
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
    /// 同实体关联条目（截断后的只读摘要）。
    related: Vec<String>,
}

/// 一条候选：来源引擎、`⟦n⟧` 风格的遮罩译文、还原后的译文、术语问题与译后自检异常。
#[derive(Clone)]
struct Candidate {
    engine: String,
    bracketed: String,
    text: String,
    violations: Vec<Violation>,
    sanity_issue: Option<String>,
}

impl Candidate {
    fn is_clean(&self) -> bool {
        self.violations.is_empty() && self.sanity_issue.is_none()
    }
}

/// 净化送给大模型的 `key` 提示：剥离 `.mod` 文件名与数字 ID，避免低端模型误把文件名当原文翻译。
pub fn sanitize_key_for_llm(game_id: &str, raw_key: &str) -> String {
    if game_id.eq_ignore_ascii_case("kenshi") {
        return unilang_games::kenshi::sanitize_key_hint(raw_key);
    }
    raw_key.trim().to_owned()
}

fn is_cjk(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

fn has_severe_repetition(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 8 {
        return false;
    }
    let mut run = 1usize;
    for w in chars.windows(2) {
        if w[0] == w[1]
            && !matches!(
                w[0],
                '.' | '-'
                    | '='
                    | '*'
                    | '_'
                    | ' '
                    | '…'
                    | '—'
                    | '~'
                    | '!'
                    | '?'
                    | '！'
                    | '？'
                    | '。'
            )
        {
            run += 1;
            if run >= 8 {
                return true;
            }
        } else {
            run = 1;
        }
    }
    for pat_len in 2..=6 {
        if chars.len() < pat_len * 5 {
            continue;
        }
        let mut i = 0;
        while i + pat_len * 5 <= chars.len() {
            let pat = &chars[i..i + pat_len];
            if pat
                .iter()
                .all(|c| c.is_whitespace() || c.is_ascii_punctuation())
            {
                i += 1;
                continue;
            }
            let mut reps = 1usize;
            while i + (reps + 1) * pat_len <= chars.len()
                && &chars[i + reps * pat_len..i + (reps + 1) * pat_len] == pat
            {
                reps += 1;
                if reps >= 5 {
                    return true;
                }
            }
            i += 1;
        }
    }
    false
}

/// 面向机翻与轻量/低端大模型的低误报译后自检：拦截元数据泄露、漏翻照抄、长度暴涨/截断、复读退化。
pub fn sanity_check(
    source: &str,
    target: &str,
    source_lang: &str,
    target_lang: &str,
    mod_name: &str,
) -> Option<String> {
    let src = source.trim();
    let tgt = target.trim();
    if src.is_empty() || tgt.is_empty() {
        return None;
    }
    let src_low = src.to_ascii_lowercase();
    let tgt_low = tgt.to_ascii_lowercase();

    // 1. 元数据泄露：译文冒出 `.mod` 文件名，或原文未含 mod 名但译文原样输出了 mod 名。
    if tgt_low.contains(".mod") && !src_low.contains(".mod") {
        return Some("译文误包含了 .mod 文件名，请只翻译 source 原文".into());
    }
    let mod_trim = mod_name.trim();
    if mod_trim.chars().count() >= 4
        && tgt.eq_ignore_ascii_case(mod_trim)
        && !src_low.contains(&mod_trim.to_ascii_lowercase())
    {
        return Some("译文误输出了 Mod 名称，请只翻译 source 原文".into());
    }

    let is_zh = target_lang.to_ascii_lowercase().starts_with("zh");
    let cjk_count = tgt.chars().filter(|&c| is_cjk(c)).count();

    // 2. 疑似漏翻 / 原文照抄（目标为中文且原文含多个普通英文单词）
    if is_zh && source_lang != target_lang && cjk_count == 0 && tgt.eq_ignore_ascii_case(src) {
        let normal_en_words = src
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| w.len() >= 2 && !w.chars().all(|c| c.is_ascii_uppercase()))
            .count();
        let ascii_letters = src.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if normal_en_words >= 2 && ascii_letters >= 6 {
            return Some("译文与英文原文完全一致（疑似漏翻），请翻译成中文".into());
        }
    }

    // 3. 长度异常比：极短词条发散成长段说明，或长句被截断
    if is_zh {
        let src_words = src.split_whitespace().count();
        let src_chars = src.chars().count();
        let tgt_chars = tgt.chars().count();
        if src_words <= 3 && src_chars <= 25 && cjk_count > 60 {
            return Some("极短原文译出了过长内容（疑似发散或混入说明），请简洁直译 source".into());
        }
        if src_chars >= 60 && tgt_chars < 3 {
            return Some("长句译文过短（疑似截断），请完整翻译 source".into());
        }
    }

    // 4. 严重复读 / 模型退化
    if has_severe_repetition(tgt) {
        return Some("译文出现严重重复或退化，请重新自然翻译".into());
    }

    None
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
    game_brief: Option<&'a str>,
    mod_name: &'a str,
    mod_brief: Option<&'a str>,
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
    // 批次内按缓存键去重：相同原文只发一次给机翻，拿到结果后回填同组所有下标。
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut key_to_group: HashMap<&str, usize> = HashMap::new();
    for j in (0..todo.len()).filter(|&j| raw[j].is_none()) {
        if let Some(&g) = key_to_group.get(keys[j].as_str()) {
            groups[g].1.push(j);
        } else {
            key_to_group.insert(keys[j].as_str(), groups.len());
            groups.push((j, vec![j]));
        }
    }
    let need: u64 = groups
        .iter()
        .map(|(rep_j, _)| masked[*rep_j].text.chars().count() as u64)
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
        for chunk in groups.chunks(e.engine.max_batch().max(1)) {
            let batch = Batch {
                texts: chunk
                    .iter()
                    .map(|(rep_j, _)| masked[*rep_j].text.clone())
                    .collect(),
                source_lang: cx.sl.clone(),
                target_lang: cx.tl.clone(),
            };
            match translate_with_retry(e.engine.as_ref(), &batch, 3).await {
                Ok(out) => {
                    let chars = batch.chars();
                    cx.store.add_usage(id, cx.month, chars)?;
                    *rep.sent.entry(id.into()).or_insert(0) += chars;
                    for ((rep_j, members), t) in chunk.iter().zip(out) {
                        cx.store.cache_put(&keys[*rep_j], id, &t)?;
                        for &j in members {
                            raw[j] = Some(t.clone());
                        }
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
                let sanity_issue =
                    sanity_check(&items[i].source, &text, &cx.sl, &cx.tl, cx.mod_name);
                cands[i] = Some(Candidate {
                    engine: id.into(),
                    bracketed: to_brackets(r, style),
                    text,
                    violations,
                    sanity_issue,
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
        game_brief: cx.game_brief.map(str::to_owned),
        mod_name: Some(cx.mod_name.into()),
        mod_brief: cx.mod_brief.map(str::to_owned),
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
            if let Some(best) = tm::lookup(cx.store, q, 75, 1)?.into_iter().next() {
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
) -> Result<(HashMap<String, String>, unilang_mt::llm::TokenUsage), EngineError> {
    let mut delay = std::time::Duration::from_millis(800);
    let mut attempt = 1;
    loop {
        match e.refine_with_usage(items, &cx.sl, &cx.tl, ctx).await {
            Err(err) if err.retryable() && attempt < 3 => {
                tokio::time::sleep(delay).await;
                delay *= 2;
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// 动态对半拆批的大模型调用：遇到 JSON 截断/解析失败、模型漏条或安全拒答时，自动二分拆批（如 25 → 12 → 6 → 单条兜底），
/// 隔离问题句且避免整批反复失败烧 Token；鉴权/额度/网络错误则立刻上抛。
async fn refine_adaptive(
    e: &OpenAiCompat,
    items: &[Item],
    cx: &Ctx<'_>,
    ctx: &Context,
    min_interval_ms: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> Result<
    (
        HashMap<String, String>,
        HashMap<String, String>,
        unilang_mt::llm::TokenUsage,
    ),
    EngineError,
> {
    let mut merged: HashMap<String, String> = HashMap::new();
    let mut refused: HashMap<String, String> = HashMap::new();
    let mut total_usage = unilang_mt::llm::TokenUsage::default();
    let mut queue: Vec<Vec<Item>> = vec![items.to_vec()];
    let mut last_bad: Option<EngineError> = None;
    let mut calls = 0usize;

    while let Some(batch) = queue.pop() {
        if batch.is_empty() {
            continue;
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if calls > 0
            && let Some(ms) = min_interval_ms.filter(|&m| m > 0)
        {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        calls += 1;
        match refine_with_retry(e, &batch, cx, ctx).await {
            Ok((m, u)) => {
                total_usage.add(u);
                let got_any = !m.is_empty();
                for (k, v) in m {
                    merged.insert(k, v);
                }
                let missing: Vec<Item> = batch
                    .iter()
                    .filter(|it| !merged.contains_key(&it.id))
                    .cloned()
                    .collect();
                if !missing.is_empty() && batch.len() > 1 {
                    if !got_any || missing.len() == batch.len() {
                        let mid = batch.len() / 2;
                        queue.push(batch[mid..].to_vec());
                        queue.push(batch[..mid].to_vec());
                    } else if missing.len() == 1 {
                        queue.push(missing);
                    } else {
                        let mid = missing.len() / 2;
                        queue.push(missing[mid..].to_vec());
                        queue.push(missing[..mid].to_vec());
                    }
                }
            }
            Err(EngineError::Refused(msg)) => {
                if batch.len() > 1 {
                    let mid = batch.len() / 2;
                    queue.push(batch[mid..].to_vec());
                    queue.push(batch[..mid].to_vec());
                } else {
                    refused.insert(batch[0].id.clone(), msg);
                }
            }
            Err(err @ EngineError::BadResponse(_)) => {
                if batch.len() > 1 {
                    let mid = batch.len() / 2;
                    queue.push(batch[mid..].to_vec());
                    queue.push(batch[..mid].to_vec());
                } else {
                    last_bad = Some(err);
                }
            }
            Err(err) => return Err(err),
        }
    }

    if merged.is_empty()
        && refused.is_empty()
        && let Some(err) = last_bad
    {
        return Err(err);
    }
    Ok((merged, refused, total_usage))
}
async fn run_llm(
    l: &LlmEngine,
    items: &[Pending],
    mt: &[Option<Candidate>],
    cx: &Ctx<'_>,
    opts: &Options,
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

    let batch_size = l
        .config
        .max_batch
        .map(|n| n.clamp(1, 50))
        .unwrap_or_else(|| l.engine.max_batch().max(1));

    for round in 0..2 {
        if opts
            .cancel
            .as_deref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            break;
        }
        let mut retry = Vec::new();
        for chunk in todo.chunks(batch_size) {
            if opts
                .cancel
                .as_deref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                break;
            }
            // (下标, 请求, 缓存键)
            let reqs: Vec<(usize, Item, String)> = chunk
                .iter()
                .map(|&i| {
                    let clean_key = sanitize_key_for_llm(cx.game, &items[i].key);
                    let item = Item {
                        id: i.to_string(),
                        source: masked[i].text.clone(),
                        candidates: mt[i].iter().map(|c| c.bracketed.clone()).collect(),
                        problem: problems.get(&i).cloned(),
                        key: (!clean_key.is_empty()).then_some(clean_key.clone()),
                        nearby: if cx.context.neighbors {
                            items[i].nearby.clone()
                        } else {
                            Vec::new()
                        },
                        related: if cx.context.related {
                            items[i].related.clone()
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
                        cx.game_brief.unwrap_or(""),
                        cx.mod_brief.unwrap_or(""),
                        &clean_key,
                        &item.source,
                        &item.candidates.join("\u{1e}"),
                        item.problem.as_deref().unwrap_or(""),
                        &item.nearby.join("\u{1e}"),
                        &item.related.join("\u{1e}"),
                    ]);
                    (i, item, key)
                })
                .collect();
            let mut got: HashMap<usize, String> = HashMap::new();
            let mut refused_here: HashMap<usize, String> = HashMap::new();
            let mut ask: Vec<Item> = Vec::new();
            // 批次内按缓存键去重（可由 opts.dedup_source 开关控制）。
            let mut ask_groups: HashMap<String, (usize, String, Vec<usize>)> = HashMap::new();
            for (i, item, key) in &reqs {
                match cx.store.cache_get(key)? {
                    Some(t) if opts.dedup_source => {
                        rep.cache_hits += 1;
                        got.insert(*i, t);
                    }
                    _ => {
                        let gkey = if opts.dedup_source {
                            key.clone()
                        } else {
                            format!("{i}:{key}")
                        };
                        if let Some((_, _, members)) = ask_groups.get_mut(&gkey) {
                            members.push(*i);
                        } else {
                            ask_groups.insert(gkey, (*i, key.clone(), vec![*i]));
                            ask.push(item.clone());
                        }
                    }
                }
            }
            if !ask.is_empty() {
                match refine_adaptive(
                    &l.engine,
                    &ask,
                    cx,
                    &ctx,
                    l.config.min_interval_ms,
                    opts.cancel.as_deref(),
                )
                .await
                {
                    Ok((m, ref_map, tok)) => {
                        let chars: u64 = ask.iter().map(|r| r.source.chars().count() as u64).sum();
                        cx.store.add_usage(id, cx.month, chars)?;
                        cx.store
                            .add_tokens(id, cx.month, tok.prompt, tok.completion)?;
                        rep.prompt_tokens += tok.prompt;
                        rep.completion_tokens += tok.completion;
                        *rep.sent.entry(id.into()).or_insert(0) += chars;
                        for (rep_i, cache_k, members) in ask_groups.values() {
                            if let Some(t) = m.get(&rep_i.to_string()) {
                                cx.store.cache_put(cache_k, id, t)?;
                                for &idx in members {
                                    got.insert(idx, t.clone());
                                }
                            } else if let Some(why) = ref_map.get(&rep_i.to_string()) {
                                for &idx in members {
                                    refused_here.insert(idx, why.clone());
                                }
                            }
                        }
                    }
                    Err(err) => {
                        stop(err, id, cx, down, rep)?;
                        return Ok(out);
                    }
                }
            }
            let mut chunk_unmasked: Vec<(usize, String)> = Vec::new();
            for &i in chunk {
                if let Some(why) = refused_here.get(&i) {
                    rep.refused += 1;
                    rep.failed
                        .push((items[i].key.clone(), format!("模型安全拒答：{why}")));
                    continue;
                }
                let Some(t) = got.get(&i) else {
                    problems.insert(i, "上一次漏掉了这一条".into());
                    retry.push(i);
                    continue;
                };
                match Masker::unmask(t, &masked[i], MaskStyle::Brackets) {
                    Ok(text) => {
                        let violations =
                            unilang_termbase::check(cx.matcher, &items[i].source, &text);
                        let sanity_issue =
                            sanity_check(&items[i].source, &text, &cx.sl, &cx.tl, cx.mod_name);
                        chunk_unmasked.push((i, text.clone()));
                        let mut reasons: Vec<String> = Vec::new();
                        if !violations.is_empty() {
                            reasons.push(describe(&violations));
                        }
                        if let Some(ref s) = sanity_issue {
                            reasons.push(s.clone());
                        }
                        if !reasons.is_empty() {
                            problems.insert(i, reasons.join("；"));
                            retry.push(i);
                        }
                        let better = out.get(&i).is_none_or(|old| !old.is_clean());
                        if better {
                            out.insert(
                                i,
                                Candidate {
                                    engine: id.into(),
                                    bracketed: t.clone(),
                                    text,
                                    violations,
                                    sanity_issue,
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
            // 批内串行/复读拦截：同批 ≥3 条不同原文返回了完全相同的译文，触发定向重试。
            let mut by_text: HashMap<&str, Vec<usize>> = HashMap::new();
            for (idx, txt) in &chunk_unmasked {
                let tr = txt.trim();
                if !tr.is_empty() {
                    by_text.entry(tr).or_default().push(*idx);
                }
            }
            for group in by_text.values() {
                if group.len() < 3 {
                    continue;
                }
                let distinct_sources: HashSet<&str> =
                    group.iter().map(|&idx| items[idx].source.trim()).collect();
                if distinct_sources.len() >= 3 {
                    let msg = "同批多条不同原文返回了完全相同的译文（疑似串行），请严格按各自 source 独立翻译";
                    for &idx in group {
                        if let Some(c) = out.get_mut(&idx)
                            && c.sanity_issue.is_none()
                        {
                            c.sanity_issue = Some(msg.into());
                        }
                        if !retry.contains(&idx) {
                            problems.insert(idx, msg.into());
                            retry.push(idx);
                        }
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
    let ok = |x: &Option<(Candidate, Origin)>| x.as_ref().is_some_and(|(c, _)| c.is_clean());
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
    let game_brief = store
        .game_brief(&m.game_id)?
        .or_else(|| profile.llm_brief.clone());
    let mod_brief = store.mod_brief(mod_id)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("启动异步运行时")?;
    let mut patterns = profile.placeholders.clone();
    patterns.extend(opts.extra_protect.iter().cloned());
    let masker = Masker::new(patterns);
    let pre_compiled = compile_replace_rules(&opts.pre_replace);
    let post_compiled = compile_replace_rules(&opts.post_replace);
    let month = utc_month_now();
    let mut rep = Report::default();
    let mut down = Down::new();
    let mut budget = opts.limit.unwrap_or(usize::MAX);

    struct EntityPeer {
        unit_id: i64,
        role: unilang_games::EntityRole,
        label: &'static str,
        source: String,
        translation: Option<String>,
    }
    let resources = store.resources(mod_id)?;
    // 仅在显式开启「同实体描述」时，按游戏适配器声明的实体规则建立同 Mod 索引（支持跨文件配对）。
    let mut entity_index: HashMap<String, Vec<EntityPeer>> = HashMap::new();
    if opts.context.related {
        for r in &resources {
            for u in store.units_with_translation(r.id, &r.target_lang)? {
                if u.source.trim().is_empty() {
                    continue;
                }
                if let Some(er) = unilang_games::entity_ref(&m.game_id, &u.key) {
                    let tr_text = u.tr.and_then(|t| t.text);
                    entity_index
                        .entry(er.entity_id)
                        .or_default()
                        .push(EntityPeer {
                            unit_id: u.unit_id,
                            role: er.role,
                            label: er.label,
                            source: u.source,
                            translation: tr_text,
                        });
                }
            }
        }
    }

    for r in resources {
        if budget == 0 {
            break;
        }
        if opts
            .cancel
            .as_deref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            rep.cancelled = true;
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
                let open = if opts.only_doubt {
                    status.doubt
                        && matches!(status.state, State::Draft | State::Translated)
                        && !status.locked
                } else {
                    matches!(status.state, State::Untranslated | State::NeedsReview)
                        && !status.locked
                };
                let picked = opts.only.as_ref().is_none_or(|o| o.contains(&u.unit_id));
                (open && picked && !u.source.trim().is_empty()).then(|| {
                    let related = if opts.context.related {
                        unilang_games::entity_ref(&m.game_id, &u.key)
                            .and_then(|me| {
                                let peers = entity_index.get(&me.entity_id)?;
                                let mut picked_peers: Vec<_> =
                                    peers.iter().filter(|p| p.unit_id != u.unit_id).collect();
                                // 翻名称优先看描述；翻描述优先看名称；附属字段先看名称再看描述。
                                picked_peers.sort_by_key(|p| {
                                    use unilang_games::EntityRole::*;
                                    match (me.role, p.role) {
                                        (Name, Description) => 0,
                                        (Name, Detail) => 1,
                                        (Description, Name) => 0,
                                        (Description, Detail) => 1,
                                        (Detail, Name) => 0,
                                        (Detail, Description) => 1,
                                        _ => 2,
                                    }
                                });
                                let cap = if me.role == unilang_games::EntityRole::Description {
                                    1
                                } else {
                                    2
                                };
                                Some(
                                    picked_peers
                                        .into_iter()
                                        .take(cap)
                                        .map(|p| {
                                            format_related_snippet(
                                                p.label,
                                                &p.source,
                                                p.translation.as_deref(),
                                            )
                                        })
                                        .collect::<Vec<_>>(),
                                )
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    Pending {
                        unit_id: u.unit_id,
                        key: u.key.clone(),
                        source: apply_compiled_rules(&u.source, &pre_compiled),
                        status,
                        old,
                        nearby: i
                            .checked_sub(1)
                            .and_then(brief)
                            .into_iter()
                            .chain(brief(i + 1))
                            .collect(),
                        related,
                    }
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

        let total_for_res = pending.len();
        let mut done_for_res = 0usize;
        let emit_progress = |done: usize, total: usize, detail: String| {
            if let Some(hook) = &opts.on_progress {
                (hook.0)(done, total, detail);
            }
        };
        emit_progress(0, total_for_res, format!("准备翻译 {total_for_res} 条…"));

        // 第 3.5 层：已批准术语表整条精确直出短路（与 `v1_units_translate` 共用同一套规则与 `Matcher::exact`）。
        let mut glossary_hits: Vec<(Pending, String)> = Vec::new();
        let mut remaining: Vec<Pending> = Vec::with_capacity(pending.len());
        for p in pending {
            let has_ph = !masker.mask(&p.source, MaskStyle::Brackets).spans.is_empty();
            if unilang_termbase::eligible_for_glossary_exact(&p.source, Some(&p.key), has_ph)
                && let Some(term) = matcher.exact(&p.source)
            {
                glossary_hits.push((p, term.target.clone()));
            } else {
                remaining.push(p);
            }
        }
        if !glossary_hits.is_empty() {
            store.with_tx(|s| -> Result<()> {
                for (p, tgt) in &glossary_hits {
                    let replaced = apply_compiled_rules(tgt, &post_compiled);
                    let final_text = if replaced.trim().is_empty() {
                        tgt.clone()
                    } else {
                        replaced
                    };
                    s.put_translation(
                        p.unit_id,
                        &r.target_lang,
                        Some(&final_text),
                        Status {
                            state: State::Translated,
                            locked: false,
                            doubt: false,
                            has_text: true,
                        },
                        Some(Origin::Glossary),
                    )?;
                    s.log_event(EventRec {
                        unit_id: Some(p.unit_id),
                        lang: Some(&r.target_lang),
                        kind: "glossary_fill",
                        actor: "glossary",
                        old_text: p.old.as_deref(),
                        new_text: Some(&final_text),
                    })?;
                    rep.glossary_filled += 1;
                }
                Ok(())
            })?;
            done_for_res += glossary_hits.len();
            emit_progress(
                done_for_res,
                total_for_res,
                format!(
                    "术语直填 {} 条，剩余 {} 条…",
                    glossary_hits.len(),
                    remaining.len()
                ),
            );
        }
        // 第 3.6 层：翻译记忆 ≥100% 精确命中自动复用（零配置省额度防幻觉；仅普通批量翻译生效，重翻疑难条时不拦截）。
        if !opts.only_doubt && !remaining.is_empty() {
            let mut tm_hits: Vec<(Pending, String)> = Vec::new();
            let mut after_tm: Vec<Pending> = Vec::with_capacity(remaining.len());
            for p in remaining {
                let q = Query {
                    source: &p.source,
                    source_lang: &r.source_lang,
                    target_lang: &r.target_lang,
                    game_id: &m.game_id,
                    key: Some(&p.key),
                };
                let matched = tm::lookup(store, q, 100, 1)?
                    .into_iter()
                    .next()
                    .filter(|b| {
                        b.score >= 100
                            && !b.hit.target.trim().is_empty()
                            && unilang_termbase::check(&matcher, &p.source, &b.hit.target)
                                .is_empty()
                            && sanity_check(
                                &p.source,
                                &b.hit.target,
                                &r.source_lang,
                                &r.target_lang,
                                &m.name,
                            )
                            .is_none()
                    });
                if let Some(best) = matched {
                    tm_hits.push((p, best.hit.target));
                } else {
                    after_tm.push(p);
                }
            }
            if !tm_hits.is_empty() {
                store.with_tx(|s| -> Result<()> {
                    for (p, tgt) in &tm_hits {
                        let replaced = apply_compiled_rules(tgt, &post_compiled);
                        let final_text = if replaced.trim().is_empty() {
                            tgt.clone()
                        } else {
                            replaced
                        };
                        let next = p.status.apply(Event::MachineFill)?;
                        s.put_translation(
                            p.unit_id,
                            &r.target_lang,
                            Some(&final_text),
                            next,
                            Some(Origin::Tm),
                        )?;
                        s.log_event(EventRec {
                            unit_id: Some(p.unit_id),
                            lang: Some(&r.target_lang),
                            kind: "tm_fill",
                            actor: "tm",
                            old_text: p.old.as_deref(),
                            new_text: Some(&final_text),
                        })?;
                        rep.tm_filled += 1;
                    }
                    Ok(())
                })?;
                done_for_res += tm_hits.len();
                emit_progress(
                    done_for_res,
                    total_for_res,
                    format!(
                        "记忆库复用 {} 条，剩余 {} 条…",
                        tm_hits.len(),
                        after_tm.len()
                    ),
                );
            }
            remaining = after_tm;
        }
        if remaining.is_empty() {
            continue;
        }

        for chunk in remaining.chunks(opts.batch.max(1)) {
            if opts
                .cancel
                .as_deref()
                .is_some_and(|c| c.load(Ordering::Relaxed))
            {
                rep.cancelled = true;
                break;
            }
            let (picks, failed_keys) = {
                let cx = Ctx {
                    store,
                    month: &month,
                    sl: canonical(&r.source_lang),
                    tl: canonical(&r.target_lang),
                    game: &m.game_id,
                    game_brief: game_brief.as_deref(),
                    mod_name: &m.name,
                    mod_brief: mod_brief.as_deref(),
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
                    let rest: Vec<usize> = (0..chunk.len())
                        .filter(|i| !refined.contains_key(i))
                        .collect();
                    if rest.is_empty() {
                        break;
                    }
                    let sub: Vec<Pending> = rest.iter().map(|&i| chunk[i].clone()).collect();
                    let sub_mt: Vec<Option<Candidate>> =
                        rest.iter().map(|&i| cands[i].clone()).collect();
                    let got =
                        rt.block_on(run_llm(l, &sub, &sub_mt, &cx, opts, &mut down, &mut rep))?;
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
                    let mut next = if opts.only_doubt
                        && p.status.state == State::Translated
                        && !p.status.locked
                    {
                        Status {
                            state: State::Translated,
                            locked: false,
                            doubt: false,
                            has_text: true,
                        }
                    } else {
                        let mut st = p.status.apply(Event::MachineFill)?;
                        if opts.only_doubt {
                            st.doubt = false;
                        }
                        st
                    };
                    if !c.is_clean() {
                        next = next.apply(Event::MarkDoubt)?;
                        rep.doubtful += 1;
                    }
                    let replaced = apply_compiled_rules(&c.text, &post_compiled);
                    let final_text = if replaced.trim().is_empty() {
                        c.text.clone()
                    } else {
                        replaced
                    };
                    s.put_translation(
                        p.unit_id,
                        &r.target_lang,
                        Some(&final_text),
                        next,
                        Some(*origin),
                    )?;
                    if opts.only_doubt && c.is_clean() {
                        let nh = unilang_tm::norm_hash(&p.source);
                        let norm = unilang_tm::normalize(&p.source);
                        let _ = s.tm_purge_lower_conflicts(
                            &nh,
                            &r.source_lang,
                            &r.target_lang,
                            &m.game_id,
                            &final_text,
                        );
                        let _ = s.tm_upsert(&unilang_store::TmNew {
                            source_lang: &r.source_lang,
                            target_lang: &r.target_lang,
                            source: &p.source,
                            norm: &norm,
                            norm_hash: &nh,
                            target: &final_text,
                            game_id: &m.game_id,
                            mod_name: Some(&m.name),
                            key: Some(&p.key),
                            quality: "translated",
                            origin: "retranslate-doubt",
                        });
                    }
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
                        new_text: Some(&final_text),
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
            done_for_res += chunk.len();
            emit_progress(
                done_for_res,
                total_for_res,
                format!(
                    "已处理 {done_for_res}/{total_for_res} 条（机翻 {}，大模型 {}，有疑问 {}）",
                    rep.mt_filled, rep.llm_filled, rep.doubtful
                ),
            );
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
