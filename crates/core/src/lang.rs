//! 语言标签归一化。
//!
//! 各游戏的语言写法不同（Minecraft `zh_cn`、Barotrauma 文件里的 `Simplified Chinese`、
//! 应用里的 `zh`）。TM 与术语库跨游戏共享，必须用同一种写法：这里统一成 BCP 47 风格。

/// 把常见写法归一成规范标签。未知写法：小写、`_` 换成 `-`。
pub fn canonical(tag: &str) -> String {
    let t = tag.trim().to_ascii_lowercase().replace('_', "-");
    let mapped = match t.as_str() {
        "zh" | "zh-cn" | "zh-hans" | "zh-hans-cn" | "zh-sg" | "simplified chinese" | "schinese" => {
            "zh-Hans"
        }
        "zh-tw" | "zh-hk" | "zh-hant" | "zh-hant-tw" | "traditional chinese" | "tchinese" => {
            "zh-Hant"
        }
        "en" | "en-us" | "en-gb" | "english" => "en",
        "ja" | "ja-jp" | "japanese" => "ja",
        "ko" | "ko-kr" | "koreana" | "korean" => "ko",
        "ru" | "ru-ru" | "russian" => "ru",
        "es" | "es-es" | "es-mx" | "es-419" | "spanish" | "latam" => "es",
        "fr" | "fr-fr" | "french" => "fr",
        "de" | "de-de" | "german" => "de",
        "pt-br" | "brazilian" | "portuguese-brazil" => "pt-BR",
        "pt" | "pt-pt" | "portuguese" => "pt",
        "pl" | "pl-pl" | "polish" => "pl",
        "tr" | "tr-tr" | "turkish" => "tr",
        "it" | "it-it" | "italian" => "it",
        "uk" | "uk-ua" | "ukrainian" => "uk",
        _ => return t,
    };
    mapped.to_owned()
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
}
