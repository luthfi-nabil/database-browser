use crate::error::DbError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const APPEARANCE_FILE_NAME: &str = "appearance.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CustomModeTokens {
    pub background: Option<String>,
    pub surface: Option<String>,
    pub primary: Option<String>,
    pub text: Option<String>,
    pub border: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CustomTokensByMode {
    pub dark: CustomModeTokens,
    pub light: CustomModeTokens,
}

/// Persisted appearance settings saved in `<app_data_dir>/appearance.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSettings {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub mode: ThemeMode,
    #[serde(default = "default_accent_preset")]
    pub accent_preset: String,
    #[serde(default)]
    pub custom_accent: Option<String>,
    #[serde(default)]
    pub custom_tokens: CustomTokensByMode,
}

fn default_version() -> u32 {
    1
}

fn default_accent_preset() -> String {
    "blue".to_string()
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            version: default_version(),
            mode: ThemeMode::Dark,
            accent_preset: default_accent_preset(),
            custom_accent: None,
            custom_tokens: CustomTokensByMode::default(),
        }
    }
}

/// Manages `<app_data_dir>/appearance.json` persistence with strict hex validation.
pub struct AppearanceStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AppearanceStore {
    pub fn new(app_data_dir: impl AsRef<Path>) -> Self {
        Self {
            path: app_data_dir.as_ref().join(APPEARANCE_FILE_NAME),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<AppearanceSettings, DbError> {
        let _guard = self.lock.lock().expect("appearance store mutex");
        if !self.path.exists() {
            return Ok(AppearanceSettings::default());
        }
        let raw = fs::read_to_string(&self.path).map_err(|e| {
            DbError::internal(format!("failed to read appearance settings: {e}"), &[])
        })?;
        let parsed: AppearanceSettings = serde_json::from_str(&raw).map_err(|e| {
            DbError::internal(format!("failed to parse appearance settings: {e}"), &[])
        })?;
        validate_and_normalize(parsed)
    }

    pub fn save(&self, settings: AppearanceSettings) -> Result<AppearanceSettings, DbError> {
        let _guard = self.lock.lock().expect("appearance store mutex");
        let normalized = validate_and_normalize(settings)?;
        self.write_file(&normalized)?;
        Ok(normalized)
    }

    pub fn reset(&self) -> Result<AppearanceSettings, DbError> {
        let _guard = self.lock.lock().expect("appearance store mutex");
        let defaults = AppearanceSettings::default();
        self.write_file(&defaults)?;
        Ok(defaults)
    }

    fn write_file(&self, settings: &AppearanceSettings) -> Result<(), DbError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                DbError::internal(format!("failed to create app_data_dir: {e}"), &[])
            })?;
        }
        let payload = serde_json::to_string_pretty(settings).map_err(|e| {
            DbError::internal(format!("failed to serialize appearance settings: {e}"), &[])
        })?;
        let tmp_path = self.path.with_extension("json.tmp");
        fs::write(&tmp_path, payload).map_err(|e| {
            DbError::internal(
                format!("failed to write temporary appearance settings: {e}"),
                &[],
            )
        })?;
        if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
        fs::rename(&tmp_path, &self.path).map_err(|e| {
            DbError::internal(format!("failed to replace appearance settings: {e}"), &[])
        })
    }
}

fn validate_and_normalize(mut settings: AppearanceSettings) -> Result<AppearanceSettings, DbError> {
    settings.version = 1;
    let preset = settings.accent_preset.trim().to_ascii_lowercase();
    if preset.is_empty() {
        settings.accent_preset = default_accent_preset();
    } else {
        settings.accent_preset = preset;
    }

    settings.custom_accent = validate_opt_hex(settings.custom_accent, "customAccent")?;
    settings.custom_tokens.dark = validate_mode_tokens(settings.custom_tokens.dark, "dark")?;
    settings.custom_tokens.light = validate_mode_tokens(settings.custom_tokens.light, "light")?;
    Ok(settings)
}

fn validate_mode_tokens(
    tokens: CustomModeTokens,
    mode: &str,
) -> Result<CustomModeTokens, DbError> {
    Ok(CustomModeTokens {
        background: validate_opt_hex(tokens.background, &format!("{mode}.background"))?,
        surface: validate_opt_hex(tokens.surface, &format!("{mode}.surface"))?,
        primary: validate_opt_hex(tokens.primary, &format!("{mode}.primary"))?,
        text: validate_opt_hex(tokens.text, &format!("{mode}.text"))?,
        border: validate_opt_hex(tokens.border, &format!("{mode}.border"))?,
    })
}

fn validate_opt_hex(raw: Option<String>, field: &str) -> Result<Option<String>, DbError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()) {
        None => Ok(None),
        Some(s) if s.is_empty() => Ok(None),
        Some(s) if is_valid_hex(&s) => Ok(Some(s)),
        Some(bad) => Err(DbError::invalid_config(
            format!("invalid hex colour '{bad}' for '{field}': expected #RRGGBB"),
            &[],
        )),
    }
}

fn is_valid_hex(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 7
        && bytes[0] == b'#'
        && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "db_browser_appearance_{label}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loads_defaults_saves_valid_tokens_and_resets() {
        let dir = TempDir::new("roundtrip");
        let store = AppearanceStore::new(&dir.0);

        let initial = store.load().expect("load default");
        assert_eq!(initial, AppearanceSettings::default());

        let mut custom = AppearanceSettings {
            version: 1,
            mode: ThemeMode::System,
            accent_preset: "teal".to_string(),
            custom_accent: None,
            custom_tokens: CustomTokensByMode::default(),
        };
        custom.custom_tokens.dark.background = Some("#10141A".to_string());
        custom.custom_tokens.light.primary = Some("#0F766E".to_string());

        let saved = store.save(custom).expect("save custom");
        assert_eq!(saved.mode, ThemeMode::System);
        assert_eq!(
            saved.custom_tokens.dark.background.as_deref(),
            Some("#10141a")
        );
        assert_eq!(
            saved.custom_tokens.light.primary.as_deref(),
            Some("#0f766e")
        );

        let reloaded = store.load().expect("reload");
        assert_eq!(reloaded, saved);

        let reset = store.reset().expect("reset");
        assert_eq!(reset, AppearanceSettings::default());
        assert_eq!(store.load().expect("after reset"), AppearanceSettings::default());
    }

    #[test]
    fn rejects_invalid_hex_colour_values() {
        let dir = TempDir::new("invalid_hex");
        let store = AppearanceStore::new(&dir.0);

        let mut bad = AppearanceSettings::default();
        bad.custom_tokens.dark.text = Some("not-a-hex".to_string());
        let err = store.save(bad).expect_err("invalid hex must fail");
        assert_eq!(err.code(), "invalid_config");
    }
}
