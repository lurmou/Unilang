//! 游戏本体官译：中英文按 key 配对，收进翻译记忆；物品、天赋、病症等名称收进术语库。
//!
//! 只读游戏文件。重复执行只补新增的，不覆盖人工改过的术语。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use unilang_core::lang::canonical;
use unilang_formats::FormatKind;
use unilang_games::Game;
use unilang_store::{Store, TmNew};
use unilang_termbase::Term;
use unilang_tm::{norm_hash, normalize};

/// 名称类 key 的前缀：这些条目的英文是专有名词，适合进术语库。
const NAME_PREFIXES: &[&str] = &[
    "entityname.",
    "talentname.",
    "afflictionname.",
    "jobname.",
    "skillname.",
    "charactername.",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VanillaReport {
    pub pairs: usize,
    pub tm_added: usize,
    pub terms_added: usize,
}

fn load(root: &Path, rels: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for rel in rels {
        let p = rel.split('/').fold(root.to_path_buf(), |a, s| a.join(s));
        let Ok(text) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(parsed) = unilang_formats::parse(FormatKind::XmlKeyed, &text) else {
            continue;
        };
        for e in parsed.entries {
            if !e.value.trim().is_empty() {
                out.entry(e.key.to_lowercase()).or_insert(e.value);
            }
        }
    }
    out
}

pub fn import_vanilla(
    store: &mut Store,
    game: &dyn Game,
    source_lang: &str,
    target_lang: &str,
) -> Result<VanillaReport> {
    let mods = game.enabled_mods()?;
    let core = mods
        .iter()
        .find(|m| m.core)
        .context("没有找到游戏本体的文本")?;
    let (sl, tl) = (canonical(source_lang), canonical(target_lang));
    let files = |lang: &str| {
        core.texts
            .iter()
            .filter(|t| t.lang == lang)
            .map(|t| t.rel.clone())
            .collect::<Vec<_>>()
    };
    let en = load(&core.root, &files(&sl));
    let zh = load(&core.root, &files(&tl));
    let mut keys: Vec<&String> = en.keys().filter(|k| zh.contains_key(*k)).collect();
    keys.sort();
    let game_id = game.id().to_owned();
    let scope = format!("game:{game_id}");
    store.with_tx(|s| -> Result<VanillaReport> {
        let mut rep = VanillaReport {
            pairs: keys.len(),
            ..Default::default()
        };
        for k in &keys {
            let (src, tgt) = (&en[*k], &zh[*k]);
            if src == tgt {
                continue;
            }
            let norm = normalize(src);
            if s.tm_upsert(&TmNew {
                source_lang: &sl,
                target_lang: &tl,
                source: src,
                norm: &norm,
                norm_hash: &norm_hash(src),
                target: tgt,
                game_id: &game_id,
                mod_name: Some("Vanilla"),
                key: Some(k),
                quality: "final",
                origin: "vanilla",
            })? {
                rep.tm_added += 1;
            }
            let is_name = NAME_PREFIXES.iter().any(|p| k.starts_with(p));
            let short =
                src.split_whitespace().count() <= 4 && !src.contains('[') && !src.contains('‖');
            if is_name && short {
                let mut t = Term::new(src.trim(), tgt.trim());
                t.note = Some(format!("本体官译（{k}）"));
                if s.term_insert_if_absent(&scope, &sl, &tl, &t)? {
                    rep.terms_added += 1;
                }
            }
        }
        Ok(rep)
    })
}
