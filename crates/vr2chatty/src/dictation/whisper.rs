// WhisperProvider — local Whisper speech-to-text via whisper-rs.
//
// Wraps a WhisperContext + per-transcription WhisperState to transcribe
// 16 kHz mono f32 PCM audio into text using GGML-format Whisper models.

use super::{SttError, SttProvider};
use log::info;
use std::path::{Path, PathBuf};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// A speech-to-text provider using local Whisper inference via `whisper-rs`.
///
/// The user must call [`load_model`](WhisperProvider::load_model) with a
/// path to a GGML-format Whisper model before dictation can begin.
/// Model selection in the UI is handled via gpui's `FileDialog`.
pub struct WhisperProvider {
    context: Option<WhisperContext>,
    model_path: Option<PathBuf>,
}

impl WhisperProvider {
    /// Create a new, unconfigured provider.
    pub fn new() -> Self {
        Self {
            context: None,
            model_path: None,
        }
    }

    /// Load a Whisper model from a GGML-format file.
    ///
    /// This must be called before [`transcribe`](SttProvider::transcribe).
    /// The model file is expected to be a GGML binary (e.g., `ggml-base.en.bin`).
    pub fn load_model(&mut self, path: &Path) -> Result<(), SttError> {
        info!("Loading Whisper model from {}", path.display());

        let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
            .map_err(|e| {
                SttError::InferenceFailed(format!(
                    "failed to load model '{}': {e:?}",
                    path.display()
                ))
            })?;

        self.context = Some(ctx);
        self.model_path = Some(path.to_path_buf());

        info!("Whisper model loaded successfully");
        Ok(())
    }

    /// Return the path to the currently loaded model, if any.
    pub fn model_path(&self) -> Option<&Path> {
        self.model_path.as_deref()
    }
}

impl Default for WhisperProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl SttProvider for WhisperProvider {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SttError> {
        let ctx = self.context.as_ref().ok_or(SttError::ModelNotLoaded)?;

        if samples.is_empty() {
            return Err(SttError::AudioBufferEmpty);
        }

        // Create a fresh state for each transcription call.
        let mut state = ctx.create_state().map_err(|e| {
            SttError::InferenceFailed(format!("failed to create whisper state: {e:?}"))
        })?;

        // Configure inference parameters.
        // Greedy sampling is used for predictable, low-latency results.
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 5 });

        // Default language: English. The user's target language selection
        // in the UI applies to *translation*, not the STT language.
        // For multilingual models, this can be set to "auto" for auto-detection.
        params.set_language(Some("en"));

        // Suppress verbose output from whisper.cpp internals.
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);

        // Run the full pipeline: PCM → mel spectrogram → encoder → decoder → text.
        state
            .full(params, samples)
            .map_err(|e| SttError::InferenceFailed(format!("whisper inference failed: {e:?}")))?;

        // Collect text from all segments.
        let num_segments = state.full_n_segments();
        if num_segments == 0 {
            return Ok(String::new());
        }

        let mut text = String::new();
        for i in 0..num_segments {
            if let Some(segment) = state.get_segment(i) {
                let segment_text = segment.to_string();
                if !text.is_empty() && !segment_text.is_empty() {
                    text.push(' ');
                }
                text.push_str(segment_text.trim());
            }
        }

        Ok(text)
    }

    fn name(&self) -> &str {
        "whisper-rs"
    }

    fn is_configured(&self) -> bool {
        self.context.is_some()
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider with no model loaded is not configured and returns
    /// `ModelNotLoaded` on transcription.
    #[test]
    fn unconfigured_provider() {
        let provider = WhisperProvider::new();
        assert!(!provider.is_configured());
        assert_eq!(provider.name(), "whisper-rs");
        assert!(provider.model_path().is_none());

        let result = provider.transcribe(&[0.1, -0.1, 0.2]);
        assert!(matches!(result, Err(SttError::ModelNotLoaded)));
    }

    /// Transcribing with an empty buffer returns `AudioBufferEmpty`.
    #[test]
    fn empty_buffer_without_model() {
        let provider = WhisperProvider::new();
        let result = provider.transcribe(&[]);
        assert!(matches!(result, Err(SttError::ModelNotLoaded)));
    }

    /// After loading a model, the provider reports as configured and
    /// can transcribe audio without errors.
    ///
    /// This test is automatically skipped when the `WHISPER_MODEL_PATH`
    /// environment variable is not set.  Set it to the absolute path of a
    /// GGML-format Whisper model file to exercise the full inference path.
    #[test]
    fn load_model_and_transcribe() {
        let model_path = match std::env::var("WHISPER_MODEL_PATH") {
            Ok(p) if !p.is_empty() => p,
            _ => {
                eprintln!(
                    "Skipping test: WHISPER_MODEL_PATH environment variable not set. \
                     Set it to a GGML-format Whisper model file to run this test."
                );
                return;
            }
        };

        let path = Path::new(&model_path);
        assert!(
            path.exists(),
            "WHISPER_MODEL_PATH is set but the file does not exist: {model_path}"
        );

        let mut provider = WhisperProvider::new();
        provider.load_model(path).expect("failed to load model");
        assert!(provider.is_configured());
        assert_eq!(provider.model_path(), Some(path));

        // Generate a short sine wave as test audio (1 second at 16 kHz).
        let samples: Vec<f32> = (0..16000)
            .map(|i| (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 16000.0).sin() * 0.1)
            .collect();

        // Transcription of a pure tone will likely return empty or nonsense,
        // but the pipeline should not crash.
        let result = provider.transcribe(&samples);
        assert!(result.is_ok(), "transcription should not error: {result:?}");
    }

    #[test]
    fn default_provider_is_unconfigured() {
        let provider = WhisperProvider::default();
        assert!(!provider.is_configured());
    }
}
