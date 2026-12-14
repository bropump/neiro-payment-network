//! UI-only setting. No operator credentials, wallet locks, restarts or network requests.
use anyhow::Result;
use npn_core::config::{config_dir, write_secure_file};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    System,
    English,
    Spanish,
    French,
    SimplifiedChinese,
    TraditionalChinese,
    Japanese,
    Italian,
    Hindi,
    Portuguese,
    German,
    Korean,
}

pub const ALL: [Language; 12] = [
    Language::System,
    Language::English,
    Language::Spanish,
    Language::French,
    Language::SimplifiedChinese,
    Language::TraditionalChinese,
    Language::Japanese,
    Language::Italian,
    Language::Hindi,
    Language::Portuguese,
    Language::German,
    Language::Korean,
];
static SYSTEM: OnceLock<Language> = OnceLock::new();
static PREFERENCE: AtomicU8 = AtomicU8::new(Language::System as u8);

impl Language {
    fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        let mut parts = normalized.split(['.', '@', ':']).next()?.split(['-', '_']);
        let first = parts.next()?;
        match first {
            "en" => Some(Self::English),
            "es" => Some(Self::Spanish),
            "fr" => Some(Self::French),
            "zh" => {
                let traditional = parts
                    .find_map(|part| match part {
                        "hant" | "tw" | "hk" | "mo" => Some(true),
                        "hans" | "cn" | "sg" => Some(false),
                        _ => None,
                    })
                    .unwrap_or(false);
                Some(if traditional {
                    Self::TraditionalChinese
                } else {
                    Self::SimplifiedChinese
                })
            }
            "ja" => Some(Self::Japanese),
            "it" => Some(Self::Italian),
            "hi" => Some(Self::Hindi),
            "pt" => Some(Self::Portuguese),
            "de" => Some(Self::German),
            "ko" => Some(Self::Korean),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => tr("System"),
            Self::English => "English",
            Self::Spanish => "Español",
            Self::French => "Français",
            Self::SimplifiedChinese => "简体中文",
            Self::TraditionalChinese => "繁體中文",
            Self::Japanese => "日本語",
            Self::Italian => "Italiano",
            Self::Hindi => "हिन्दी",
            Self::Portuguese => "Português (Brasil)",
            Self::German => "Deutsch",
            Self::Korean => "한국어",
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Spanish => "es",
            Self::French => "fr",
            Self::SimplifiedChinese => "zh-Hans",
            Self::TraditionalChinese => "zh-Hant",
            Self::Japanese => "ja",
            Self::Italian => "it",
            Self::Hindi => "hi",
            Self::Portuguese => "pt-BR",
            Self::German => "de",
            Self::Korean => "ko",
        }
    }

    pub fn apply(self) -> Result<()> {
        self.save_to(&config_dir()?.join("language"))?;
        PREFERENCE.store(self as u8, Ordering::Relaxed);
        Ok(())
    }

    fn save_to(self, path: &Path) -> Result<()> {
        write_secure_file(path, self.code().as_bytes())
    }
}

fn read_from(path: &Path) -> Language {
    let Ok(meta) = path.symlink_metadata() else {
        return Language::System;
    };
    if !meta.is_file() || meta.len() > 16 {
        return Language::System;
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|v| Language::parse(&v))
        .unwrap_or(Language::System)
}

fn system_language() -> Language {
    let env = [
        "NPN_SYSTEM_LOCALE",
        "LC_ALL",
        "LC_MESSAGES",
        "LANGUAGE",
        "LANG",
    ]
    .into_iter()
    .filter_map(|name| std::env::var(name).ok())
    .find(|v| !v.trim().is_empty());
    if let Some(value) = env {
        return Language::parse(&value).unwrap_or(Language::English);
    }
    #[cfg(target_os = "macos")]
    if let Ok(value) = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
    {
        return Language::parse(&String::from_utf8_lossy(&value.stdout))
            .unwrap_or(Language::English);
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // Win32 takes no pointers. LANGID bits 0..10 identify the primary language.
        let id = unsafe { GetUserDefaultUILanguage() };
        return match id & 0x3ff {
            0x04 if matches!(id >> 10, 1 | 3 | 5) => Language::TraditionalChinese,
            0x04 => Language::SimplifiedChinese,
            0x07 => Language::German,
            0x10 => Language::Italian,
            0x11 => Language::Japanese,
            0x12 => Language::Korean,
            0x16 => Language::Portuguese,
            0x39 => Language::Hindi,
            0x0a => Language::Spanish,
            0x0c => Language::French,
            _ => Language::English,
        };
    }
    #[cfg(not(windows))]
    Language::English
}

pub fn init() {
    SYSTEM.get_or_init(system_language);
    if let Ok(dir) = config_dir() {
        PREFERENCE.store(read_from(&dir.join("language")) as u8, Ordering::Relaxed);
    }
}

pub fn system() -> Language {
    SYSTEM.get().copied().unwrap_or(Language::English)
}
pub fn preference() -> Language {
    ALL[PREFERENCE.load(Ordering::Relaxed) as usize]
}

pub fn effective() -> Language {
    #[cfg(test)]
    if let Some(lang) = TEST_LANGUAGE.get() {
        return lang;
    }
    match preference() {
        Language::System => SYSTEM.get().copied().unwrap_or(Language::English),
        lang => lang,
    }
}

#[cfg(test)]
thread_local! { pub static TEST_LANGUAGE: std::cell::Cell<Option<Language>> = const { std::cell::Cell::new(None) }; }

// Keep format literals in one catalogue. Rust checks every language at compile time.
#[macro_use]
mod formats;

mod strings;
pub use strings::tr;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supported_locales_and_fallback() {
        for name in ["es_ES.UTF-8", "ES-mx", "es:en"] {
            assert_eq!(Language::parse(name), Some(Language::Spanish));
        }
        for name in ["fr", "fr_CA", "fr-FR"] {
            assert_eq!(Language::parse(name), Some(Language::French));
        }
        for name in ["zh_TW.UTF-8", "zh-Hant", "zh-HK", "zh_MO"] {
            assert_eq!(Language::parse(name), Some(Language::TraditionalChinese));
        }
        for name in ["zh_CN", "zh", "zh-Hans-TW"] {
            assert_eq!(Language::parse(name), Some(Language::SimplifiedChinese));
        }
        for name in ["", "C", "nl", "frank"] {
            assert_eq!(Language::parse(name), None);
        }
    }
    #[test]
    fn language_is_an_independent_persisted_preference() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("language");
        let account = tmp.path().join("config.toml");
        std::fs::write(&account, b"sentinel").unwrap();
        assert_eq!(read_from(&file), Language::System);
        for value in ALL {
            value.save_to(&file).unwrap();
            assert_eq!(read_from(&file), value);
        }
        std::fs::write(&file, b"unknown").unwrap();
        assert_eq!(read_from(&file), Language::System);
        assert_eq!(std::fs::read(&account).unwrap(), b"sentinel");
    }
}
