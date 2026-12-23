//! 语言标签归一化。
//!
//! 各游戏的语言写法不同（Minecraft `zh_cn`、Barotrauma 文件里的 `Simplified Chinese`、
//! 应用里的 `zh`）。TM 与术语库跨游戏共享，必须用同一种写法：这里统一成 BCP 47 风格。

/// 把常见写法归一成规范标签。未知写法：小写、`_` 换成 `-`。
///
/// 已知语言按主子标签归一，不逐个枚举地区：`en-AU` 与 `en-US` 一样是 `en`，
/// 否则同一语言会因地区后缀不同被 TM/术语库拆成两个语言对、互相查不到。
/// 中文按文字系统分简繁：脚本子标签（`Hans`/`Hant`，含旧式 `CHS`/`CHT`）优先于
/// 地区；无脚本时 `TW`/`HK`/`MO` 为繁体、`CN`/`SG`/`MY` 与裸 `zh` 为简体，
/// 其他地区（如 `zh-AU`）不臆测脚本、原样保留。葡萄牙语保留 `pt-BR` 与 `pt` 的区分。
/// 未知语言不剥地区/脚本（如 `sr-Latn` 与 `sr-Cyrl` 是不同文字系统，不能合并）。
pub fn canonical(tag: &str) -> String {
    let t = tag.trim().to_ascii_lowercase().replace('_', "-");
    // 游戏/平台的语言名写法（Steam 的 schinese、Barotrauma 的 Simplified Chinese 等）。
    let named = match t.as_str() {
        "simplified chinese" | "chinese simplified" | "schinese" => Some("zh-Hans"),
        "traditional chinese" | "chinese traditional" | "tchinese" => Some("zh-Hant"),
        "english" => Some("en"),
        "japanese" => Some("ja"),
        "koreana" | "korean" => Some("ko"),
        "russian" => Some("ru"),
        "spanish" | "latam" => Some("es"),
        "french" => Some("fr"),
        "german" => Some("de"),
        "brazilian" | "portuguese-brazil" => Some("pt-BR"),
        "portuguese" => Some("pt"),
        "polish" => Some("pl"),
        "turkish" => Some("tr"),
        "italian" => Some("it"),
        "ukrainian" => Some("uk"),
        _ => None,
    };
    if let Some(mapped) = named {
        return mapped.to_owned();
    }
    let mut subtags = t.split('-');
    let primary = subtags.next().unwrap_or_default();
    let rest: Vec<&str> = subtags.collect();
    match primary {
        "zh" => {
            if rest.iter().any(|s| matches!(*s, "hans" | "chs")) {
                "zh-Hans".to_owned()
            } else if rest.iter().any(|s| matches!(*s, "hant" | "cht")) {
                "zh-Hant".to_owned()
            } else {
                match rest.first().copied() {
                    None | Some("cn" | "sg" | "my") => "zh-Hans".to_owned(),
                    Some("tw" | "hk" | "mo") => "zh-Hant".to_owned(),
                    // 地区推不出脚本（如 zh-AU）：不臆测，保留原标签。
                    _ => t,
                }
            }
        }
        "pt" => {
            if rest.first() == Some(&"br") {
                "pt-BR".to_owned()
            } else {
                "pt".to_owned()
            }
        }
        "en" | "ja" | "ko" | "ru" | "es" | "fr" | "de" | "pl" | "tr" | "it" | "uk" => {
            primary.to_owned()
        }
        _ => t,
    }
}

#[cfg(test)]
mod tests {
    use super::canonical;

    #[test]
    fn normalizes_game_specific_tags() {
        for t in ["zh_cn", "zh-CN", "zh", "zh-Hans", "Simplified Chinese"] {
            assert_eq!(canonical(t), "zh-Hans", "{t}");
        }
        assert_eq!(canonical("en_us"), "en");
        assert_eq!(canonical("zh_tw"), "zh-Hant");
        assert_eq!(canonical("pt_BR"), "pt-BR");
        assert_eq!(canonical("es_ES"), "es");
        assert_eq!(canonical("fr_FR"), "fr");
        assert_eq!(canonical("de_DE"), "de");
        assert_eq!(canonical("pl_PL"), "pl");
        assert_eq!(canonical("tr_TR"), "tr");
    }

    #[test]
    fn regional_variants_share_the_canonical_pair() {
        // 此前只枚举了少数地区，其余写法会把 TM/术语拆成查不到的语言对。
        for (tag, want) in [
            ("zh-MO", "zh-Hant"),
            ("zh-Hant-HK", "zh-Hant"),
            ("zh-Hant-MO", "zh-Hant"),
            ("zh-Hans-SG", "zh-Hans"),
            ("zh-MY", "zh-Hans"),
            ("zh-CHS", "zh-Hans"),
            ("zh-CHT", "zh-Hant"),
            ("Chinese Simplified", "zh-Hans"),
            ("Chinese Traditional", "zh-Hant"),
            ("en-AU", "en"),
            ("en-CA", "en"),
            ("fr-CA", "fr"),
            ("de-AT", "de"),
            ("es-AR", "es"),
            ("pt-AO", "pt"),
        ] {
            assert_eq!(canonical(tag), want, "{tag}");
        }
        // 健康对照：脚本优先于地区、pt-BR 不与 pt 合并、未知语言不剥子标签。
        assert_eq!(canonical("zh-Hans-TW"), "zh-Hans");
        assert_eq!(canonical("zh-Hant-CN"), "zh-Hant");
        assert_eq!(canonical("pt-BR"), "pt-BR");
        assert_eq!(canonical("zh-AU"), "zh-au");
        assert_eq!(canonical("sr-Latn"), "sr-latn");
        assert_eq!(canonical("sv-SE"), "sv-se");
    }
}
