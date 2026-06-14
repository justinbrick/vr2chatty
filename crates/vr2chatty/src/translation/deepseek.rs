// DeepseekProvider — AI translation via the llm crate (Deepseek chat).
//
// Wraps `llm::backends::deepseek::DeepSeek` which implements the
// `ChatProvider` trait. The DeepSeek API is OpenAI-compatible; the
// llm crate handles all HTTP-level concerns.

use super::{TranslationError, TranslationProvider};
use llm::{
    backends::deepseek::DeepSeek,
    chat::{ChatMessage, ChatProvider},
};
use log::{debug, info};
use std::time::Duration;
use tokio::runtime::Handle;

/// Maximum time allowed for a single translation API request.
/// If the async call takes longer than this, the task is killed.
const TRANSLATION_TIMEOUT: Duration = Duration::from_secs(30);

/// System prompt used for all translation requests.
/// This is set once when the API key is configured and never changes.
const TRANSLATION_SYSTEM_PROMPT: &str =
    "You are a professional translator. Translate the user's message \
     into the target language specified in each request. Return ONLY \
     the translated text — no explanations, no notes, no additional \
     commentary. Preserve the original meaning and tone as closely \
     as possible.";

/// A translation provider using the DeepSeek API via the `llm` crate.
///
/// The API key is held in memory only — it is never persisted to disk.
/// The user must enter a valid DeepSeek API key each session before
/// translation can begin. Call [`set_api_key`](DeepseekProvider::set_api_key)
/// to configure the provider.
///
/// The translation prompt is fixed and instructs the model to return
/// only the translated text, with no additional commentary.
pub struct DeepseekProvider {
    /// The underlying DeepSeek client. Created when an API key is set,
    /// dropped when the key is cleared.
    client: Option<DeepSeek>,
    /// The API key, held for display purposes (masked in the UI).
    api_key_set: bool,
    /// The Tokio runtime handle, captured at construction time so
    /// async API calls work from any thread (e.g., the audio pipeline thread).
    runtime: Option<Handle>,
}

impl DeepseekProvider {
    /// Create a new, unconfigured provider.
    ///
    /// Captures the current Tokio runtime handle. If called outside a Tokio
    /// runtime, the handle will be `None` and translation will fail with an
    /// error.
    pub fn new() -> Self {
        let runtime = Handle::try_current().ok();
        if runtime.is_none() {
            log::warn!(
                "DeepseekProvider created outside Tokio runtime — \
                 async API calls will fail"
            );
        }
        Self {
            client: None,
            api_key_set: false,
            runtime,
        }
    }

    /// Set (or replace) the DeepSeek API key. This immediately creates
    /// a new [`DeepSeek`] client with the default model and a 30-second
    /// request timeout. The previous key (if any) is discarded.
    ///
    /// Pass an empty string to clear the key and disable the provider.
    pub fn set_api_key(&mut self, api_key: &str) {
        if api_key.is_empty() {
            self.client = None;
            self.api_key_set = false;
            info!("DeepSeek API key cleared");
            return;
        }

        info!("DeepSeek API key configured");
        let client = DeepSeek::new(
            api_key,
            Some("deepseek-chat".into()),
            Some(4096), // max_tokens — generous for translation output
            Some(0.3),  // temperature — low for deterministic translations
            Some(TRANSLATION_TIMEOUT.as_secs() as u64), // timeout
            Some(TRANSLATION_SYSTEM_PROMPT.into()), // fixed system prompt
        );

        self.client = Some(client);
        self.api_key_set = true;
    }

    /// Returns true if an API key has been set (and thus a client exists).
    pub fn has_api_key(&self) -> bool {
        self.api_key_set
    }
}

impl Default for DeepseekProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl TranslationProvider for DeepseekProvider {
    fn translate(&self, source: &str, target_lang: &str) -> Result<String, TranslationError> {
        let client = self
            .client
            .as_ref()
            .ok_or(TranslationError::NotConfigured)?;

        if source.trim().is_empty() {
            return Err(TranslationError::EmptySource);
        }

        // Build the user message with the target language instruction.
        let user_content = format!("Translate the following text to {target_lang}.\n\n{source}");

        let messages = [ChatMessage::user().content(&user_content).build()];

        debug!(
            "DeepSeek translation request: target={target_lang}, source_len={}",
            source.len()
        );

        // Bridge from synchronous TranslationProvider::translate to the
        // async ChatProvider::chat using the stored Tokio runtime handle.
        let handle = self.runtime.as_ref().ok_or_else(|| {
            TranslationError::ApiError(
                "Tokio runtime not available — cannot make async API call".into(),
            )
        })?;

        let response = handle.block_on(async {
            tokio::time::timeout(TRANSLATION_TIMEOUT, client.chat(&messages)).await
        });

        // Unwrap the two-layer Result: outer is the timeout, inner is the API call.
        let response = match response {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => {
                let msg = e.to_string();
                return Err(
                    if msg.contains("Auth")
                        || msg.contains("auth")
                        || msg.contains("401")
                        || msg.contains("403")
                    {
                        TranslationError::ApiError(
                            "Authentication failed — check your DeepSeek API key".into(),
                        )
                    } else if msg.contains("timeout")
                        || msg.contains("Timeout")
                        || msg.contains("timed out")
                    {
                        TranslationError::NetworkError("DeepSeek API request timed out".into())
                    } else {
                        TranslationError::ApiError(format!("DeepSeek API error: {msg}"))
                    },
                );
            }
            Err(_elapsed) => {
                return Err(TranslationError::NetworkError(
                    "Translation request timed out after 30 seconds".into(),
                ));
            }
        };

        let translated = response.text().ok_or_else(|| {
            TranslationError::ApiError("DeepSeek returned an empty response".into())
        })?;

        let translated = translated.trim().to_string();
        if translated.is_empty() {
            return Err(TranslationError::ApiError(
                "DeepSeek returned an empty translation".into(),
            ));
        }

        debug!("DeepSeek translation result: {} chars", translated.len());
        Ok(translated)
    }

    fn name(&self) -> &str {
        "deepseek"
    }

    fn is_configured(&self) -> bool {
        self.api_key_set
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider with no API key set is not configured and returns
    /// `NotConfigured` on translation.
    #[test]
    fn unconfigured_provider() {
        let provider = DeepseekProvider::new();
        assert!(!provider.is_configured());
        assert!(!provider.has_api_key());
        assert_eq!(provider.name(), "deepseek");

        let result = provider.translate("Hello", "ja");
        assert!(matches!(result, Err(TranslationError::NotConfigured)));
    }

    /// Clearing the API key (empty string) resets the provider to
    /// unconfigured state.
    #[test]
    fn clear_api_key() {
        let mut provider = DeepseekProvider::new();
        provider.set_api_key("sk-test-key");
        assert!(provider.is_configured());
        assert!(provider.has_api_key());

        provider.set_api_key("");
        assert!(!provider.is_configured());
        assert!(!provider.has_api_key());
    }

    /// Translating with an empty source string returns `EmptySource`,
    /// even when the provider is configured.
    #[test]
    fn empty_source_returns_error() {
        let mut provider = DeepseekProvider::new();
        provider.set_api_key("sk-test-key");
        assert!(provider.is_configured());

        // Empty string
        let result = provider.translate("", "ja");
        assert!(matches!(result, Err(TranslationError::EmptySource)));

        // Whitespace-only string
        let result = provider.translate("   ", "ja");
        assert!(matches!(result, Err(TranslationError::EmptySource)));
    }

    /// Setting an API key toggles the configured state.
    #[test]
    fn set_api_key_configures_provider() {
        let mut provider = DeepseekProvider::new();
        assert!(!provider.is_configured());

        provider.set_api_key("sk-test-key");
        assert!(provider.is_configured());
        assert!(provider.has_api_key());
    }

    /// Integration test: performs a real translation via the DeepSeek API.
    ///
    /// This test is skipped when the `DEEPSEEK_API_KEY` environment variable
    /// is not set. Set it to a valid DeepSeek API key to exercise the full
    /// API call path.
    #[test]
    fn translate_via_api() {
        let api_key = match std::env::var("DEEPSEEK_API_KEY") {
            Ok(k) if !k.is_empty() => k,
            _ => {
                eprintln!(
                    "Skipping test: DEEPSEEK_API_KEY environment variable not set. \
                     Set it to a valid DeepSeek API key to run this test."
                );
                return;
            }
        };

        // Need a Tokio runtime for the async chat call.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime");
        let _guard = rt.enter();

        let mut provider = DeepseekProvider::new();
        provider.set_api_key(&api_key);
        assert!(provider.is_configured());

        let result = provider.translate("Hello, how are you?", "ja");
        match result {
            Ok(translated) => {
                assert!(!translated.is_empty(), "translation should not be empty");
                eprintln!("Translated: {translated}");
            }
            Err(TranslationError::NetworkError(e)) => {
                eprintln!("Network error (may be offline): {e}");
            }
            Err(e) => {
                panic!("Unexpected translation error: {e:?}");
            }
        }
    }
}
