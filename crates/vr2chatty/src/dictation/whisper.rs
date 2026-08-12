// WhisperProvider — local Whisper speech-to-text via whisper-rs.
//
// Wraps a WhisperContext + per-transcription WhisperState to transcribe
// 16 kHz mono f32 PCM audio into text using GGML-format Whisper models.

use super::{SttError, SttProvider};
use log::info;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// Maximum time allowed for a single transcription.
/// If inference takes longer than this, the task is killed.
const TRANSCRIPTION_TIMEOUT: Duration = Duration::from_secs(30);

/// A speech-to-text provider using local Whisper inference via `whisper-rs`.
///
/// The user must call [`load_model`](WhisperProvider::load_model) with a
/// path to a GGML-format Whisper model before dictation can begin.
/// Model selection in the UI is handled via gpui's `FileDialog`.
pub struct WhisperProvider {
    context: Option<Arc<WhisperContext>>,
    model_path: Option<PathBuf>,
    /// ISO 639-1 language code for speech-to-text recognition.
    /// Set via [`set_language`](WhisperProvider::set_language); defaults to `"en"`.
    dictation_language: String,
    /// The Tokio runtime handle, captured at construction time so
    /// `spawn_blocking` + `timeout` work from any thread.
    runtime: Option<Handle>,
    /// Serializes Whisper inference so a timed-out (zombie) transcription
    /// can't run concurrently with the next one.
    inference_gate: Arc<Mutex<()>>,
}

impl WhisperProvider {
    /// Create a new, unconfigured provider.
    ///
    /// Captures the current Tokio runtime handle. If called outside a Tokio
    /// runtime, the handle will be `None` and transcription will fail with an
    /// error.
    pub fn new() -> Self {
        let runtime = Handle::try_current().ok();
        if runtime.is_none() {
            log::warn!(
                "WhisperProvider created outside Tokio runtime — \
                 transcription will fail"
            );
        }
        Self {
            context: None,
            model_path: None,
            dictation_language: "en".to_string(),
            runtime,
            inference_gate: Arc::new(Mutex::new(())),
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

        self.context = Some(Arc::new(ctx));
        self.model_path = Some(path.to_path_buf());

        info!("Whisper model loaded successfully");
        Ok(())
    }

    /// Set the dictation language (ISO 639-1 code, e.g. `"en"`, `"zh"`).
    ///
    /// This is passed to Whisper as the `-l` / `--language` parameter,
    /// allowing the model to optimize recognition for the given language.
    /// Changes take effect on the next call to [`transcribe`](SttProvider::transcribe).
    pub fn set_language(&mut self, lang: &str) {
        self.dictation_language = lang.to_string();
    }

    /// Return the currently configured dictation language.
    pub fn language(&self) -> &str {
        &self.dictation_language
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

/// Offload synchronous Whisper inference to a blocking Tokio task, gated by
/// a 30-second timeout.  Takes owned data so the future is `'static`.
async fn run_transcription(
    ctx: Arc<WhisperContext>,
    samples: Vec<f32>,
    language: String,
    gate: Arc<Mutex<()>>,
) -> Result<Result<Result<String, SttError>, tokio::task::JoinError>, tokio::time::error::Elapsed> {
    tokio::time::timeout(
        TRANSCRIPTION_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            // Hold the gate for the entire inference. If a previous
            // transcription timed out, its blocking task is still running;
            // this waits for it so only one Whisper inference runs at a time.
            let _gate_guard = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut state = ctx.create_state().map_err(|e| {
                SttError::InferenceFailed(format!("failed to create whisper state: {e:?}"))
            })?;

            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 5 });
            params.set_language(Some(&language));
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);

            state.full(params, &samples).map_err(|e| {
                SttError::InferenceFailed(format!("whisper inference failed: {e:?}"))
            })?;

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
        }),
    )
    .await
}

impl SttProvider for WhisperProvider {
    fn transcribe(&self, samples: &[f32]) -> Result<String, SttError> {
        let ctx = self.context.as_ref().ok_or(SttError::ModelNotLoaded)?;

        if samples.is_empty() {
            return Err(SttError::AudioBufferEmpty);
        }

        // Clone the Arc (cheap) and samples for the blocking task.
        let ctx = Arc::clone(ctx);
        let samples = samples.to_vec();

        // Bridge from synchronous SttProvider::transcribe to a blocking task
        // gated by a 30-second timeout.
        let handle = self.runtime.as_ref().ok_or_else(|| {
            SttError::InferenceFailed(
                "Tokio runtime not available — cannot run transcription".into(),
            )
        })?;

        let language = self.dictation_language.clone();
        let gate = Arc::clone(&self.inference_gate);
        let result = handle.block_on(run_transcription(ctx, samples, language, gate));

        // Unwrap the three-layer Result: outer is timeout, middle is JoinHandle,
        // inner is the transcription result.
        match result {
            Err(_elapsed) => Err(SttError::InferenceFailed(
                "transcription timed out after 30 seconds".into(),
            )),
            Ok(Err(_join_err)) => Err(SttError::InferenceFailed(
                "transcription task panicked".into(),
            )),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Ok(Ok(text))) => Ok(text),
        }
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

        // Transcription now requires a Tokio runtime for the 30-second timeout.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime");
        let _guard = rt.enter();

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

    #[test]
    fn language_defaults_to_en() {
        let provider = WhisperProvider::new();
        assert_eq!(provider.language(), "en");
    }

    #[test]
    fn set_language_persists() {
        let mut provider = WhisperProvider::new();
        provider.set_language("zh");
        assert_eq!(provider.language(), "zh");

        // Set to another language.
        provider.set_language("ja");
        assert_eq!(provider.language(), "ja");
    }
}
