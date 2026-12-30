use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppLanguage {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "zh-CN", alias = "zh-Hans")]
    SimplifiedChinese,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-Hant", alias = "zh-TW", alias = "zh-HK", alias = "zh-MO")]
    TraditionalChinese,
    #[serde(rename = "es")]
    Spanish,
    #[serde(rename = "pt", alias = "pt-BR", alias = "pt-PT")]
    Portuguese,
    #[serde(rename = "fr")]
    French,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "ru")]
    Russian,
    #[serde(rename = "de")]
    German,
}

use rebook_publication::TextLanguage;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU8, Ordering},
};

pub const LANGUAGES: [AppLanguage; 9] = [
    AppLanguage::SimplifiedChinese,
    AppLanguage::TraditionalChinese,
    AppLanguage::English,
    AppLanguage::Spanish,
    AppLanguage::Portuguese,
    AppLanguage::French,
    AppLanguage::Japanese,
    AppLanguage::Russian,
    AppLanguage::German,
];
type Catalog = HashMap<String, String>;
impl AppLanguage {
    // English is also the fallback key for existing two-argument call sites.
    pub fn text(self, chinese: &'static str, english: &'static str) -> &'static str {
        match self.resolved() {
            Self::SimplifiedChinese => chinese,
            Self::English => english,
            lang => lang.catalog().get(english).map_or(english, String::as_str),
        }
    }

    /// User-facing explanation. Keep provider diagnostics out of translated
    /// messages, and preserve unclassified errors for troubleshooting.
    pub fn translation_error(self, error: &str) -> String {
        let lower = error.to_ascii_lowercase();
        let message = if lower.contains("api key") || lower.contains("401") || lower.contains("403")
        {
            self.text(
                "请检查翻译提供商的 API Key。",
                "Check the translation provider’s API key.",
            )
        } else if lower.contains("请先在") || lower.contains("未配置") {
            self.text(
                "请在设置中选择翻译模型。",
                "Choose a translation model in Settings.",
            )
        } else if lower.contains("timeout") || lower.contains("timed out") || lower.contains("超时")
        {
            self.text(
                "翻译请求超时，请检查网络后重试。",
                "Translation timed out. Check your connection and try again.",
            )
        } else if lower.contains("json") || lower.contains("译文格式") {
            self.text(
                "模型返回的译文格式有误，请重试。",
                "The model returned an invalid translation. Please try again.",
            )
        } else if lower.contains("api 地址") {
            self.text(
                "请检查翻译提供商的 API 地址。",
                "Check the translation provider’s API URL.",
            )
        } else {
            return error.to_owned();
        };
        message.to_owned()
    }

    /// Cardinal forms for the integer counters used by the statistics views.
    pub fn reading_unit(self, days: bool, n: u64) -> &'static str {
        let language = self.resolved();
        let singular = match language {
            Self::SimplifiedChinese | Self::TraditionalChinese => {
                return if days { "天" } else { "本" };
            }
            Self::Japanese => return if days { "日" } else { "冊" },
            Self::Russian => {
                let form = match (n % 10, n % 100) {
                    (1, 11) => 2,
                    (1, _) => 0,
                    (2..=4, 12..=14) => 2,
                    (2..=4, _) => 1,
                    _ => 2,
                };
                return if days {
                    ["день", "дня", "дней"][form]
                } else {
                    ["книга", "книги", "книг"][form]
                };
            }
            Self::French | Self::Portuguese => n <= 1,
            _ => n == 1,
        };
        match (days, singular) {
            (true, true) => language.text("天", "day"),
            (true, false) => language.text("天", "days"),
            (false, true) => language.text("本", "book"),
            (false, false) => language.text("本", "books"),
        }
    }

    pub fn catalog(self) -> &'static Catalog {
        macro_rules! catalog {
            ($name:literal) => {{
                static MESSAGES: LazyLock<Catalog> = LazyLock::new(|| {
                    serde_json::from_str(include_str!(concat!("../locales/", $name, ".json")))
                        .expect("checked locale catalog")
                });
                &MESSAGES
            }};
        }
        match self.resolved() {
            Self::TraditionalChinese => catalog!("zh-Hant"),
            Self::Spanish => catalog!("es"),
            Self::Portuguese => catalog!("pt"),
            Self::French => catalog!("fr"),
            Self::Japanese => catalog!("ja"),
            Self::Russian => catalog!("ru"),
            Self::German => catalog!("de"),
            _ => {
                static EMPTY: LazyLock<Catalog> = LazyLock::new(HashMap::new);
                &EMPTY
            }
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::SimplifiedChinese => "zh-CN",
            Self::TraditionalChinese => "zh-Hant",
            Self::English => "en",
            Self::Spanish => "es",
            Self::Portuguese => "pt",
            Self::French => "fr",
            Self::Japanese => "ja",
            Self::Russian => "ru",
            Self::German => "de",
        }
    }
    pub fn name(self) -> &'static str {
        match self.resolved() {
            Self::SimplifiedChinese => "简体中文",
            Self::TraditionalChinese => "繁體中文",
            Self::Spanish => "Español",
            Self::Portuguese => "Português",
            Self::French => "Français",
            Self::Japanese => "日本語",
            Self::Russian => "Русский",
            Self::German => "Deutsch",
            _ => "English",
        }
    }
    pub fn translation_target(self) -> &'static str {
        match self.resolved() {
            Self::Spanish => "Spanish",
            Self::Portuguese => "Portuguese",
            Self::French => "French",
            Self::Japanese => "日本語",
            Self::Russian => "Russian",
            Self::German => "German",
            other => other.name(),
        }
    }
    pub fn system_translation_target() -> &'static str {
        let (_, target) = system();
        target
    }
    pub fn resolved(self) -> Self {
        if self == Self::System {
            system().0
        } else {
            self
        }
    }
}

fn from_tag(locale: &str) -> Option<AppLanguage> {
    use AppLanguage as L;
    use TextLanguage::*;
    Some(match TextLanguage::from_bcp47(locale) {
        Chinese | SimplifiedChinese => L::SimplifiedChinese,
        TraditionalChinese => L::TraditionalChinese,
        English | EnglishGb | EnglishUs => L::English,
        Spanish => L::Spanish,
        Portuguese | PortugueseBrazil | PortuguesePortugal => L::Portuguese,
        French => L::French,
        German => L::German,
        Japanese => L::Japanese,
        Russian => L::Russian,
        _ if locale
            .split(['-', '_', '.'])
            .next()?
            .eq_ignore_ascii_case("en") =>
        {
            L::English
        }
        _ => return None,
    })
}

pub fn language_from_system_locale(locale: &str) -> AppLanguage {
    from_tag(locale).unwrap_or(AppLanguage::English)
}

// Reserve the upper half of the internal byte for regional translation
// defaults. Only the BCP 47 codes are ever written to preferences.
const PT_BR: u8 = 128;
const PT_PT: u8 = 129;
const ES_MX: u8 = 130;
const ES_ES: u8 = 131;
fn system_choice(locales: impl IntoIterator<Item = impl AsRef<str>>) -> u8 {
    for tag in locales {
        let tag = tag.as_ref();
        let Some(lang) = from_tag(tag) else { continue };
        match tag
            .replace('_', "-")
            .split(['.', '@'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "pt-br" => return PT_BR,
            "pt-pt" => return PT_PT,
            "es-mx" => return ES_MX,
            "es-es" => return ES_ES,
            _ => return lang as u8,
        }
    }
    AppLanguage::English as u8
}

static SYSTEM: LazyLock<AtomicU8> =
    LazyLock::new(|| AtomicU8::new(system_choice(sys_locale::get_locales())));
static MOBILE_UI: AtomicU8 = AtomicU8::new(0);
pub fn refresh_desktop_languages() {
    SYSTEM.store(system_choice(sys_locale::get_locales()), Ordering::Relaxed);
}
pub fn refresh_system_languages(locales: &[String]) {
    if !locales.is_empty() {
        SYSTEM.store(system_choice(locales), Ordering::Relaxed);
    }
}
pub fn set_mobile_language(choice: &str) {
    let value = from_tag(choice).unwrap_or(AppLanguage::System);
    MOBILE_UI.store(value as u8, Ordering::Relaxed);
}
pub fn mobile_language() -> AppLanguage {
    let value = MOBILE_UI.load(Ordering::Relaxed);
    LANGUAGES
        .into_iter()
        .find(|l| *l as u8 == value)
        .unwrap_or_default()
        .resolved()
}
fn system() -> (AppLanguage, &'static str) {
    use AppLanguage as L;
    match SYSTEM.load(Ordering::Relaxed) {
        PT_BR => (L::Portuguese, "Portuguese (Brazil)"),
        PT_PT => (L::Portuguese, "Portuguese (Portugal)"),
        ES_MX => (L::Spanish, "Spanish (Mexico)"),
        ES_ES => (L::Spanish, "Spanish (Spain)"),
        v => {
            let l = LANGUAGES
                .into_iter()
                .find(|l| *l as u8 == v)
                .unwrap_or(L::English);
            (l, l.translation_target())
        }
    }
}

/// Only migrate exact aliases. A free-form instruction is always preserved.
pub fn target_code(value: &str) -> &str {
    let value = value.trim();
    match value.to_lowercase().as_str() {
        "" | "interface" | "system" => "system",
        "zh-cn" | "zh-hans" | "简体中文" | "simplified chinese" => "zh-CN",
        "zh-hant"
        | "zh-tw"
        | "zh-hk"
        | "zh-mo"
        | "繁體中文"
        | "繁体中文"
        | "traditional chinese" => "zh-Hant",
        "en" | "english" => "en",
        "es" | "español" | "spanish" | "西班牙语" => "es",
        "pt" | "portuguese" | "português" | "葡萄牙语" => "pt",
        "fr" | "french" | "français" | "法语" => "fr",
        "de" | "german" | "deutsch" | "德语" => "de",
        "ru" | "russian" | "русский" | "俄语" => "ru",
        "ja" | "japanese" | "日本語" | "日语" => "ja",
        "pt-br" | "portuguese (brazil)" => "pt-BR",
        "pt-pt" | "portuguese (portugal)" => "pt-PT",
        "es-mx" | "spanish (mexico)" => "es-MX",
        "es-es" | "spanish (spain)" => "es-ES",
        _ => value,
    }
}
pub fn resolved_target(value: &str, system: &str) -> String {
    let code = target_code(value);
    match code {
        "system" => system,
        "pt-BR" => "Portuguese (Brazil)",
        "pt-PT" => "Portuguese (Portugal)",
        "es-MX" => "Spanish (Mexico)",
        "es-ES" => "Spanish (Spain)",
        _ => LANGUAGES
            .into_iter()
            .find(|l| l.code() == code)
            .map(|l| l.translation_target())
            .unwrap_or(code),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locale_catalogs_cover_the_same_messages_and_preserve_arguments() {
        let base = AppLanguage::Spanish.catalog();
        assert!(base.len() > 800);
        for lang in LANGUAGES {
            if matches!(lang, AppLanguage::English | AppLanguage::SimplifiedChinese) {
                continue;
            }
            let entries = lang.catalog();
            assert_eq!(entries.len(), base.len(), "{lang:?}");
            for key in base.keys() {
                let value = &entries[key];
                assert!(!value.trim().is_empty(), "{lang:?}: {key}");
                for placeholder in ["{n}", "%d", "%s"] {
                    assert_eq!(
                        key.matches(placeholder).count(),
                        value.matches(placeholder).count(),
                        "{lang:?}: {key} -> {value}"
                    );
                }
            }
        }
    }

    #[test]
    fn integer_units_follow_the_active_locale() {
        assert_eq!(
            [1, 2, 5, 11, 21, 22, 111].map(|n| AppLanguage::Russian.reading_unit(false, n)),
            ["книга", "книги", "книг", "книг", "книга", "книги", "книг"]
        );
        assert_eq!(AppLanguage::French.reading_unit(true, 0), "jour");
        assert_eq!(AppLanguage::Japanese.reading_unit(false, 2), "冊");
    }

    #[test]
    fn translation_guidance_follows_the_interface_language() {
        let message = AppLanguage::Spanish.translation_error("请先在“设置 → 翻译”中选择 Provider");
        assert!(message.contains("traducción"));
        assert_eq!(
            AppLanguage::Spanish.translation_error("HTTP 401"),
            "Revisa la clave API del proveedor de traducción."
        );
    }

    #[test]
    fn independent_targets_and_aliases() {
        for (locale, expect) in [
            ("es_AR", "es"),
            ("zh-Hans-TW", "zh-CN"),
            ("zh-HK", "zh-Hant"),
            ("fr-CA", "fr"),
            ("ru_RU", "ru"),
            ("de-AT", "de"),
            ("ja-JP", "ja"),
            ("pt-PT", "pt"),
        ] {
            assert_eq!(language_from_system_locale(locale).code(), expect);
        }
        assert_eq!(
            system_choice(["und", "it-IT", "de-AT"]),
            AppLanguage::German as u8
        );
        assert_eq!(resolved_target("Español", "German"), "Spanish");
        assert_eq!(resolved_target("system", "German"), "German");
        assert_eq!(
            resolved_target("Português europeu informal", "English"),
            "Português europeu informal"
        );
        assert_ne!(
            resolved_target("zh-TW", "English"),
            resolved_target("zh-CN", "English")
        );
    }
}
