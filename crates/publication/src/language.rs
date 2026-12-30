use super::TextLanguage;
use unicode_normalization::UnicodeNormalization;

impl TextLanguage {
    pub fn from_bcp47(tag: &str) -> Self {
        use TextLanguage::*;
        let tag = tag
            .trim()
            .split(['.', '@'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut parts = tag.split(['-', '_']);
        let base = parts.next().unwrap_or_default();
        let mut region = "";
        let mut script = "";
        for part in parts {
            match part.len() {
                1 => break, // BCP 47 extensions and private use
                2 if region.is_empty() => region = part,
                4 if script.is_empty() => script = part,
                _ => (),
            }
        }
        match base {
            "" | "und" | "zxx" | "mul" => Unspecified,
            "zh" | "chi" | "zho" | "cmn" => match (script, region) {
                ("hant", _) | ("", "tw" | "hk" | "mo") => TraditionalChinese,
                ("hans", _) | ("", "cn" | "sg") => SimplifiedChinese,
                _ => Chinese,
            },
            "en" | "eng" => match region {
                "us" => EnglishUs,
                "gb" | "uk" => EnglishGb,
                "" => English,
                _ => Other,
            },
            "de" | "deu" | "ger" => German,
            "es" | "spa" => Spanish,
            "ja" | "jpn" => Japanese,
            "fr" | "fra" | "fre" => French,
            "ru" | "rus" => Russian,
            "pt" | "por" => match region {
                "br" => PortugueseBrazil,
                "pt" => PortuguesePortugal,
                _ => Portuguese,
            },
            _ => Other,
        }
    }

    pub const fn tag(self) -> Option<&'static str> {
        use TextLanguage::*;
        Some(match self {
            English => "en",
            EnglishUs => "en-US",
            EnglishGb => "en-GB",
            Spanish => "es",
            Portuguese => "pt",
            PortugueseBrazil => "pt-BR",
            PortuguesePortugal => "pt-PT",
            German => "de",
            French => "fr",
            Russian => "ru",
            Japanese => "ja",
            Chinese => "zh",
            TraditionalChinese => "zh-Hant",
            SimplifiedChinese => "zh-Hans",
            Unspecified | Other => return None,
        })
    }
}

/// Match canonically equivalent words without removing accents or altering source text.
pub fn fold_for_match(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfc()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .replace('ß', "ss")
}

/// UTF-8 start and end offsets for each byte of the folded text. A hit inside
/// an expansion or combining sequence must select the complete original cluster.
pub fn fold_with_offsets(text: &str) -> (String, Vec<(usize, usize)>) {
    use unicode_normalization::char::is_combining_mark;
    let mut result = String::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len());
    let mut it = text.char_indices().peekable();
    while let Some((start, ch)) = it.next() {
        let simple =
            !matches!(ch, 'ß' | 'ẞ') && !it.peek().is_some_and(|(_, c)| is_combining_mark(*c));
        if simple {
            result.extend(ch.to_lowercase());
            offsets.resize(result.len(), (start, start + ch.len_utf8()));
            continue;
        }
        while it.peek().is_some_and(|(_, c)| is_combining_mark(*c)) {
            it.next();
        }
        let end = it.peek().map_or(text.len(), |(i, _)| *i);
        result.push_str(&fold_for_match(&text[start..end]));
        offsets.resize(result.len(), (start, end));
    }
    (result, offsets)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_tags_and_offsets() {
        assert_eq!(
            TextLanguage::from_bcp47("zh_Hant_CN.UTF-8").tag(),
            Some("zh-Hant")
        );
        assert_eq!(
            TextLanguage::from_bcp47("zh-Hans-HK").tag(),
            Some("zh-Hans")
        );
        assert_eq!(TextLanguage::from_bcp47("por_PT").tag(), Some("pt-PT"));
        let s = "A Straße cafe\u{301}";
        let (t, map) = fold_with_offsets(s);
        assert_eq!(t, "a strasse café");
        assert_eq!(&s[map[6].0..map[7].1], "ß");
        assert_eq!(&s[map[10].0..map.last().unwrap().1], "cafe\u{301}");
    }
}
