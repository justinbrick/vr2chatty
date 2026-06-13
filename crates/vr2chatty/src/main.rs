use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, ClickEvent, Context, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, WindowBounds, WindowOptions,
};
use log::{error, info, warn};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

mod audio;
pub mod dictation;
mod i18n;
pub mod osc;
pub mod pipeline;
mod settings;
pub mod translation;
mod ui;

use audio::AudioCapture;
use dictation::whisper::WhisperProvider;
use osc::OscClient;
use pipeline::{ChunkedPipeline, PipelineEvent, PipelineState};
use translation::deepseek::DeepseekProvider;
use translation::TranslationProvider;

/// Which input field currently has keyboard focus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ActiveField {
    None,
    SilenceThreshold,
    OscTarget,
    TargetLanguage,
    ApiKey,
}

/// The root view for the main application window.
struct RootView {
    // ── Settings ────────────────────────────────────────────────
    silence_threshold_secs: String,
    osc_target: String,
    target_language: String,
    ui_locale: String,
    api_key: String,
    model_path: Option<String>,
    available_locales: Vec<String>,

    // ── UI State ────────────────────────────────────────────────
    focused_field: ActiveField,
    focus_handle: FocusHandle,

    // ── Display State ───────────────────────────────────────────
    translated_text: Option<String>,
    source_text: Option<String>,
    translation_error: Option<String>,
    stt_error: Option<String>,
    osc_unreachable: bool,
    last_successful_translation: Option<String>,
    pipeline_state: PipelineState,
    is_dictating: bool,
    stt_configured: bool,
    translator_configured: bool,

    // ── Pipeline & Audio ────────────────────────────────────────
    pipeline: Arc<Mutex<ChunkedPipeline>>,
    event_rx: Option<mpsc::Receiver<Vec<PipelineEvent>>>,
    /// Pending model path from file dialog (polled in render).
    pending_model_rx:
        Option<futures::channel::oneshot::Receiver<gpui::Result<Option<Vec<PathBuf>>>>>,
}

impl RootView {
    /// Apply pipeline events to update display state.
    fn apply_events(&mut self, events: &[PipelineEvent]) {
        for event in events {
            match event {
                PipelineEvent::ChunkFinalized {
                    translated,
                    source,
                    osc_result,
                } => {
                    self.translated_text = Some(translated.clone());
                    self.source_text = Some(source.clone());
                    self.last_successful_translation = Some(translated.clone());
                    self.translation_error = None;
                    self.stt_error = None;
                    self.osc_unreachable =
                        matches!(osc_result, osc::OscSendResult::Unreachable { .. });
                }
                PipelineEvent::TranslationFailed { source, error } => {
                    self.source_text = Some(source.clone());
                    self.translation_error = Some(error.clone());
                    self.stt_error = None;
                }
                PipelineEvent::SttFailed { error } => {
                    self.stt_error = Some(error.clone());
                    self.translation_error = None;
                }
                PipelineEvent::StateChanged { state } => {
                    self.pipeline_state = state.clone();
                }
            }
        }
    }

    /// Handle key events for text input fields.
    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.focused_field == ActiveField::None {
            return;
        }

        // Handle special keys first
        let key = &event.keystroke.key;

        // Escape or Enter: defocus the current field
        if matches!(key.as_str(), "escape" | "enter") {
            // Apply the current field's value before defocusing
            match self.focused_field {
                ActiveField::SilenceThreshold => {
                    if let Ok(val) = self.silence_threshold_secs.parse::<f64>() {
                        if let Ok(mut p) = self.pipeline.lock() {
                            p.set_silence_threshold(val);
                        }
                    }
                }
                ActiveField::OscTarget => {
                    if let Ok(addr) = self.osc_target.parse::<std::net::SocketAddr>() {
                        if let Ok(mut p) = self.pipeline.lock() {
                            p.update_osc_target(addr);
                        }
                    }
                }
                ActiveField::TargetLanguage => {
                    if let Ok(mut p) = self.pipeline.lock() {
                        p.set_target_language(&self.target_language);
                    }
                }
                ActiveField::ApiKey => {
                    if let Ok(mut p) = self.pipeline.lock() {
                        // Update the translator's API key
                        // We need to replace the translator
                        let mut translator = DeepseekProvider::new();
                        translator.set_api_key(&self.api_key);
                        self.translator_configured = translator.is_configured();
                        p.update_translator(Box::new(translator));
                    }
                }
                ActiveField::None => {}
            }
            self.focused_field = ActiveField::None;
            cx.notify();
            return;
        }

        // Backspace: remove last character
        if key.as_str() == "backspace" {
            match self.focused_field {
                ActiveField::SilenceThreshold => {
                    self.silence_threshold_secs.pop();
                }
                ActiveField::OscTarget => {
                    self.osc_target.pop();
                }
                ActiveField::TargetLanguage => {
                    self.target_language.pop();
                }
                ActiveField::ApiKey => {
                    self.api_key.pop();
                }
                ActiveField::None => {}
            }
            cx.notify();
            return;
        }

        // Regular text input
        let text = event.keystroke.key_char.as_deref().unwrap_or("");
        if text.is_empty() {
            return;
        }
        match self.focused_field {
            ActiveField::SilenceThreshold => {
                if text.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    self.silence_threshold_secs.push_str(text);
                }
            }
            ActiveField::OscTarget => {
                self.osc_target.push_str(text);
            }
            ActiveField::TargetLanguage => {
                self.target_language.push_str(text);
            }
            ActiveField::ApiKey => {
                self.api_key.push_str(text);
            }
            ActiveField::None => {}
        }
        cx.notify();
    }

    /// Open a file dialog for Whisper model selection. The result
    /// is polled in the next render cycle.
    fn open_model_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let options = gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Whisper Model (.bin)".into()),
        };
        self.pending_model_rx = Some(cx.prompt_for_paths(options));
        cx.notify();
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // ── Poll for pipeline events ─────────────────────────
        let pending_events: Vec<Vec<PipelineEvent>> = {
            let mut all = Vec::new();
            if let Some(ref rx) = self.event_rx {
                while let Ok(events) = rx.try_recv() {
                    all.push(events);
                }
            }
            all
        };
        for events in &pending_events {
            self.apply_events(events);
        }

        // ── Poll for model file dialog result ────────────────
        let mut model_updated = false;
        if let Some(ref mut rx) = self.pending_model_rx {
            if let Ok(Some(result)) = rx.try_recv() {
                self.pending_model_rx = None;
                match result {
                    Ok(Some(paths)) => {
                        if let Some(path) = paths.into_iter().next() {
                            let path_str = path.display().to_string();
                            info!("Selected Whisper model: {}", path_str);
                            let mut provider = WhisperProvider::new();
                            match provider.load_model(&path) {
                                Ok(()) => {
                                    if let Ok(mut p) = self.pipeline.lock() {
                                        p.update_stt(Box::new(provider));
                                    }
                                    self.model_path = Some(path_str);
                                    self.stt_configured = true;
                                }
                                Err(e) => {
                                    warn!("Failed to load model: {:?}", e);
                                    self.translation_error =
                                        Some(format!("Failed to load model: {:?}", e));
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        info!("Model selection cancelled");
                    }
                    Err(e) => {
                        warn!("File dialog error: {:?}", e);
                    }
                }
                model_updated = true;
            }
        }

        let needs_notify = !pending_events.is_empty() || model_updated;
        if needs_notify {
            cx.notify();
        }

        // ── Helper: render a settings text field ─────────────
        let render_field = |label: &str,
                            value: &str,
                            field: ActiveField,
                            focused: ActiveField,
                            is_password: bool| {
            let active = focused == field;
            let border = if active { rgb(0x5588CC) } else { rgb(0x444455) };
            let bg = if active { rgb(0x1E1E3A) } else { rgb(0x15152A) };
            let display = if is_password && !value.is_empty() {
                "*".repeat(value.len().min(16))
            } else if value.is_empty() {
                "(click to edit)".to_string()
            } else {
                value.to_string()
            };

            div()
                .flex()
                .flex_row()
                .items_center()
                .py_1()
                .gap_2()
                .child(
                    div()
                        .text_color(rgb(0x888899))
                        .text_sm()
                        .flex_shrink_0()
                        .w(px(160.0))
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .flex_1()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .text_color(if value.is_empty() {
                            rgb(0x666666)
                        } else {
                            rgb(0xCCCCDD)
                        })
                        .cursor_text()
                        .id(format!("field-{:?}", field))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                            this.focused_field = field;
                            cx.notify();
                        }))
                        .child(SharedString::from(display)),
                )
        };

        // ── Helper: render action buttons ─────────────────────
        let render_button = |label: &str, is_primary: bool, on_click_label: &'static str| {
            let bg_color = if is_primary {
                rgb(0x2A6A2A)
            } else {
                rgb(0x3A3A5C)
            };
            div()
                .px_3()
                .py_1()
                .rounded_md()
                .bg(bg_color)
                .text_color(rgb(0xFFFFFF))
                .cursor_pointer()
                .id(on_click_label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    match on_click_label {
                        "start" => {
                            this.is_dictating = true;
                        }
                        "stop" => {
                            this.is_dictating = false;
                        }
                        "browse" => {
                            this.open_model_dialog(_window, cx);
                        }
                        "clear-model" => {
                            this.model_path = None;
                            this.stt_configured = false;
                            if let Ok(mut p) = this.pipeline.lock() {
                                let new_stt: Box<dyn dictation::SttProvider> =
                                    Box::new(WhisperProvider::new());
                                p.update_stt(new_stt);
                            }
                        }
                        _ => {}
                    }
                    cx.notify();
                }))
                .child(SharedString::from(label))
        };

        // ── Build overall layout ──────────────────────────────
        let dictation_label = if self.is_dictating {
            "Stop Dictation"
        } else {
            "Start Dictation"
        };
        let dictation_id = if self.is_dictating { "stop" } else { "start" };

        // Error text for display
        let error_display: Option<&str> = self
            .translation_error
            .as_deref()
            .or(self.stt_error.as_deref());

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x0E0E1A))
            .text_color(rgb(0xCCCCDD))
            .p_4()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.handle_key_down(event, cx);
            }))
            // ── Title ────────────────────────────────────────
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(0x88AACC))
                    .child(SharedString::from("VR2Chatty")),
            )
            // ── Pipeline status ──────────────────────────────
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x666677))
                    .child(SharedString::from(format!(
                        "Status: {:?} | Dictating: {}",
                        self.pipeline_state, self.is_dictating
                    ))),
            )
            // ═══════════ Settings Panel ═══════════════════════
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(rgb(0x333344))
                    .rounded_md()
                    .bg(rgb(0x12122A))
                    // ── Silence Threshold ───────────────────
                    .child(render_field(
                        "Silence Threshold (s)",
                        &self.silence_threshold_secs,
                        ActiveField::SilenceThreshold,
                        self.focused_field,
                        false,
                    ))
                    // ── OSC Target ───────────────────────────
                    .child(render_field(
                        "OSC Target",
                        &self.osc_target,
                        ActiveField::OscTarget,
                        self.focused_field,
                        false,
                    ))
                    // ── Target Language ──────────────────────
                    .child(render_field(
                        "Target Language",
                        &self.target_language,
                        ActiveField::TargetLanguage,
                        self.focused_field,
                        false,
                    ))
                    // ── API Key ──────────────────────────────
                    .child(render_field(
                        "DeepSeek API Key",
                        &self.api_key,
                        ActiveField::ApiKey,
                        self.focused_field,
                        true,
                    ))
                    // ── UI Locale dropdown ───────────────────
                    .child({
                        let locales = self.available_locales.clone();
                        let current = self.ui_locale.clone();
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(rgb(0x888899))
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("UI Language")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(0x444455))
                                            .bg(rgb(0x15152A))
                                            .text_color(rgb(0xCCCCDD))
                                            .child(SharedString::from(current.as_str())),
                                    )
                                    .children(locales.iter().map(|loc| {
                                        let loc_s = loc.clone();
                                        let current = current.clone();
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .hover(|s| s.bg(rgb(0x222244)))
                                            .text_color(if *loc == current {
                                                rgb(0xAACCFF)
                                            } else {
                                                rgb(0xAAAACC)
                                            })
                                            .cursor_pointer()
                                            .id(format!("locale-{}", loc))
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _window, cx| {
                                                    this.ui_locale = loc_s.clone();
                                                    cx.notify();
                                                },
                                            ))
                                            .child(SharedString::from(loc.clone()))
                                    })),
                            )
                    })
                    // ── STT Provider ─────────────────────────
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(rgb(0x888899))
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("Dictation Provider")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgb(0x444455))
                                            .bg(rgb(0x15152A))
                                            .text_color(if self.stt_configured {
                                                rgb(0x44CC44)
                                            } else {
                                                rgb(0xCC4444)
                                            })
                                            .child(SharedString::from(if self.stt_configured {
                                                "Whisper (local) — loaded"
                                            } else {
                                                "Whisper (local) — no model"
                                            })),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_1()
                                            .child(render_button("Browse…", false, "browse"))
                                            .child(if self.model_path.is_some() {
                                                render_button("Clear", false, "clear-model")
                                                    .into_any_element()
                                            } else {
                                                div().into_any_element()
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_color(rgb(0x666677))
                                                    .text_xs()
                                                    .child(SharedString::from(
                                                        self.model_path
                                                            .as_deref()
                                                            .unwrap_or("GGML model file (.bin)"),
                                                    )),
                                            ),
                                    ),
                            ),
                    )
                    // ── Translation Provider ──────────────────
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(rgb(0x888899))
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("Translation Provider")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(0x444455))
                                    .bg(rgb(0x15152A))
                                    .text_color(if self.translator_configured {
                                        rgb(0x44CC44)
                                    } else {
                                        rgb(0xCC4444)
                                    })
                                    .child(SharedString::from(if self.translator_configured {
                                        "DeepSeek — API key set"
                                    } else {
                                        "DeepSeek — no API key"
                                    })),
                            ),
                    )
                    // ── Action buttons ────────────────────────
                    .child(div().flex().flex_row().gap_2().pt_2().child(render_button(
                        dictation_label,
                        self.is_dictating,
                        dictation_id,
                    ))),
            )
            // ═══════════ Display Panel ═══════════════════════
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_2()
                    // ── Translated section ──────────────────
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_color(if error_display.is_some() {
                                        rgb(0xFF6666)
                                    } else {
                                        rgb(0x888888)
                                    })
                                    .text_sm()
                                    .child(SharedString::from("Translated")),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(if error_display.is_some() {
                                        rgb(0x663333)
                                    } else {
                                        rgb(0x333355)
                                    })
                                    .bg(rgb(0x1A1A2E))
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(if error_display.is_some() {
                                        rgb(0xFF8888)
                                    } else {
                                        rgb(0xDDDDDD)
                                    })
                                    .min_h(px(48.0))
                                    .child(if let Some(err) = error_display {
                                        SharedString::from(format!("\u{26A0} {}", err))
                                    } else if let Some(text) = &self.translated_text {
                                        SharedString::from(text.clone())
                                    } else if let Some(text) = &self.last_successful_translation {
                                        SharedString::from(text.clone())
                                    } else {
                                        SharedString::from("")
                                    }),
                            ),
                    )
                    // ── OSC status indicator ────────────────
                    .child(
                        div()
                            .text_color(if self.osc_unreachable {
                                rgb(0xFF8888)
                            } else {
                                rgb(0x44AA44)
                            })
                            .text_sm()
                            .child(SharedString::from(if self.osc_unreachable {
                                "VRChat unreachable — check that VRChat is running"
                            } else {
                                "VRChat reachable"
                            })),
                    )
                    // ── Source section ──────────────────────
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_color(rgb(0x666666))
                                    .text_sm()
                                    .child(SharedString::from("Source")),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(rgb(0x333333))
                                    .bg(rgb(0x151520))
                                    .text_color(rgb(0x888888))
                                    .min_h(px(32.0))
                                    .child(if let Some(text) = &self.source_text {
                                        SharedString::from(text.clone())
                                    } else {
                                        SharedString::from("")
                                    }),
                            ),
                    ),
            )
    }
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    info!("VR2Chatty starting");

    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");
    let _tokio_guard = tokio_rt.enter();

    let app_settings = settings::AppSettings::default();
    info!(
        "Settings: silence_threshold={:.1}s, osc_target={}, target_lang={}, locale={}",
        app_settings.silence_threshold_secs,
        app_settings.osc_target,
        app_settings.target_language,
        app_settings.ui_locale
    );

    let localization = i18n::Localization::load(
        &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("i18n"),
    )
    .expect("Failed to load localization bundles");
    let available_locales: Vec<String> = localization
        .available_locales()
        .iter()
        .map(|s| s.to_string())
        .collect();

    let stt: Box<dyn dictation::SttProvider> = Box::new(WhisperProvider::new());
    let translator: Box<dyn translation::TranslationProvider> = Box::new(DeepseekProvider::new());

    let osc_client = OscClient::new(app_settings.osc_target).expect("Failed to create OSC client");

    let mut pipeline = ChunkedPipeline::new(stt, translator, osc_client);
    pipeline.set_silence_threshold(app_settings.silence_threshold_secs);
    pipeline.set_target_language(&app_settings.target_language);

    let pipeline = Arc::new(Mutex::new(pipeline));

    let (event_tx, event_rx) = mpsc::sync_channel::<Vec<PipelineEvent>>(32);

    let audio_capture = match AudioCapture::start() {
        Ok(capture) => {
            info!(
                "Audio capture started (output: {} Hz mono f32)",
                capture.sample_rate()
            );
            Some(capture)
        }
        Err(e) => {
            error!("Failed to start audio capture: {e}");
            None
        }
    };

    if let Some(ref capture) = audio_capture {
        if let Some(chunk_rx) = capture.take_receiver() {
            let pipeline_clone = Arc::clone(&pipeline);

            thread::Builder::new()
                .name("audio-pipeline".into())
                .spawn(move || {
                    info!("Audio pipeline thread started");
                    loop {
                        match chunk_rx.recv() {
                            Ok(chunk) => {
                                let mut p = pipeline_clone.lock().expect("pipeline mutex poisoned");
                                let events = p.feed_audio(&chunk);
                                if !events.is_empty() {
                                    for event in &events {
                                        match event {
                                            PipelineEvent::ChunkFinalized {
                                                translated,
                                                source,
                                                ..
                                            } => {
                                                info!(
                                                    "Chunk finalized: \"{}\" → \"{}\"",
                                                    source, translated
                                                );
                                            }
                                            PipelineEvent::TranslationFailed { source, error } => {
                                                warn!(
                                                    "Translation failed for \"{}\": {}",
                                                    source, error
                                                );
                                            }
                                            PipelineEvent::SttFailed { error } => {
                                                warn!("STT failed: {}", error);
                                            }
                                            PipelineEvent::StateChanged { state } => {
                                                info!("Pipeline state: {:?}", state);
                                            }
                                        }
                                    }
                                    let _ = event_tx.send(events);
                                }
                            }
                            Err(_) => {
                                info!("Audio capture channel closed; pipeline thread exiting");
                                break;
                            }
                        }
                    }
                })
                .expect("Failed to spawn audio pipeline thread");
        }
    }

    info!("Opening VR2Chatty window");

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(700.0), px(680.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_window, cx| {
                let pipeline_ref = Arc::clone(&pipeline);
                let locales = available_locales.clone();

                cx.new(move |cx| RootView {
                    silence_threshold_secs: format!("{:.1}", app_settings.silence_threshold_secs),
                    osc_target: app_settings.osc_target.to_string(),
                    target_language: app_settings.target_language.clone(),
                    ui_locale: app_settings.ui_locale.clone(),
                    api_key: String::new(),
                    model_path: None,
                    available_locales: locales,
                    focused_field: ActiveField::None,
                    focus_handle: cx.focus_handle(),
                    translated_text: None,
                    source_text: None,
                    translation_error: None,
                    stt_error: None,
                    osc_unreachable: false,
                    last_successful_translation: None,
                    pipeline_state: PipelineState::Idle,
                    is_dictating: false,
                    stt_configured: false,
                    translator_configured: false,
                    pipeline: pipeline_ref,
                    event_rx: Some(event_rx),
                    pending_model_rx: None,
                })
            },
        )
        .unwrap();

        cx.activate(true);
        info!("VR2Chatty window opened");
    });

    info!("VR2Chatty shutting down");
}
