// Dictation module — Speech-to-Text provider trait and implementations.
// Stub for M1; trait defined in M3, WhisperProvider implemented in M3.

pub mod whisper;

/// Errors that may occur during speech-to-text dictation.
#[derive(Debug)]
pub enum SttError {
    ModelNotLoaded,
    InferenceFailed(String),
    AudioBufferEmpty,
}

/// Common interface for speech-to-text providers.
pub trait SttProvider: Send + Sync {
    /// Transcribe raw PCM audio samples (16 kHz, mono, f32) to text.
    fn transcribe(&self, samples: &[f32]) -> Result<String, SttError>;
    fn name(&self) -> &str;
    fn is_configured(&self) -> bool;
}
