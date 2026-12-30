//! Dictionary-backed language-specific hyphenation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};

use hyphenation::{Hyphenator as _, Language, Load as _, Standard};
use rebook_publication::{HyphenationMode, TextLanguage};

const WORD_CACHE_LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DictionaryLocale {
    Us,
    Gb,
    Es,
    Pt,
    Fr,
    De,
    Ru,
}

#[derive(Clone, Debug)]
pub(crate) struct HyphenationSpan {
    pub range: Range<usize>,
    pub language: TextLanguage,
    pub mode: HyphenationMode,
    pub suppress: bool,
}

type WordKey = (DictionaryLocale, String);

#[derive(Default)]
struct WordCache {
    entries: HashMap<WordKey, Vec<usize>>,
    order: VecDeque<WordKey>,
}

static WORD_CACHE: OnceLock<Mutex<WordCache>> = OnceLock::new();

pub(crate) fn break_opportunities(
    text: &str,
    spans: &[HyphenationSpan],
    publication_languages: &[String],
    blockers: &[usize],
) -> HashSet<usize> {
    if text.is_empty() || spans.is_empty() {
        return HashSet::new();
    }
    let fallback = publication_locale(publication_languages);
    let paragraph_can_use_fallback = fallback.is_some_and(|l| match l {
        DictionaryLocale::Ru => text.chars().any(|c| ('А'..='я').contains(&c)),
        _ => looks_predominantly_latin(text),
    });
    let mut breaks = HashSet::new();
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if !text[cursor..].starts_with(hyphenatable) {
            cursor += char_len_at(text, cursor);
            continue;
        }
        let start = cursor;
        let mut letters = 0;
        let mut authored = Vec::new();
        while cursor < bytes.len() {
            if text[cursor..].starts_with(hyphenatable) {
                letters += 1;
                cursor += char_len_at(text, cursor);
                continue;
            }
            if text[cursor..].starts_with('\u{00ad}') {
                cursor += '\u{00ad}'.len_utf8();
                authored.push(cursor);
                continue;
            }
            break;
        }
        let end = cursor;
        if letters < 5
            || looks_like_identifier_boundary(text, start, end)
            || blockers
                .iter()
                .any(|offset| start < *offset && *offset < end)
        {
            continue;
        }
        let Some((locale, mode)) =
            word_policy(start, end, spans, fallback, paragraph_can_use_fallback)
        else {
            continue;
        };
        if !authored.is_empty() {
            if mode != HyphenationMode::None {
                breaks.extend(authored.into_iter().filter(|offset| {
                    visible_letters(text, start, *offset) >= 2
                        && visible_letters(text, *offset, end) >= 3
                }));
            }
            continue;
        }
        let Some(locale) = locale else { continue };
        if mode != HyphenationMode::Auto {
            continue;
        }
        let word = &text[start..end];
        if !word
            .chars()
            .all(|c| ('Ѐ'..='ӿ').contains(&c) == (locale == DictionaryLocale::Ru))
        {
            continue;
        }
        breaks.extend(
            word_breaks(locale, word)
                .into_iter()
                .filter(|&offset| {
                    word.is_char_boundary(offset)
                        && word[..offset].chars().count() >= 2
                        && word[offset..].chars().count() >= 3
                })
                .map(|offset| start + offset),
        );
    }
    breaks
}

fn word_policy(
    start: usize,
    end: usize,
    spans: &[HyphenationSpan],
    fallback: Option<DictionaryLocale>,
    paragraph_can_use_fallback: bool,
) -> Option<(Option<DictionaryLocale>, HyphenationMode)> {
    let mut covered = start;
    let mut locale = None;
    let mut mode = HyphenationMode::Auto;
    for span in spans
        .iter()
        .filter(|span| span.range.end > start && span.range.start < end)
    {
        if span.range.start > covered || span.suppress {
            return None;
        }
        let span_locale = locale_for_language(span.language, fallback, paragraph_can_use_fallback);
        if locale.is_some_and(|current| current != span_locale) {
            return None;
        }
        locale = Some(span_locale);
        mode = match (mode, span.mode) {
            (_, HyphenationMode::None) => HyphenationMode::None,
            (HyphenationMode::Auto, HyphenationMode::Manual) => HyphenationMode::Manual,
            (current, _) => current,
        };
        covered = covered.max(span.range.end.min(end));
        if covered >= end {
            break;
        }
    }
    (covered >= end).then_some((locale?, mode))
}

fn hyphenatable(c: char) -> bool {
    c.is_alphabetic() && matches!(c, 'A'..='z' | 'À'..='ɏ' | 'Ѐ'..='ӿ' | 'Ḁ'..='ỿ')
}
fn publication_locale(languages: &[String]) -> Option<DictionaryLocale> {
    locale_for_language(TextLanguage::from_bcp47(languages.first()?), None, false)
}

fn locale_for_language(
    language: TextLanguage,
    fallback: Option<DictionaryLocale>,
    paragraph_can_use_fallback: bool,
) -> Option<DictionaryLocale> {
    use DictionaryLocale as L;
    Some(match language {
        TextLanguage::EnglishUs => L::Us,
        TextLanguage::EnglishGb => L::Gb,
        TextLanguage::English if fallback == Some(L::Gb) => L::Gb,
        TextLanguage::English => L::Us,
        TextLanguage::Spanish => L::Es,
        TextLanguage::Portuguese
        | TextLanguage::PortugueseBrazil
        | TextLanguage::PortuguesePortugal => L::Pt,
        TextLanguage::French => L::Fr,
        TextLanguage::German => L::De,
        TextLanguage::Russian => L::Ru,
        TextLanguage::Unspecified if paragraph_can_use_fallback => return fallback,
        _ => return None,
    })
}

fn dictionary(locale: DictionaryLocale) -> Option<&'static Standard> {
    macro_rules! load {
        ($language:ident, $code:literal) => {{
            static SLOT: OnceLock<Option<Standard>> = OnceLock::new();
            SLOT.get_or_init(|| {
                Standard::from_reader(
                    Language::$language,
                    &mut Cursor::new(include_bytes!(concat!(
                        "../../../../assets/hyphenation/",
                        $code,
                        ".standard.bincode"
                    ))),
                )
                .ok()
            })
            .as_ref()
        }};
    }
    match locale {
        DictionaryLocale::Us => load!(EnglishUS, "en-us"),
        DictionaryLocale::Gb => load!(EnglishGB, "en-gb"),
        DictionaryLocale::De => load!(German1996, "de-1996"),
        DictionaryLocale::Es => load!(Spanish, "es"),
        DictionaryLocale::Pt => load!(Portuguese, "pt"),
        DictionaryLocale::Fr => load!(French, "fr"),
        DictionaryLocale::Ru => load!(Russian, "ru"),
    }
}

fn word_breaks(locale: DictionaryLocale, word: &str) -> Vec<usize> {
    // Prevent long identifiers from entering the dictionary or word cache.
    if word.len() > 256 {
        return Vec::new();
    }
    let key = (locale, word.to_lowercase());
    if key.1.len() != word.len() {
        return Vec::new();
    }
    let cache = WORD_CACHE.get_or_init(|| Mutex::new(WordCache::default()));
    if let Ok(mut cache) = cache.lock() {
        if let Some(cached) = cache.entries.get(&key).cloned() {
            if let Some(index) = cache.order.iter().position(|candidate| candidate == &key) {
                cache.order.remove(index);
            }
            cache.order.push_back(key);
            return cached;
        }
        let breaks = dictionary(locale)
            .map(|dictionary| dictionary.hyphenate(word).breaks)
            .unwrap_or_default();
        if cache.entries.len() >= WORD_CACHE_LIMIT
            && let Some(oldest) = cache.order.pop_front()
        {
            cache.entries.remove(&oldest);
        }
        cache.order.push_back(key.clone());
        cache.entries.insert(key, breaks.clone());
        breaks
    } else {
        dictionary(locale)
            .map(|dictionary| dictionary.hyphenate(word).breaks)
            .unwrap_or_default()
    }
}

fn looks_predominantly_latin(text: &str) -> bool {
    let mut latin = 0_u32;
    let mut competing = 0_u32;
    for character in text.chars() {
        let value = character as u32;
        if hyphenatable(character) && !(0x0400..=0x052f).contains(&value) {
            latin += 1;
        } else if matches!(
            value,
            0x0370..=0x052f
                | 0x0590..=0x08ff
                | 0x3040..=0x30ff
                | 0x3400..=0x9fff
                | 0xac00..=0xd7af
        ) {
            competing += 1;
        }
    }
    latin >= 5 && latin * 100 >= (latin + competing * 2) * 70
}

fn looks_like_identifier_boundary(text: &str, start: usize, end: usize) -> bool {
    const IDENTIFIER_PUNCTUATION: &[u8] = b"/@_\\";
    start
        .checked_sub(1)
        .and_then(|index| text.as_bytes().get(index))
        .is_some_and(|byte| IDENTIFIER_PUNCTUATION.contains(byte))
        || text
            .as_bytes()
            .get(end)
            .is_some_and(|byte| IDENTIFIER_PUNCTUATION.contains(byte))
}

fn char_len_at(text: &str, offset: usize) -> usize {
    text[offset..].chars().next().map_or(1, char::len_utf8)
}

fn visible_letters(text: &str, start: usize, end: usize) -> usize {
    text[start..end]
        .chars()
        .filter(|&c| hyphenatable(c))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, language: TextLanguage) -> HyphenationSpan {
        HyphenationSpan {
            range: 0..text.len(),
            language,
            mode: HyphenationMode::Auto,
            suppress: false,
        }
    }

    #[test]
    fn localized_dictionaries_keep_unicode_offsets() {
        for (tag, word) in [
            ("de", "Bücherregale"),
            ("es", "biblioteca"),
            ("pt", "computador"),
            ("fr", "bibliothèque"),
            ("ru", "библиотека"),
        ] {
            let breaks =
                break_opportunities(word, &[span(word, TextLanguage::from_bcp47(tag))], &[], &[]);
            assert!(!breaks.is_empty(), "{tag} {word}");
            assert!(breaks.iter().all(|i| word.is_char_boundary(*i)));
        }
    }
    #[test]
    fn finds_dictionary_breaks_without_rewriting_source_text() {
        let text = "hyphenation";
        let breaks = break_opportunities(
            text,
            &[span(text, TextLanguage::EnglishUs)],
            &["en-US".into()],
            &[],
        );
        assert!(!breaks.is_empty());
        assert!(breaks.iter().all(|offset| text.is_char_boundary(*offset)));
        assert_eq!(text, "hyphenation");
    }

    #[test]
    fn suppresses_links_blockers_and_non_english_runs() {
        let text = "hyphenation";
        let mut linked = span(text, TextLanguage::EnglishUs);
        linked.suppress = true;
        assert!(break_opportunities(text, &[linked], &["en-US".into()], &[]).is_empty());
        assert!(
            break_opportunities(
                text,
                &[span(text, TextLanguage::EnglishUs)],
                &["en-US".into()],
                &[4],
            )
            .is_empty()
        );
        assert!(
            break_opportunities(
                text,
                &[span(text, TextLanguage::Other)],
                &["en-US".into()],
                &[],
            )
            .is_empty()
        );
    }

    #[test]
    fn manual_mode_uses_only_authored_soft_hyphens() {
        let text = "hy\u{00ad}phenation";
        let other = span(text, TextLanguage::Other);
        assert_eq!(
            break_opportunities(text, &[other], &[], &[]),
            HashSet::from(["hy\u{00ad}".len()])
        );
        let mut manual = span(text, TextLanguage::EnglishUs);
        manual.mode = HyphenationMode::Manual;
        let breaks = break_opportunities(text, &[manual], &["en-US".into()], &[]);
        assert_eq!(breaks, HashSet::from(["hy\u{00ad}".len()]));
    }
}
