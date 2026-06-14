---
name: vr2chatty-rs
title: VR2Chatty Rust Implementation
description: A Rust desktop application using gpui for UI, whisper-rs for speech-to-text dictation, the llm crate (Deepseek provider) for translation, fluent-rs for localization, and raw OSC encoding for VRChat chatbox integration.
tags:
- rust
- gpui
- whisper
- llm
- osc
- desktop
- fluent
version: 0.1.0
spec: ../../spec/vr2chatty/spec.md
location: ../../crates/vr2chatty
references: []
dependencies: []
---

# Implementation — VR2Chatty (Rust)

A Rust desktop application that realizes the [VR2Chatty specification](../spec/vr2chatty/spec.md). It captures microphone audio, runs local speech-to-text via `whisper-rs`, translates the transcript via the `llm` crate (Deepseek provider), and sends the result to the VRChat chatbox over OSC. The UI is built with `gpui` and localized through Project Fluent (`fluent-rs`).

## Overview

This implementation targets the full [VR2Chatty specification](../spec/vr2chatty/spec.md) on Linux and Windows. Key design choices:

- **Single STT provider**: Only `whisper-rs` (local Whisper inference, batch mode) is supported in this version, satisfying [Concept: Speech-to-Text](../spec/vr2chatty/spec.md#concept-speech-to-text)'s requirement for at least one provider. Batch inference is used rather than streaming: each completed audio chunk is transcribed in full.
- **Single translation provider**: Only the Deepseek provider via the `llm` crate, satisfying [Concept: Translation](../spec/vr2chatty/spec.md#concept-translation)'s requirement for at least one provider. The Deepseek API key is entered manually each session and intentionally not persisted, as directed. The translation prompt is fixed (not user-customizable).
- **Chunked pipeline with silence threshold**: Audio is continuously captured, buffered into chunks delimited by a configurable silence threshold, then each chunk flows through dictation → translation → display → OSC send. This realizes [Concept: Send Delay](../spec/vr2chatty/spec.md#concept-send-delay).
- **gpui UI**: GPU-accelerated, cross-platform UI framework (used by the Zed editor). Provides the desktop window, settings controls, and text display panel per [Concept: Text Display](../spec/vr2chatty/spec.md#concept-text-display).
- **Fluent localization**: `.ftl` files loaded by `fluent-rs`, realizing [Concept: UI Localization](../spec/vr2chatty/spec.md#concept-ui-localization).

## References

This implementation has no downstream references. It is the sole implementation of the governing specification.

## Implementation Details

### Code Location

The implementation lives at `crates/vr2chatty/` in the workspace root as a standard Rust Cargo project:

```
crates/vr2chatty/
├── Cargo.toml
├── src/
│   ├── main.rs              # Entry point, gpui app initialization
│   ├── audio.rs             # Microphone capture (cpal) + resampling to 16 kHz mono
│   ├── dictation/
│   │   ├── mod.rs           # SttProvider trait
│   │   └── whisper.rs       # WhisperProvider implementation
│   ├── translation/
│   │   ├── mod.rs           # TranslationProvider trait
│   │   └── deepseek.rs      # DeepseekProvider implementation
│   ├── osc.rs               # OSC client (rosc)
│   ├── pipeline.rs          # Chunked pipeline orchestrator
│   ├── settings.rs          # Application settings
│   ├── ui/
│   │   ├── mod.rs           # gpui views, actions, app state
│   │   ├── settings_panel.rs
│   │   └── display_panel.rs
│   └── i18n/
│       ├── mod.rs           # Fluent loader
│       ├── en-US.ftl        # Default (English) locale
│       └── README.md        # Contributor guide for localization
└── tests/
    └── pipeline_integration.rs  # 14 integration tests (mock providers + real OSC)
```

Build prerequisites: Rust **nightly** toolchain (pinned via `rust-toolchain.toml`), platform audio libraries (ALSA on Linux, WASAPI on Windows), `cmake` and `libclang-dev` (for `whisper-rs`). See [API Stability & Fallback Revisions](#api-stability--fallback-revisions) for reproducible build pins.

### Libraries

| Crate | Role | Constraint |
|---|---|---|
| `gpui` | GPU-accelerated UI framework | Cross-platform (Linux, Windows); provides windowing, rendering, input handling. Latest git is used by default; **stable fallback: rev `138139f`** (pinned in `Cargo.toml` with `rev = "138139f"`). |
| `gpui_platform` | Platform backend for gpui | Shared version pin with `gpui`. Latest git by default; **stable fallback: rev `138139f`** (same as `gpui`). Enables `wayland` + `font-kit` features. |
| `gpui-component` | Pre-built UI component library | Buttons, inputs, labels, theme system, and layout primitives on top of `gpui`. Latest git is used by default; **stable fallback: rev `ca85b55`** (pinned in `Cargo.toml` with `rev = "ca85b55"`). |
| `whisper-rs` | Local Whisper speech-to-text inference | GGML-format models only; user selects model file via filesystem browser per spec `!group.speech-to-text-provider.interface` |
| `llm` | LLM abstraction; Deepseek chat provider | Deepseek only for this version; API key entered per session, not persisted |
| `fluent` / `fluent-bundle` | Fluent localization system | `.ftl` files; `fluent-bundle` 0.16 uses `FluentArgs` for `format_pattern`; `unic-langid-macros` for the `langid!` macro |
| `rosc` | OSC 1.0 encoding and UDP transport | Sends to `/chatbox/input`; configurable target address |
| `cpal` | Cross-platform audio capture | Microphone input as raw PCM samples |
| `rubato` | Async sample rate converter | Declared dependency; audio resampling currently uses linear interpolation instead (see [Implementation Notes](#implementation-notes)) |
| `earshot` | Voice activity detection | Delimits speech/silence chunks in the pipeline; replaces simple RMS amplitude thresholding |
| `tokio` | Async runtime | Required by `llm` and OSC networking; single-threaded runtime sufficient |
| `log` + `env_logger` | Diagnostic logging | Configurable verbosity per spec `!group.platform-compatibility` diagnostic constraint |
| `serde` + `serde_json` | Settings serialization | Silence threshold, OSC target, target language, locale preference |

## Concept & Entity Breakdown

### Concept: [Platform Compatibility](../spec/vr2chatty/spec.md#concept-platform-compatibility)

`gpui` provides cross-platform GPU rendering and windowing, targeting both Linux (X11/Wayland via blade) and Windows (DirectX). The application uses `cpal` for platform-agnostic audio capture. No elevated privileges are required.

- Rust `std::process::exit` codes differentiate normal shutdown (0) from unrecoverable errors (1).
- Diagnostic logging via `log` crate: provider selection, translation latency, and OSC send status are logged at `INFO` level by default, with `RUST_LOG=debug` exposing detailed traces.

#### API Signatures

```rust
// src/settings.rs
pub struct AppSettings {
    pub silence_threshold_secs: f64,
    pub osc_target: std::net::SocketAddr,
    pub target_language: String,
    pub ui_locale: String,
    pub log_level: log::LevelFilter,
}

impl Default for AppSettings {
    fn default() -> Self { /* silence_threshold_secs: 1.5, osc_target: 127.0.0.1:9000, ... */ }
}
```

### Concept: [OSC Messaging](../spec/vr2chatty/spec.md#concept-osc-messaging)

The `OscClient` wraps `rosc::OscSender`. It is constructed with a `SocketAddr` (default `127.0.0.1:9000`) and encodes the translated text as a single OSC string argument to `/chatbox/input`.

- OSC message format: `/chatbox/input ,s "translated text"`
- Connection errors are caught as `std::io::Error`; the caller receives an `OscSendResult` enum so the UI can indicate non-delivery.

#### API Signatures

```rust
// src/osc.rs
pub struct OscClient {
    sender: rosc::OscSender,
    target: std::net::SocketAddr,
}

pub enum OscSendResult {
    Delivered,
    Unreachable { reason: String },
    Skipped, // empty transcript or translation failure
}

impl OscClient {
    pub fn new(target: std::net::SocketAddr) -> Self;
    pub fn send_chatbox(&self, text: &str) -> OscSendResult;
    pub fn update_target(&mut self, new_target: std::net::SocketAddr);
}
```

### Concept: [Speech-to-Text](../spec/vr2chatty/spec.md#concept-speech-to-text)

Only `whisper-rs` is implemented. The user MUST configure a Whisper model file before dictation begins. The model file is selected via a native file-picker dialog (gpui `FileDialog`). Model format support is constrained to GGML. Inference uses batch mode: each finalized audio chunk is transcribed in full rather than streamed incrementally.

#### API Signatures

```rust
// src/dictation/mod.rs
pub trait SttProvider: Send + Sync {
    /// Transcribe raw PCM audio samples (16 kHz, mono, f32) to text.
    fn transcribe(&self, samples: &[f32]) -> Result<String, SttError>;
    fn name(&self) -> &str;
    fn is_configured(&self) -> bool;
}

#[derive(Debug)]
pub enum SttError {
    ModelNotLoaded,
    InferenceFailed(String),
    AudioBufferEmpty,
}
```

### Concept: [Translation](../spec/vr2chatty/spec.md#concept-translation)

Only the Deepseek provider via `llm` is implemented. Translation occurs only after a non-empty transcript is produced. The Deepseek API key is collected from a settings UI field each session and held in memory only (no filesystem persistence).

#### API Signatures

```rust
// src/translation/mod.rs
pub trait TranslationProvider: Send + Sync {
    fn translate(&self, source: &str, target_lang: &str) -> Result<String, TranslationError>;
    fn name(&self) -> &str;
    fn is_configured(&self) -> bool;
}

#[derive(Debug)]
pub enum TranslationError {
    NotConfigured,
    ApiError(String),
    EmptySource,
    NetworkError(String),
}
```

### Concept: [Send Delay](../spec/vr2chatty/spec.md#concept-send-delay)

Implemented in `src/pipeline.rs` as the `ChunkedPipeline`. Audio samples are fed continuously. The `earshot` crate performs voice activity detection: when the user stops speaking for longer than the configured silence threshold, the accumulated audio chunk is finalized and passed through dictation → translation → display → OSC send.

- Default silence threshold: 1.5 s.
- The threshold is exposed as a seconds-format numeric input in the settings panel.
- Continuous speech without pausing produces a single large chunk; the pipeline SHOULD handle this without data loss.

#### API Signatures

```rust
// src/pipeline.rs
pub struct ChunkedPipeline {
    stt: Box<dyn SttProvider>,
    translator: Box<dyn TranslationProvider>,
    osc: OscClient,
    audio_buffer: Vec<f32>,
    silence_duration: std::time::Duration,
    last_speech_time: Option<std::time::Instant>,
    state: PipelineState,
}

pub enum PipelineEvent {
    ChunkFinalized {
        translated: String,
        source: String,
        osc_result: OscSendResult,
    },
    TranslationFailed {
        source: String,
        error: String,
    },
    SttFailed {
        error: String,
    },
}

impl ChunkedPipeline {
    pub fn new(/* ... */) -> Self;
    /// Feed raw PCM samples. Returns events when a chunk is finalized.
    pub fn feed_audio(&mut self, samples: &[f32]) -> Vec<PipelineEvent>;
    pub fn set_silence_threshold(&mut self, secs: f64);
    pub fn update_stt(&mut self, provider: Box<dyn SttProvider>);
    pub fn update_translator(&mut self, provider: Box<dyn TranslationProvider>);
    pub fn update_osc_target(&mut self, target: std::net::SocketAddr);
}
```

### Concept: [Text Display](../spec/vr2chatty/spec.md#concept-text-display)

The gpui `DisplayPanel` view renders two text regions stacked vertically: the translated text on top (bold, larger font) and the source text below (regular weight, smaller font, muted color). A label prefixes each region ("Translated" / "Source"). On translation failure, an error badge replaces the translated text area, and the previous successful translation remains visible below it.

#### API Signatures

```rust
// src/ui/display_panel.rs
pub struct DisplayPanel {
    translated_text: SharedString,
    source_text: SharedString,
    error_message: Option<SharedString>,
    last_successful_translation: Option<SharedString>,
    // gpui focus handle, etc.
}

impl DisplayPanel {
    pub fn update_chunk(&mut self, translated: &str, source: &str);
    pub fn show_error(&mut self, error: &str, source: &str);
    pub fn clear_error(&mut self);
}
```

### Concept: [UI Localization](../spec/vr2chatty/spec.md#concept-ui-localization)

Localization uses Fluent `.ftl` files loaded by `fluent-rs`. The default locale is `en-US`. Additional locales are added as `i18n/{locale}.ftl` files. The locale is selectable at runtime from a dropdown in the settings panel.

- `fluent-bundle` resolves messages at runtime.
- Missing keys fall back to the `en-US` bundle (hardcoded as the default).
- A `i18n/README.md` documents the `.ftl` format and contributor workflow (MUST per spec).

#### API Signatures

```rust
// src/i18n/mod.rs
pub struct Localization {
    bundles: HashMap<String, FluentBundle<FluentResource>>,
    current_locale: String,
    fallback_locale: String, // "en-US"
}

impl Localization {
    pub fn load(i18n_dir: &std::path::Path) -> Result<Self, I18nError>;
    pub fn get(&self, key: &str) -> Option<String>;
    pub fn get_with_args(&self, key: &str, args: &HashMap<&str, FluentValue>) -> Option<String>;
    pub fn set_locale(&mut self, locale: &str);
    pub fn available_locales(&self) -> Vec<&str>;
}
```

#### Data Model

```fluent
# i18n/en-US.ftl (example keys)
app-title = VR2Chatty
settings-silence-threshold = Silence Threshold (seconds)
settings-osc-target = OSC Target
settings-target-language = Target Language
settings-ui-locale = UI Language
settings-stt-provider = Dictation Provider
settings-stt-model = Whisper Model
settings-translation-provider = Translation Provider
settings-api-key = Deepseek API Key
display-translated-label = Translated
display-source-label = Source
display-error-translation = Translation failed
display-error-osc = VRChat unreachable
display-error-stt = Dictation failed
```

### Entity: [Speech-to-Text Provider](../spec/vr2chatty/spec.md#entity-speech-to-text-provider)

`WhisperProvider` implements `SttProvider` using `whisper-rs`. It wraps a `whisper_rs::WhisperContext` loaded from a GGML model file selected by the user. The user can switch providers mid-session (though only one provider exists currently, the trait and UI affordance are present for future extensibility). If a switch occurs during an in-flight chunk, the pipeline completes the chunk with the previous provider instance before swapping.

#### Data Model

```rust
// src/dictation/whisper.rs
pub struct WhisperProvider {
    context: Option<whisper_rs::WhisperContext>,
    model_path: Option<std::path::PathBuf>,
    configured: bool,
}

impl SttProvider for WhisperProvider { /* ... */ }
```

### Entity: [Translation Provider](../spec/vr2chatty/spec.md#entity-translation-provider)

`DeepseekProvider` implements `TranslationProvider` using the `llm` crate's Deepseek chat model. The API key is held as an in-memory `String` and cleared on application exit. The provider uses a system prompt instructing the model to translate the input text into the target language and return only the translated text.

#### Data Model

```rust
// src/translation/deepseek.rs
pub struct DeepseekProvider {
    api_key: Option<String>, // never persisted to disk
    configured: bool,
}

impl TranslationProvider for DeepseekProvider {
    fn translate(&self, source: &str, target_lang: &str) -> Result<String, TranslationError> {
        // Construct prompt: "Translate the following text to {target_lang}. Return only the translation.\n\n{source}"
        // Call llm crate Deepseek chat completion
    }
    // ...
}
```

### Entity: [OSC Client](../spec/vr2chatty/spec.md#entity-osc-client)

`OscClient` sends UDP datagrams via `rosc`. It returns `OscSendResult::Unreachable` on `std::io::Error` (connection refused, timeout) so the UI can surface a non-delivery indicator. It returns `OscSendResult::Skipped` when called with an empty or whitespace-only string, per spec `!group.osc-client.behavior`.

### Entity: [Localization Bundle](../spec/vr2chatty/spec.md#entity-localization-bundle)

Each locale is a single `.ftl` file in `src/i18n/`. At startup, `Localization::load` reads all `.ftl` files, validates that required keys (defined in `en-US.ftl`) are present in each, and logs warnings for missing keys per spec `!group.localization-bundle.structure`.

## Implementation Notes

### Audio Resampling

Audio capture resampling uses **linear interpolation** rather than the `rubato` crate. rubato's fixed-chunk-size API requires structured frame-by-frame processing that is difficult to manage across the cpal callback boundary. Linear resampling is adequate for speech-to-text quality requirements. The `rubato` dependency remains declared in `Cargo.toml` for potential future integration.

### Translation Provider (`llm` crate)

- The `llm` crate's `ChatRole` enum has only `User` and `Assistant` (no `System`). The system prompt is passed via `DeepSeekConfig.system` at client construction time. The target language instruction is embedded in the user message.
- `ChatProvider::chat` is async; `TranslationProvider::translate` bridges back to sync via `tokio::runtime::Handle::try_current().block_on()`. The caller must ensure a Tokio runtime is active.
- The translation system prompt is a fixed constant (`TRANSLATION_SYSTEM_PROMPT`), not user-customizable in v1.
- The API key field is annotated `#[serde(skip, default)]` — held in memory only, never persisted to disk.

### Pipeline

- `earshot`'s neural VAD requires real speech recordings for reliable voice detection; synthetic test signals do not reliably trigger it. A `force_finalize` method is available for testing to bypass VAD while exercising the full STT → translation → OSC pipeline.
- A `src/lib.rs` exposes public modules (dictation, osc, pipeline, translation) as a library target, enabling integration tests to import from the crate.
- Max chunk duration: 60 s with automatic force-finalization to prevent unbounded memory growth during continuous speech.

### UI Architecture

- The UI uses a **page-based navigation** model: the `CurrentPage` enum tracks whether the user is on `Main` (display panel + history) or `Settings` (settings form).
- **Main page**: title bar with pipeline status and a `⚙ Settings` button, followed by the full-width display panel (current translation, OSC status, source text, and scrollable history list).
- **Settings page**: a `← Back` button returns to the main page; the full settings form scrolls below (silence threshold, OSC target, target language, API key, UI locale, provider status, model file management, and dictation start/stop).
- Page transitions are driven by `cx.listener` click handlers that set `self.current_page` and call `cx.notify()`.
- The `poll_events_and_dialogs` helper runs in every render cycle regardless of page, ensuring pipeline events and file dialog results are always processed.
- Display components live in `ui/display_panel.rs` (current translation, OSC status, source text, history list) and `ui/history.rs` (scrollable last-5-entries list).
- Text input fields use a focused-field approach: an `ActiveField` enum tracks which field has keyboard focus, `on_key_down` captures keystrokes, and `on_click` sets focus. Enter/Escape defocus and apply the field value.
- File dialogs use gpui's `prompt_for_paths` with `oneshot::Receiver` polling in the render loop to avoid async lifetime issues.
- Pipeline events are sent from the audio processing thread via `mpsc::sync_channel` to the UI, polled in `render()` with `try_recv`.

### API Stability & Fallback Revisions

The gpui ecosystem (gpui, gpui-component) is under active development and breaking API changes are
common. To ensure reproducible builds, the following git revisions are known-good stable fallbacks:

| Crate | Stable Fallback Rev | Pin in `Cargo.toml` |
|---|---|---|
| `gpui` | `138139f` | `gpui = { git = "https://github.com/zed-industries/zed", rev = "138139f" }` |
| `gpui_platform` | `138139f` | `gpui_platform = { git = "https://github.com/zed-industries/zed", rev = "138139f", features = ["wayland", "font-kit"] }` |
| `gpui-component` | `ca85b55` | `gpui-component = { git = "https://github.com/longbridge/gpui-component", rev = "ca85b55" }` |

When the default (latest git) dependencies introduce API changes that break the build, pin these
crates to the fallback revisions above. The `gpui` and `gpui_platform` revisions must always match
since they share the same repository. Note that `gpui` at `138139f` requires the Rust **nightly**
toolchain (pinned in `rust-toolchain.toml`).

### Testing

- 14 integration tests in `tests/pipeline_integration.rs`: mock STT/translation providers with a real UDP listener for OSC verification.
- The `load_model_and_transcribe` test is conditional on the `WHISPER_MODEL_PATH` environment variable (when unset, passes trivially; when set, runs full whisper inference).
- A `.vscode/launch.json` (CodeLLDB) loads `.env` automatically during debugging and test runs.

### CI/CD

- `.github/workflows/ci.yml`: Runs on push/PR to `main` — build, test, clippy, and rustfmt on both Linux and Windows.
- `.github/workflows/release.yml`: Triggered on `v*` tags — builds release binaries for Linux and Windows and publishes them as GitHub Release artifacts.

## Operational Notes

- **Build**: `cargo build --release`. On Linux, ensure `libasound2-dev` is installed. On Windows, WASAPI is available by default.
- **Run**: `cargo run --release`. The gpui window opens; configure providers and settings before starting dictation.
- **Whisper model**: The user must download a GGML-format Whisper model (e.g., `ggml-base.en.bin`) and select it via the file picker.
- **Deepseek API key**: Obtained from [platform.deepseek.com](https://platform.deepseek.com). Entered in the settings panel each session; cleared from memory on exit.
- **OSC target**: Default `127.0.0.1:9000`. VRChat must be running with OSC enabled.
- **Logging**: Set `RUST_LOG=info` for operational logs; `RUST_LOG=debug` for verbose traces including raw OSC payloads and translation latency.
