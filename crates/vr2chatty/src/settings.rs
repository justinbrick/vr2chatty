use log::LevelFilter;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Application settings, serializable for future persistence.
///
/// All fields have sensible defaults via [`Default`].
///
/// Note: `api_key` is marked `#[serde(skip)]` — it is held in memory
/// only and intentionally never persisted to disk, per the security
/// requirement that the DeepSeek API key be entered each session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    /// Silence threshold in seconds. When the user stops speaking for
    /// longer than this duration, the buffered audio chunk is finalized
    /// for dictation → translation → OSC send.
    pub silence_threshold_secs: f64,

    /// OSC send target — IP address and port of the VRChat OSC listener.
    pub osc_target: SocketAddr,

    /// Target language for translation (e.g., "ja", "ko", "zh").
    /// The exact format is provider-dependent.
    pub target_language: String,

    /// Preferred UI locale identifier (e.g., "en-US", "ja-JP").
    pub ui_locale: String,

    /// Diagnostic log verbosity level.
    #[serde(with = "log_level_serde")]
    pub log_level: LevelFilter,

    /// DeepSeek API key — held in memory only, never persisted.
    /// Intentionally excluded from serialization/deserialization.
    #[serde(skip, default = "empty_api_key")]
    pub api_key: String,
}

fn empty_api_key() -> String {
    String::new()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            silence_threshold_secs: 1.5,
            osc_target: "127.0.0.1:9000".parse().expect("valid default address"),
            target_language: "en".to_string(),
            ui_locale: "en-US".to_string(),
            log_level: LevelFilter::Info,
            api_key: String::new(),
        }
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
