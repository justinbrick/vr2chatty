// Translation module — Translation provider trait and implementations.
// Stub for M1; trait defined in M4, DeepseekProvider implemented in M4.

pub mod deepseek;

/// Errors that may occur during translation.
#[derive(Debug)]
pub enum TranslationError {
    NotConfigured,
    ApiError(String),
    EmptySource,
    NetworkError(String),
}

/// Common interface for translation providers.
pub trait TranslationProvider: Send + Sync {
    fn translate(&self, source: &str, target_lang: &str) -> Result<String, TranslationError>;
    fn name(&self) -> &str;
    fn is_configured(&self) -> bool;
}
