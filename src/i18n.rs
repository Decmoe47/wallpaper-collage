use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Auto,
    Zh,
    En,
    Ja,
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::Zh as u8);

fn system_language(id: u16) -> Language {
    match id & 0x3ff {
        0x04 => Language::Zh,
        0x11 => Language::Ja,
        _ => Language::En,
    }
}

pub fn apply(language: Language) {
    #[cfg(windows)]
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    #[cfg(not(windows))]
    let id = 0;
    let resolved = match language {
        Language::Auto => system_language(id),
        other => other,
    };
    CURRENT.store(resolved as u8, Ordering::Relaxed);
}

pub fn locale() -> &'static str {
    match CURRENT.load(Ordering::Relaxed) {
        1 => "zh-CN",
        3 => "ja-JP",
        _ => "en-US",
    }
}

macro_rules! tr {
    ($zh:expr,$en:expr,$ja:expr $(,)?) => {
        match $crate::i18n::locale() {
            "zh-CN" => $zh,
            "ja-JP" => $ja,
            _ => $en,
        }
    };
}

macro_rules! tr_format {
    ($zh:literal,$en:literal,$ja:literal $(,$arg:expr)* $(,)?) => {
        tr!(format!($zh $(,$arg)*),format!($en $(,$arg)*),format!($ja $(,$arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_display_languages() {
        for id in [0x0804, 0x0404, 0x0c04] {
            assert!(matches!(system_language(id), Language::Zh));
        }
        assert!(matches!(system_language(0x0411), Language::Ja));
        for id in [0x0409, 0x040c, 0] {
            assert!(matches!(system_language(id), Language::En));
        }
    }
    #[test]
    fn old_settings_follow_system_and_preferences_round_trip() {
        let mut settings: crate::worker::Settings = serde_json::from_str("{}").unwrap();
        assert!(matches!(settings.language, Language::Auto));
        for language in [Language::Auto, Language::Zh, Language::En, Language::Ja] {
            settings.language = language;
            let saved = serde_json::to_string(&settings).unwrap();
            let loaded: crate::worker::Settings = serde_json::from_str(&saved).unwrap();
            assert_eq!(loaded.language as u8, language as u8);
        }
    }
}
