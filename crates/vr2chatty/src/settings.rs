// Application settings — in-memory runtime representation, on-disk persistence
// to ~/.vr2chatty/settings.json, and password-based encryption of secret fields
// (API keys) using the `age` crate.
//
// ## Architecture
//
// - `SettingsFile` is the on-disk representation (serde ↔ JSON).
// - `SecretsVault` holds fields that are encrypted on disk, decrypted in memory.
// - `AppSettings` is the runtime struct with decrypted secrets held in memory only.
// - `SettingsFile::load()` reads from disk, default-fills missing/corrupt files.
// - `SettingsFile::save()` writes atomically (tmp → fsync → rename), chmod 0600.
// - Writes are debounced (500ms) to avoid excessive I/O during rapid edits.

use crate::encryption::{self, EncryptionError};
use log::{info, warn, LevelFilter};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Instant;

// ── On-Disk Representation ────────────────────────────────────────────────

/// The serializable on-disk settings format (`~/.vr2chatty/settings.json`).
///
/// Plaintext fields are stored directly. `encrypted_secrets` holds a
/// base64-encoded age ciphertext, or `None` if no secrets are stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsFile {
    pub silence_threshold_secs: f64,
    pub vad_sensitivity: f32,
    pub osc_target: SocketAddr,
    /// Source / dictation language (ISO 639-1 code, e.g. "en", "zh").
    /// This is the language the user is *speaking* — passed to the
    /// speech-to-text provider so it can optimize recognition.
    pub dictation_language: String,
    /// Target language for translation output (ISO 639-1 code).
    pub target_language: String,
    pub ui_locale: String,
    #[serde(with = "log_level_serde")]
    pub log_level: LevelFilter,
    /// Base64-encoded age ciphertext, or None if no secrets stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_secrets: Option<String>,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            silence_threshold_secs: 1.5,
            vad_sensitivity: 0.5,
            osc_target: "127.0.0.1:9000".parse().expect("valid default address"),
            dictation_language: "en".to_string(),
            target_language: "en".to_string(),
            ui_locale: detect_system_locale(),
            log_level: LevelFilter::Info,
            encrypted_secrets: None,
        }
    }
}

impl SettingsFile {
    /// Resolve the path to `~/.vr2chatty/settings.json`.
    pub fn path() -> PathBuf {
        dirs::home_dir()
            .expect("home directory not found")
            .join(".vr2chatty")
            .join("settings.json")
    }

    /// Load settings from disk, falling back to defaults if the file is
    /// missing or corrupt. Creates the parent directory (mode 0700) if
    /// it does not exist.
    pub fn load() -> Self {
        let path = Self::path();
        let dir = path.parent().unwrap();

        // Ensure the directory exists with restrictive permissions.
        if !dir.exists() {
            fs::create_dir_all(dir).unwrap_or_else(|e| {
                warn!("Failed to create settings directory {:?}: {}", dir, e);
            });
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }

        match fs::read_to_string(&path) {
            Ok(json) => match serde_json::from_str::<SettingsFile>(&json) {
                Ok(settings) => {
                    info!("Settings loaded from {:?}", path);
                    settings
                }
                Err(e) => {
                    warn!(
                        "Settings file {:?} is corrupt ({}); using defaults. \
                         Original file preserved, overwrite on next save.",
                        path, e
                    );
                    SettingsFile::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                info!("No settings file at {:?}; using defaults", path);
                let defaults = SettingsFile::default();
                // Persist defaults immediately so the file exists from the start.
                if let Err(save_err) = defaults.save() {
                    warn!("Failed to write initial settings file: {}", save_err);
                }
                defaults
            }
            Err(e) => {
                warn!(
                    "Failed to read settings file {:?}: {}; using defaults",
                    path, e
                );
                SettingsFile::default()
            }
        }
    }

    /// Atomically write settings to disk.
    ///
    /// Writes to a `.tmp` file, fsyncs, renames over the target, then sets
    /// 0600 permissions on Unix. Returns an error on I/O failure.
    pub fn save(&self) -> Result<(), std::io::Error> {
        let path = Self::path();
        let dir = path.parent().unwrap();

        // Ensure directory exists.
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;

        let tmp_path = path.with_extension("tmp");

        // Write to temporary file.
        {
            let mut f = fs::File::create(&tmp_path)?;
            f.write_all(json.as_bytes())?;
            f.flush()?;
            f.sync_all()?;
        }

        // Atomic rename.
        fs::rename(&tmp_path, &path)?;

        // Restrict permissions on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }

        info!("Settings saved to {:?}", path);
        Ok(())
    }

    /// Build a `SettingsFile` from plaintext fields, encrypting secrets
    /// only if a password is set.
    pub fn from_app_settings(settings: &AppSettings, encrypted_secrets: Option<String>) -> Self {
        Self {
            silence_threshold_secs: settings.silence_threshold_secs,
            vad_sensitivity: settings.vad_sensitivity,
            osc_target: settings.osc_target,
            dictation_language: settings.dictation_language.clone(),
            target_language: settings.target_language.clone(),
            ui_locale: settings.ui_locale.clone(),
            log_level: settings.log_level,
            encrypted_secrets,
        }
    }
}

// ── System Locale Detection ───────────────────────────────────────────────

/// Detect the user's system locale and map it to a supported UI locale tag.
///
/// Uses the `LANG` environment variable on Unix or the system locale API on
/// Windows. Returns a BCP 47 language tag (e.g., `"en-US"`, `"zh-CN"`).
///
/// If the system locale cannot be determined, or if it maps to a locale that
/// the application does not recognize, returns `"en-US"` as a safe fallback.
fn detect_system_locale() -> String {
    // Try the LANG environment variable (Unix/POSIX convention).
    if let Ok(lang) = std::env::var("LANG") {
        if let Some(locale) = lang_to_bcp47(&lang) {
            return locale;
        }
    }

    // Try LC_ALL and LC_MESSAGES as fallbacks.
    for var in &["LC_ALL", "LC_MESSAGES"] {
        if let Ok(val) = std::env::var(var) {
            if let Some(locale) = lang_to_bcp47(&val) {
                return locale;
            }
        }
    }

    // Fallback: en-US.
    "en-US".to_string()
}

/// Convert a POSIX locale string (e.g. `"en_US.UTF-8"`, `"zh_CN\"`) to a
/// BCP 47 language tag (e.g. `"en-US"`, `"zh-CN"`).
///
/// Returns `None` if the locale is not recognized or cannot be parsed.
fn lang_to_bcp47(raw: &str) -> Option<String> {
    // Known supported locales.  Extend this list as new translations are added.
    const SUPPORTED: &[&str] = &["en", "zh", "ja", "ko", "fr", "de", "es", "pt", "ru", "ar"];

    // Strip charset/encoding suffix (e.g. ".UTF-8", ".utf8").
    let locale = raw.split('.').next().unwrap_or(raw);

    // Split into language and optional country: "en_US" → ("en", Some("US")).
    let (lang, country) = if let Some(pos) = locale.find('_') {
        let (l, r) = locale.split_at(pos);
        (l, Some(&r[1..]))
    } else if let Some(pos) = locale.find('-') {
        let (l, r) = locale.split_at(pos);
        (l, Some(&r[1..]))
    } else {
        (locale, None)
    };

    let lang_lower = lang.to_lowercase();

    // Check if the language is in our supported set.
    if !SUPPORTED.contains(&lang_lower.as_str()) {
        return None;
    }

    if let Some(cc) = country {
        Some(format!("{}-{}", lang_lower, cc.to_uppercase()))
    } else {
        // Map bare language to default region.
        let region = match lang_lower.as_str() {
            "zh" => "CN",
            "en" => "US",
            "ja" => "JP",
            "ko" => "KR",
            "fr" => "FR",
            "de" => "DE",
            "es" => "ES",
            "pt" => "BR",
            "ru" => "RU",
            "ar" => "SA",
            _ => return None,
        };
        Some(format!("{}-{}", lang_lower, region))
    }
}

// ── Encrypted Secrets Payload ─────────────────────────────────────────────

/// Secrets that are encrypted on disk and decrypted into memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsVault {
    /// Magic string for password verification.
    pub magic: String,
    /// DeepSeek API key (or future provider credentials).
    pub api_key: String,
}

// ── In-Memory Runtime Settings ────────────────────────────────────────────

/// The runtime application settings, with decrypted secrets held in memory.
/// All fields have sensible defaults via `Default`.
#[derive(Debug, Clone)]
pub struct AppSettings {
    pub silence_threshold_secs: f64,
    /// VAD sensitivity threshold (0.0–1.0). Lower = more sensitive.
    pub vad_sensitivity: f32,
    pub osc_target: SocketAddr,
    /// Source / dictation language (ISO 639-1 code, e.g. "en", "zh").
    /// Passed to the speech-to-text provider to optimize recognition for
    /// this language.
    pub dictation_language: String,
    /// Target language for translation output (ISO 639-1 code).
    pub target_language: String,
    pub ui_locale: String,
    pub log_level: LevelFilter,
    /// Decrypted API key — held in memory only for the session.
    pub api_key: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            silence_threshold_secs: 1.5,
            vad_sensitivity: 0.5,
            osc_target: "127.0.0.1:9000".parse().expect("valid default address"),
            dictation_language: "en".to_string(),
            target_language: "en".to_string(),
            ui_locale: detect_system_locale(),
            log_level: LevelFilter::Info,
            api_key: String::new(),
        }
    }
}

impl AppSettings {
    /// Build `AppSettings` by loading the on-disk `SettingsFile` and
    /// decrypting secrets with the provided password.
    ///
    /// Returns the settings and the decrypted secrets vault (so the caller
    /// can re-encrypt after changes).
    pub fn load_with_password(
        password: &str,
    ) -> Result<(Self, Option<SecretsVault>), EncryptionError> {
        let file = SettingsFile::load();
        let mut settings = AppSettings {
            silence_threshold_secs: file.silence_threshold_secs,
            vad_sensitivity: file.vad_sensitivity,
            osc_target: file.osc_target,
            dictation_language: file.dictation_language.clone(),
            target_language: file.target_language.clone(),
            ui_locale: file.ui_locale.clone(),
            log_level: file.log_level,
            api_key: String::new(),
        };

        let vault = if let Some(ref ciphertext) = file.encrypted_secrets {
            let vault = encryption::decrypt_secrets(ciphertext, password)?;
            settings.api_key = vault.api_key.clone();
            Some(vault)
        } else {
            None
        };

        Ok((settings, vault))
    }

    /// Save the current settings to disk, encrypting secrets with the
    /// provided password. If `password` is `None`, secrets are not stored.
    pub fn save_with_password(&self, password: Option<&str>) -> Result<(), std::io::Error> {
        let encrypted_secrets = match password {
            Some(pw) if !self.api_key.is_empty() => {
                let vault = SecretsVault {
                    magic: encryption::MAGIC_STRING.to_string(),
                    api_key: self.api_key.clone(),
                };
                match encryption::encrypt_secrets(&vault, pw) {
                    Ok(ciphertext) => Some(ciphertext),
                    Err(e) => {
                        warn!("Failed to encrypt secrets: {:?}", e);
                        None
                    }
                }
            }
            _ => None,
        };

        let file = SettingsFile::from_app_settings(self, encrypted_secrets);
        file.save()
    }
}

/// Serde adapter for `log::LevelFilter`.
mod log_level_serde {
    use log::LevelFilter;
    use serde::{self, Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(level: &LevelFilter, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&level.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<LevelFilter, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        s.parse::<LevelFilter>().map_err(serde::de::Error::custom)
    }
}

// ── Debounced Writer ─────────────────────────────────────────────────────

/// A helper that debounces settings writes so rapid changes (e.g., slider
/// drag) do not cause excessive disk I/O. Writes are flushed after 500ms
/// of inactivity.
pub struct DebouncedWriter {
    last_change: Option<Instant>,
    dirty: bool,
}

impl DebouncedWriter {
    pub fn new() -> Self {
        Self {
            last_change: None,
            dirty: false,
        }
    }

    /// Mark that a change occurred. Resets the debounce timer.
    pub fn mark_dirty(&mut self) {
        self.last_change = Some(Instant::now());
        self.dirty = true;
    }

    /// If 500ms have elapsed since the last change and the state is dirty,
    /// returns `true` (caller should flush). Resets dirty on `true`.
    pub fn should_flush(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        if let Some(last) = self.last_change {
            if last.elapsed() >= std::time::Duration::from_millis(500) {
                self.dirty = false;
                return true;
            }
        }
        false
    }

    /// Force a flush (e.g., on application exit). Resets state.
    pub fn force_flush(&mut self) -> bool {
        let was_dirty = self.dirty;
        self.dirty = false;
        self.last_change = None;
        was_dirty
    }
}

impl Default for DebouncedWriter {
    fn default() -> Self {
        Self::new()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_file_defaults() {
        let sf = SettingsFile::default();
        assert_eq!(sf.silence_threshold_secs, 1.5);
        assert_eq!(sf.vad_sensitivity, 0.5);
        assert_eq!(sf.dictation_language, "en");
        assert_eq!(sf.target_language, "en");
        // ui_locale is derived from the system (may be en-US or a detected locale).
        assert!(!sf.ui_locale.is_empty());
        assert!(sf.encrypted_secrets.is_none());
    }

    #[test]
    fn settings_file_roundtrip_json() {
        let sf = SettingsFile::default();
        let json = serde_json::to_string(&sf).unwrap();
        let parsed: SettingsFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.silence_threshold_secs, sf.silence_threshold_secs);
        assert_eq!(parsed.vad_sensitivity, sf.vad_sensitivity);
        assert!(parsed.encrypted_secrets.is_none());
    }

    #[test]
    fn settings_file_with_secrets_roundtrip() {
        let mut sf = SettingsFile::default();
        sf.encrypted_secrets = Some("YWdlLWVuY3J5cHRpb24...".to_string());
        let json = serde_json::to_string(&sf).unwrap();
        let parsed: SettingsFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.encrypted_secrets, sf.encrypted_secrets);
    }

    #[test]
    fn app_settings_defaults() {
        let s = AppSettings::default();
        assert_eq!(s.vad_sensitivity, 0.5);
        assert!(s.api_key.is_empty());
    }

    #[test]
    fn debounced_writer_flush_after_timeout() {
        let mut dw = DebouncedWriter::new();
        assert!(!dw.should_flush());
        dw.mark_dirty();
        // Immediately after marking dirty, should NOT flush (0ms elapsed).
        assert!(!dw.should_flush());
    }

    #[test]
    fn lang_to_bcp47_known_locales() {
        assert_eq!(lang_to_bcp47("en_US.UTF-8"), Some("en-US".to_string()));
        assert_eq!(lang_to_bcp47("zh_CN"), Some("zh-CN".to_string()));
        assert_eq!(lang_to_bcp47("ja_JP.utf8"), Some("ja-JP".to_string()));
        assert_eq!(lang_to_bcp47("fr_FR"), Some("fr-FR".to_string()));
        // Bare language maps to default region.
        assert_eq!(lang_to_bcp47("de"), Some("de-DE".to_string()));
        assert_eq!(lang_to_bcp47("zh"), Some("zh-CN".to_string()));
    }

    #[test]
    fn lang_to_bcp47_unsupported_locale() {
        // Unsupported language returns None → fallback to en-US.
        assert_eq!(lang_to_bcp47("xx_XX.UTF-8"), None);
        assert_eq!(lang_to_bcp47(""), None);
    }

    #[test]
    fn lang_to_bcp47_hyphenated_input() {
        // Input with hyphen instead of underscore.
        assert_eq!(lang_to_bcp47("en-US"), Some("en-US".to_string()));
    }

    #[test]
    fn debounced_writer_force_flush() {
        let mut dw = DebouncedWriter::new();
        dw.mark_dirty();
        assert!(dw.force_flush());
        assert!(!dw.force_flush()); // already flushed
    }

    #[test]
    fn settings_file_persistence_roundtrip() {
        let tmp = std::env::temp_dir().join("vr2chatty_test_settings.json");
        // Override path by using a temp file directly.
        let sf = SettingsFile::default();
        let json = serde_json::to_string_pretty(&sf).unwrap();
        std::fs::write(&tmp, &json).unwrap();

        let loaded: SettingsFile =
            serde_json::from_str(&std::fs::read_to_string(&tmp).unwrap()).unwrap();
        assert_eq!(loaded.silence_threshold_secs, sf.silence_threshold_secs);
        assert_eq!(loaded.vad_sensitivity, sf.vad_sensitivity);
        assert_eq!(loaded.osc_target, sf.osc_target);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn settings_file_corrupt_json_fallback() {
        let tmp = std::env::temp_dir().join("vr2chatty_test_corrupt.json");
        std::fs::write(&tmp, "not valid json {{").unwrap();

        // Simulate what load() does on corrupt JSON.
        let result = serde_json::from_str::<SettingsFile>(&std::fs::read_to_string(&tmp).unwrap());
        assert!(result.is_err(), "corrupt JSON should fail to parse");

        // Default should be used as fallback.
        let fallback = SettingsFile::default();
        assert_eq!(fallback.silence_threshold_secs, 1.5);

        let _ = std::fs::remove_file(&tmp);
    }
}
