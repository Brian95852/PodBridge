//! User-facing text. Each string is written in every language where it is used, so the translations sit next to the
//! English original. Logs and code stay in English.

use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

/// Saved as a number in settings.json: add new languages at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English = 0,
    Turkish = 1,
    TraditionalChinese = 2,
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

impl Language {
    pub fn from_number(value: u64) -> Language {
        match value {
            1 => Language::Turkish,
            2 => Language::TraditionalChinese,
            _ => Language::English,
        }
    }

    /// The language Windows itself is in, English if PodBridge does not have it.
    pub fn system_default() -> Language {
        Self::from_language_id(unsafe { GetUserDefaultUILanguage() })
    }

    fn from_language_id(id: u16) -> Language {
        match id {
            // Taiwan, Hong Kong, Macao and the region-neutral zh-Hant; Simplified Chinese gets English.
            0x0404 | 0x0C04 | 0x1404 | 0x7C04 => Language::TraditionalChinese,
            _ if id & 0x3FF == 0x1F => Language::Turkish,
            _ => Language::English,
        }
    }

    /// The --language option of the image-rendering commands.
    pub fn from_code(code: Option<&str>) -> Language {
        match code {
            Some("tr") => Language::Turkish,
            Some("zh-TW") => Language::TraditionalChinese,
            _ => Language::English,
        }
    }
}

pub fn current() -> Language {
    Language::from_number(CURRENT.load(Ordering::Relaxed) as u64)
}

pub fn set(language: Language) {
    CURRENT.store(language as u8, Ordering::Relaxed);
}

/// Segoe UI has no Chinese characters, and the font Windows substitutes depends on the system locale.
pub fn font_name() -> &'static str {
    if current() == Language::TraditionalChinese { "Microsoft JhengHei UI" } else { "Segoe UI" }
}

/// `t!("English", "Turkish", "Traditional Chinese")`: formats the text for the current language. Variables are
/// captured inline, as in `format!("{name}")`. Leaving a language out does not compile.
#[macro_export]
macro_rules! t {
    ($en:literal, $tr:literal, $zh:literal) => {
        match $crate::lang::current() {
            $crate::lang::Language::English => format!($en),
            $crate::lang::Language::Turkish => format!($tr),
            $crate::lang::Language::TraditionalChinese => format!($zh),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_windows() {
        for id in [0x0404, 0x0C04, 0x1404] {
            assert_eq!(Language::from_language_id(id), Language::TraditionalChinese);
        }
        assert_eq!(Language::from_language_id(0x0804), Language::English);
        assert_eq!(Language::from_language_id(0x041F), Language::Turkish);
        assert_eq!(Language::from_language_id(0x0409), Language::English);
    }
}
