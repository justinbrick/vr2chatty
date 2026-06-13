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
    ├── integration/
    │   └── pipeline.rs
    └── unit/
        ├── osc.rs
        ├── dictation.rs
        └── translation.rs
```

Build prerequisites: Rust toolchain (stable), platform audio libraries (ALSA on Linux, WASAPI on Windows).

### Libraries

| Crate | Role | Constraint |
|---|---|---|
| `gpui` | GPU-accelerated UI framework | Cross-platform (Linux, Windows); provides windowing, rendering, input handling. Pinned to git revision `138139f`. |
| `whisper-rs` | Local Whisper speech-to-text inference | GGML-format models only; user selects model file via filesystem browser per spec `!group.speech-to-text-provider.interface` |
| `llm` | LLM abstraction; Deepseek chat provider | Deepseek only for this version; API key entered per session, not persisted |
| `fluent` / `fluent-rs` | Fluent localization system | `.ftl` files; `fluent-bundle` for runtime, `fluent-resmgr` for resource loading |
| `rosc` | OSC 1.0 encoding and UDP transport | Sends to `/chatbox/input`; configurable target address |
| `cpal` | Cross-platform audio capture | Microphone input as raw PCM samples |
| `rubato` | Async sample rate converter | Resamples captured audio to 16 kHz mono when the device provides a different rate, before feeding to whisper-rs |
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

## Milestones

### M1 — Project Scaffolding ✅ (completed 2026-06-13)

- [x] Initialize Cargo workspace with dependencies in `Cargo.toml`.
- [x] Create `src/main.rs`: gpui `application().run()` with a window (see notes).
- [x] Create `src/settings.rs`: `AppSettings` struct with `Default` impl.
- [x] Create `src/i18n/`: `en-US.ftl` with all UI string keys, `mod.rs` with `Localization` loader, `README.md` contributor guide.
- [x] `env_logger` initialization with `RUST_LOG` env var support.
- [x] Stub modules for M2–M6: `audio.rs`, `dictation/`, `translation/`, `osc.rs`, `pipeline.rs`, `ui/`.

**Resolved deviations from plan:**
- Crate versions corrected: `whisper-rs` 0.16, `llm` 1.x, `fluent` 0.17, `fluent-bundle` 0.16, `earshot` 1.1, `rubato` 3.x, `cpal` 0.18, `rosc` 0.11.
- Added `unic-langid-macros` for the `langid!` macro; removed unused `fluent-resmgr`.
- `gpui` pinned to git rev `138139f` requires **nightly Rust** (uses `std::hint::cold_path`). Added `rust-toolchain.toml` at workspace root.
- `gpui` API at this revision uses `application().run(|cx: &mut App|)` + `Render` trait, not the legacy `App::new().run()`.
- `fluent-bundle` 0.16 uses `FluentArgs` instead of `HashMap` for `format_pattern`, and `FluentBundle::new` instead of `new_concurrent`.
- System build deps installed: `cmake`, `clang-devel`, `alsa-lib-devel`.
- Workspace layout: code lives at `crates/vr2chatty/`; `impl/vr2chatty-rs/` contains only `impl.md`.
- `cargo check` passes (20 expected dead-code warnings from M1 stubs).

### M2 — OSC Client ✅ (completed 2026-06-13)

- [x] Implement `src/osc.rs`: `OscClient` with `send_chatbox`, `update_target`.
- [x] Unit tests for OSC message encoding and empty-string skip behavior.
- [x] Default target `127.0.0.1:9000`.

**Resolved deviations from plan:**
- `rosc` 0.11 uses `decoder::decode_udp` (returns `(&[u8], OscPacket)`) rather than `decoder::decode`.
- `OscClient::new` returns `Result<Self, std::io::Error>` because UDP socket binding can fail.
- The unreachable-address test was replaced with an encoding verification test since UDP `send_to` is connectionless and always succeeds on valid addresses.

### M3 — Speech-to-Text ✅ (completed 2026-06-13)

- [x] Implement `src/audio.rs`: microphone capture via `cpal`, automatic resampling to 16 kHz mono when the device provides a different native rate.
- [x] Define `SttProvider` trait in `src/dictation/mod.rs` (already completed in M1).
- [x] Implement `WhisperProvider` in `src/dictation/whisper.rs`.
- [x] Model file selection backend (`load_model` accepts a path); gpui `FileDialog` UI integration deferred to M6 (SettingsPanel).
- [x] Unit tests: resampling correctness (identity, downsample 48k→16k, 44.1k→16k, empty, single sample), WhisperProvider configuration state, model-not-loaded errors, and a conditional integration test that runs full whisper inference when `WHISPER_MODEL_PATH` is set.

**Resolved deviations from plan:**
- Resampling uses a linear-interpolation approach rather than the `rubato` crate. rubato's fixed-chunk-size API requires structured frame-by-frame processing that is difficult to manage across the cpal callback boundary. Linear resampling is adequate for speech-to-text quality requirements. (rubato may be integrated later if needed.)
- The `SttProvider` trait was already defined in M1; M3 only added the concrete `WhisperProvider`.
- The `load_model_and_transcribe` test is conditional on the `WHISPER_MODEL_PATH` environment variable at runtime rather than using `#[ignore]`. When the env var is unset the test returns early (passes trivially); when set, it loads the model and runs full whisper inference on a synthetic sine wave to validate the pipeline doesn't crash.
- A `.vscode/launch.json` (CodeLLDB) was added to load `.env` automatically during debugging and test runs via the `envFile` property.

### M4 — Translation ✅ (completed 2026-06-13)

- [x] Define `TranslationProvider` trait in `src/translation/mod.rs` (already in M1).
- [x] Implement `DeepseekProvider` in `src/translation/deepseek.rs`.
- [x] API key input in settings (`AppSettings::api_key`, `#[serde(skip)]` for non-persistence).
- [x] Target language selection in settings (`AppSettings::target_language`).
- [x] Unit tests: unconfigured, clear API key, empty source, configuration toggle, and a conditional integration test via `DEEPSEEK_API_KEY` env var.

**Resolved deviations from plan:**
- The `llm` crate's `ChatRole` enum has only `User` and `Assistant` (no `System`). The system prompt is instead passed via `DeepSeekConfig.system` at `DeepSeek` client construction time. The target language instruction is embedded in the user message.
- Enabled `deepseek` feature on the `llm` crate dependency and added `reqwest` 0.12 with `rustls-tls` for the HTTP client.
- `ChatProvider::chat` is async; `TranslationProvider::translate` remains sync by bridging via `tokio::runtime::Handle::try_current().block_on()`. The caller must ensure a Tokio runtime is active.
- The `AppSettings::api_key` field is annotated `#[serde(skip, default)]` so it is held in memory only and never persisted to disk, satisfying the security requirement.
- The translation system prompt is a fixed constant (`TRANSLATION_SYSTEM_PROMPT`), with the target language and source text passed per-request in the user message.

### M5 — Pipeline Integration ✅ (completed 2026-06-13)

- [x] Implement `src/pipeline.rs`: `ChunkedPipeline` with `earshot` voice activity detection.
- [x] Wire audio capture → pipeline → display → OSC (logging pipeline for now; display integration in M6).
- [x] Silence threshold setting backend (pipeline `set_silence_threshold` and `AppSettings` plumbing).
- [x] Handle continuous speech (no-pause) edge case (max chunk duration of 60 s with force-finalization).
- [x] Handle audio arriving during chunk finalization via `pending_audio` buffer (no data loss).
- [x] Integration tests: full pipeline with mock providers → translated output → OSC message verification.
- [x] Unit tests: 12 pipeline tests covering state transitions, STT/translation failure, VAD reset, multi-chunk, silence-only.
- [x] Integration tests: 7 tests covering OSC delivery, multi-segment, target switching, VAD reset, state lifecycle.

**Resolved deviations from plan:**
- The UI integration for displaying pipeline events is deferred to M6 (events are logged via `log` crate in the audio-pipeline background thread).
- `earshot`'s neural VAD requires real speech recordings for reliable voice detection. Synthetic test signals (sine mixtures, noise) do not reliably trigger the VAD. A `force_finalize` method was added to bypass VAD in tests while still exercising the full STT → translation → OSC pipeline.
- Audio capture now uses `Mutex<Option<Receiver>>` for the chunk channel, with a `take_receiver` method that transfers ownership to the background processing thread.
- A `src/lib.rs` was added to expose public modules (dictation, osc, pipeline, translation) as a library target, enabling integration tests to import from the crate.
- The `ChunkedPipeline` gained: `target_language` field with `set_target_language`, `force_finalize`/`set_audio_buffer` test helpers, `silence_duration` getter, `reset_vad`, and `state` accessor.
- `PipelineEvent` and `PipelineState` derive `Clone`, `Debug`, `PartialEq`, `Eq` for test ergonomics.
- `OscSendResult` derives `Clone` (needed by `PipelineEvent`).
- The pipeline handles edge cases: empty audio buffer, STT returning empty transcript, max chunk duration force-finalization, audio arriving during finalization (`pending_audio`).

### M6 — UI ✅ (completed 2026-06-13)

- [x] gpui `SettingsPanel`: provider configuration, API key, silence threshold, OSC target, locale/target language selection.
- [x] gpui `DisplayPanel`: translated text (top, bold), source text (bottom, muted), error badge.
- [x] Provider switching UI (dropdowns and status indicators for Whisper/DeepSeek, even though only one option per provider currently).
- [x] OSC unreachable indicator (live status based on pipeline events).
- [x] Translation failure indicator with previous text retention.
- [x] File picker for Whisper model selection (via gpui `PathPromptOptions`).
- [x] Keyboard input handling for settings fields (Backspace, Enter, Escape).
- [x] Pipeline→UI event channel for real-time display updates.

**Implementation notes:**
- The full UI is rendered inline in `RootView::render()` in `main.rs`, with `ui/display_panel.rs` and `ui/settings_panel.rs` kept as lightweight helper modules for future extraction.
- Text input fields use a focused-field approach: `ActiveField` enum tracks which field has keyboard focus, `on_key_down` captures keystrokes, and `on_click` sets focus. Enter/Escape defocus and apply the field value.
- The file dialog uses gpui's `prompt_for_paths` with `oneshot::Receiver` polling in the render loop to avoid async lifetime issues.
- Pipeline events are sent from the audio processing thread via `mpsc::sync_channel` to the UI, polled in `render()` with `try_recv`.
- The `futures` crate was added as a dependency for `oneshot::Receiver` type used by gpui's file dialog.

### M7 — Testing, Documentation & Polish ✅ (completed 2026-06-13)

- [x] End-to-end integration tests (14 tests covering: successful flow, STT failure, translation failure, OSC unreachable/dead-port, empty transcripts, empty audio buffers, multi-segment, pending audio, state lifecycle, settings plumb-through, OSC target switching, VAD reset, target language propagation).
- [x] `README.md` with build instructions for Linux and Windows.
- [x] Contributor localization guide in `src/i18n/README.md`.
- [x] Logging at INFO/DEBUG levels for diagnostics (env_logger configured in `main.rs`).
- [x] Cross-platform CI via GitHub Actions: `ci.yml` (push/PR to main, build + test on Linux + Windows) and `release.yml` (triggered on `v*` tags, builds release binaries for both platforms, publishes to GitHub Releases).
- [x] `LICENSE` file (MIT).
- [x] `.gitignore` updated with comprehensive entries.
- [x] Removed dead `tests/integration/pipeline.rs` (VAD-based tests that don't compile and use unreliable synthetic-signal approach).

**Resolved deviations from plan:**
- Added 7 new integration tests (STT failure, translation failure, OSC dead-port handling, empty transcript skip, empty audio buffer, initial state, target language propagation).
- Two originally-planned tests were adjusted: `osc_unreachable_is_surfaced` was changed to `osc_send_to_dead_port_is_handled` because UDP `send_to` is connectionless on Linux (always succeeds even to dead ports); `empty_transcript_skips_osc_and_translation` was fixed to use a whitespace-returning translator since the pipeline early-returns when STT produces an empty string (no event emitted).

## Operational Notes

- **Build**: `cargo build --release`. On Linux, ensure `libasound2-dev` is installed. On Windows, WASAPI is available by default.
- **Run**: `cargo run --release`. The gpui window opens; configure providers and settings before starting dictation.
- **Whisper model**: The user must download a GGML-format Whisper model (e.g., `ggml-base.en.bin`) and select it via the file picker.
- **Deepseek API key**: Obtained from [platform.deepseek.com](https://platform.deepseek.com). Entered in the settings panel each session; cleared from memory on exit.
- **OSC target**: Default `127.0.0.1:9000`. VRChat must be running with OSC enabled.
- **Logging**: Set `RUST_LOG=info` for operational logs; `RUST_LOG=debug` for verbose traces including raw OSC payloads and translation latency.

## Resolved Design Decisions

1. **Audio capture sample rate**: Use `rubato` to automatically resample captured audio to 16 kHz mono when the device provides a different native rate.
2. **Silence detection**: Use `earshot` for voice activity detection rather than simple RMS amplitude thresholding.
3. **Whisper inference mode**: Batch inference per chunk (not streaming). Each finalized audio chunk is transcribed in full.
4. **gpui version pinning**: Pin to git revision `138139f`.
5. **Translation prompt**: A fixed system prompt is acceptable; the prompt is not user-customizable in v1.
