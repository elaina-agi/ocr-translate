//! Application configuration, persistence, and DPAPI secret protection.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{free_translate, net, secret_store, tts};

pub const CONFIG_FILE: &str = "config.json";
pub const OFFICIAL_WEBSITE: &str = "https://github.com/elaina-agi/ocr-translate";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_FONT_SIZE: u8 = 13;
pub const FONT_SIZE_RANGE: std::ops::RangeInclusive<u8> = 12..=22;
pub const TARGET_LANGUAGES: [&str; 9] = [
    "简体中文",
    "繁体中文",
    "英语",
    "日语",
    "韩语",
    "法语",
    "西班牙语",
    "俄语",
    "德语",
];

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationMode {
    #[default]
    Tencent,
    Google,
    Volcengine,
    Vision,
}

impl TranslationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tencent => "腾讯交互翻译（免 Key）",
            Self::Google => "Google 翻译（免 Key，可能限流）",
            Self::Volcengine => "火山机器翻译（AK/SK）",
            Self::Vision => "自定义视觉模型",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Tencent => "腾讯翻译",
            Self::Google => "Google 翻译",
            Self::Volcengine => "火山翻译",
            Self::Vision => "视觉模型",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Day,
    #[default]
    Night,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    #[default]
    #[serde(alias = "ask")]
    Tray,
    Exit,
}

impl CloseBehavior {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tray => "隐藏到托盘",
            Self::Exit => "直接退出",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub mode: TranslationMode,
    pub theme: ThemeMode,
    pub font_size: u8,
    pub close_behavior: CloseBehavior,
    pub ocr_language: String,
    pub api_url: String,
    pub api_key: String,
    pub model: String,
    pub target_language: String,
    /// Translate text already in the target language into `second_language` instead.
    pub two_way: bool,
    pub second_language: String,
    pub shortcut: String,
    pub proxy_mode: net::ProxyMode,
    pub proxy_url: String,
    pub volcengine_access_key: String,
    pub volcengine_secret_key: String,
    pub tts_engine: tts::Engine,
    /// Speaking speed for read-aloud; 1.0 is normal.
    pub tts_rate: f32,
    pub azure_speech_key: String,
    pub azure_speech_region: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: TranslationMode::Tencent,
            theme: ThemeMode::Night,
            font_size: DEFAULT_FONT_SIZE,
            close_behavior: CloseBehavior::Tray,
            ocr_language: "auto".into(),
            api_url: "https://api.openai.com/v1/chat/completions".into(),
            api_key: String::new(),
            model: "gpt-4o-mini".into(),
            target_language: "简体中文".into(),
            two_way: true,
            second_language: "英语".into(),
            shortcut: "Ctrl+Shift+T".into(),
            proxy_mode: net::ProxyMode::System,
            proxy_url: "http://127.0.0.1:7890".into(),
            volcengine_access_key: String::new(),
            volcengine_secret_key: String::new(),
            tts_engine: tts::Engine::Windows,
            tts_rate: 1.0,
            azure_speech_key: String::new(),
            azure_speech_region: "eastasia".into(),
        }
    }
}

impl AppConfig {
    pub fn proxy(&self) -> net::ProxySetting {
        net::ProxySetting {
            mode: self.proxy_mode,
            url: self.proxy_url.trim().to_owned(),
        }
    }

    /// Preferred Windows OCR language hints derived from the configured translation pair.
    pub fn ocr_hint_languages(&self) -> Vec<&'static str> {
        let mut hints = Vec::new();
        let mut push_language = |name: &str| {
            if let Some(hint) = language_name_to_ocr_hint(name) {
                if !hints.contains(&hint) {
                    hints.push(hint);
                }
            }
        };
        if self.two_way {
            push_language(&self.second_language);
        }
        push_language(&self.target_language);
        hints
    }

    fn secrets_mut(&mut self) -> [&mut String; 4] {
        [
            &mut self.api_key,
            &mut self.volcengine_access_key,
            &mut self.volcengine_secret_key,
            &mut self.azure_speech_key,
        ]
    }

    /// A copy for writing to disk, with every non-empty secret encrypted.
    pub fn protected(&self) -> Result<Self, String> {
        let mut stored = self.clone();
        for secret in stored.secrets_mut() {
            if !secret.is_empty() {
                *secret = secret_store::protect(secret)?;
            }
        }
        Ok(stored)
    }

    /// Decrypts secrets read from disk. Returns whether plaintext secrets saved by an older
    /// version were found, and whether any encrypted secret could not be decrypted.
    pub fn reveal_secrets(&mut self) -> (bool, bool) {
        let (mut plaintext, mut undecryptable) = (false, false);
        for secret in self.secrets_mut() {
            if secret_store::is_protected(secret) {
                match secret_store::unprotect(secret) {
                    Ok(plain) => *secret = plain,
                    Err(_) => {
                        secret.clear();
                        undecryptable = true;
                    }
                }
            } else if !secret.is_empty() {
                plaintext = true;
            }
        }
        (plaintext, undecryptable)
    }
}

pub fn language_name_to_ocr_hint(name: &str) -> Option<&'static str> {
    let code = free_translate::target_code(name, TranslationMode::Google).ok()?;
    Some(match code {
        "zh-CN" => "zh-Hans",
        "zh-TW" => "zh-Hant",
        "en" => "en",
        "ja" => "ja",
        "ko" => "ko",
        "fr" => "fr",
        "es" => "es",
        "ru" => "ru",
        "de" => "de",
        _ => return None,
    })
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ocr-translate")
        .join(CONFIG_FILE)
}

pub fn load_config(path: &Path) -> AppConfig {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn volcengine_credentials(config: &AppConfig) -> (String, String) {
    let access_key = if config.volcengine_access_key.trim().is_empty() {
        std::env::var("VOLCENGINE_ACCESS_KEY").unwrap_or_default()
    } else {
        config.volcengine_access_key.clone()
    };
    let secret_key = if config.volcengine_secret_key.trim().is_empty() {
        std::env::var("VOLCENGINE_SECRET_KEY").unwrap_or_default()
    } else {
        config.volcengine_secret_key.clone()
    };
    (access_key, secret_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_volcengine_keys_still_loads() {
        let config: AppConfig = serde_json::from_str(
            r#"{"mode":"tencent","ocr_language":"en-US","target_language":"简体中文"}"#,
        )
        .unwrap();
        assert!(config.volcengine_access_key.is_empty());
        assert!(config.volcengine_secret_key.is_empty());
        assert_eq!(config.theme, ThemeMode::Night);
        assert_eq!(config.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(config.close_behavior, CloseBehavior::Tray);
        assert!(config.two_way);
        assert_eq!(config.second_language, "英语");
    }

    #[test]
    fn close_behavior_survives_protected_config_round_trip() {
        for behavior in [CloseBehavior::Tray, CloseBehavior::Exit] {
            let config = AppConfig {
                close_behavior: behavior,
                ..Default::default()
            };
            let json = serde_json::to_string(&config.protected().unwrap()).unwrap();
            let restored: AppConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(restored.close_behavior, behavior);
        }
    }

    #[test]
    fn removed_ask_behavior_migrates_without_losing_other_settings() {
        let config: AppConfig = serde_json::from_str(
            r#"{"close_behavior":"ask","font_size":18,"api_key":"existing-key"}"#,
        )
        .unwrap();
        assert_eq!(config.close_behavior, CloseBehavior::Tray);
        assert_eq!(config.font_size, 18);
        assert_eq!(config.api_key, "existing-key");
    }

    #[test]
    fn appearance_settings_round_trip() {
        let config = AppConfig {
            theme: ThemeMode::Day,
            font_size: 18,
            ..Default::default()
        };
        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.theme, ThemeMode::Day);
        assert_eq!(restored.font_size, 18);
    }

    #[test]
    fn saved_config_encrypts_secrets_and_reveals_them_on_load() {
        let config = AppConfig {
            api_key: "vision-key".into(),
            volcengine_access_key: "access-key".into(),
            volcengine_secret_key: "secret-key".into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&config.protected().unwrap()).unwrap();
        assert!(!json.contains("vision-key") && !json.contains("secret-key"));

        let mut loaded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.reveal_secrets(), (false, false));
        assert_eq!(loaded.api_key, "vision-key");
        assert_eq!(loaded.volcengine_access_key, "access-key");
        assert_eq!(loaded.volcengine_secret_key, "secret-key");
    }

    #[test]
    fn plaintext_secrets_from_old_versions_are_flagged_for_migration() {
        let mut config: AppConfig =
            serde_json::from_str(r#"{"volcengine_secret_key":"old-plaintext"}"#).unwrap();
        assert_eq!(config.reveal_secrets(), (true, false));
        assert_eq!(config.volcengine_secret_key, "old-plaintext");
    }

    #[test]
    fn undecryptable_secrets_are_cleared() {
        let mut config: AppConfig = serde_json::from_str(r#"{"api_key":"dpapi:AAAA"}"#).unwrap();
        assert_eq!(config.reveal_secrets(), (false, true));
        assert!(config.api_key.is_empty());
    }

    #[test]
    fn default_ocr_is_auto_and_two_way_hints_include_both_languages() {
        let config = AppConfig::default();
        assert_eq!(config.ocr_language, "auto");
        assert_eq!(config.ocr_hint_languages(), vec!["en", "zh-Hans"]);

        let one_way = AppConfig {
            two_way: false,
            ..Default::default()
        };
        assert_eq!(one_way.ocr_hint_languages(), vec!["zh-Hans"]);
    }
}
