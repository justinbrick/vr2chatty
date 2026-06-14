use gpui::{
    div, prelude::*, px, size, App, Bounds, ClickEvent, Context, FocusHandle, Focusable,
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
use gpui_component::{h_flex, scroll::ScrollableElement, v_flex, ActiveTheme as _, Root};
use osc::OscClient;
use pipeline::{ChunkedPipeline, PipelineEvent, PipelineState};
use translation::deepseek::DeepseekProvider;
use translation::TranslationProvider;
use ui::{ActiveField, DisplayPanel, DisplayPanelProps, StatusRow};

/// Which page is currently displayed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CurrentPage {
    /// Main display panel with translation output and history.
    Main,
    /// Settings form for configuring providers, language, and thresholds.
    Settings,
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
    current_page: CurrentPage,
    focused_field: ActiveField,
    focus_handle: FocusHandle,

    // ── Display State ───────────────────────────────────────────
    translated_text: Option<String>,
    source_text: Option<String>,
    translation_error: Option<String>,
    stt_error: Option<String>,
    osc_unreachable: bool,
    pipeline_state: PipelineState,
    is_dictating: bool,
    stt_configured: bool,
    translator_configured: bool,

    // ── History ─────────────────────────────────────────────────
    /// Last N history entries: (source, translated) pairs, newest first.
    history: Vec<(String, String)>,

    // ── Pipeline & Audio ────────────────────────────────────────
    pipeline: Arc<Mutex<ChunkedPipeline>>,
    event_rx: Option<mpsc::Receiver<Vec<PipelineEvent>>>,
    /// Pending model path from file dialog (polled in render).
    pending_model_rx:
        Option<futures::channel::oneshot::Receiver<gpui::Result<Option<Vec<PathBuf>>>>>,
}

impl RootView {
    /// Apply pipeline events to update display state and history.
    fn apply_events(&mut self, events: &[PipelineEvent]) {
        for event in events {
            match event {
                PipelineEvent::ChunkFinalized {
                    translated,
                    source,
                    osc_result,
                } => {
                    // Push to history (newest first), cap at 5
                    self.history.insert(0, (source.clone(), translated.clone()));
                    self.history.truncate(5);

                    self.translated_text = Some(translated.clone());
                    self.source_text = Some(source.clone());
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

    /// Push text into the currently focused field.
    fn insert_text(&mut self, text: &str) {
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
    }

    /// Handle key events for text input fields.
    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.focused_field == ActiveField::None {
            return;
        }

        let key = &event.keystroke.key;
        let modifiers = &event.keystroke.modifiers;

        // Ctrl+V / Cmd+V: paste from clipboard
        if key.as_str() == "v" && (modifiers.control || modifiers.platform) {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    self.insert_text(&text);
                    cx.notify();
                }
            }
            return;
        }

        // Escape or Enter: defocus and apply
        if matches!(key.as_str(), "escape" | "enter") {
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
        self.insert_text(text);
        cx.notify();
    }

    /// Open a file dialog for Whisper model selection.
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

impl RootView {
    /// Render the event-polling preamble (shared across pages).
    /// Returns `true` if a re-render notification is needed.
    fn poll_events_and_dialogs(&mut self, cx: &mut Context<Self>) {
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

        if !pending_events.is_empty() || model_updated {
            cx.notify();
        }
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.poll_events_and_dialogs(cx);

        match self.current_page {
            CurrentPage::Main => self.render_main_page(cx).into_any_element(),
            CurrentPage::Settings => self.render_settings_page(cx).into_any_element(),
        }
    }
}

// ── Page rendering helpers ────────────────────────────────────────────────

impl RootView {
    /// Render the main page: title bar + display panel.
    fn render_main_page(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let history_pairs: Vec<(SharedString, SharedString)> = self
            .history
            .iter()
            .map(|(s, t)| (SharedString::from(s.clone()), SharedString::from(t.clone())))
            .collect();

        let focus_handle = self.focus_handle.clone();
        div()
            .track_focus(&focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .p_4()
            // ── Title bar ───────────────────────────────────
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary)
                            .child(SharedString::from("VR2Chatty")),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(format!(
                                        "Pipeline: {:?} | {}",
                                        self.pipeline_state,
                                        if self.is_dictating {
                                            "Dictating"
                                        } else {
                                            "Idle"
                                        }
                                    ))),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().muted.opacity(0.1))
                                    .text_color(cx.theme().muted_foreground)
                                    .hover(|s| {
                                        s.bg(cx.theme().primary.opacity(0.15))
                                            .text_color(cx.theme().primary)
                                    })
                                    .cursor_pointer()
                                    .text_sm()
                                    .id("open-settings")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.current_page = CurrentPage::Settings;
                                        this.focused_field = ActiveField::None;
                                        cx.notify();
                                    }))
                                    .child(SharedString::from("\u{2699} Settings")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(DisplayPanel::new(DisplayPanelProps {
                        translated_text: self.translated_text.clone().map(Into::into),
                        source_text: self.source_text.clone().map(Into::into),
                        translation_error: self.translation_error.clone().map(Into::into),
                        stt_error: self.stt_error.clone().map(Into::into),
                        osc_unreachable: self.osc_unreachable,
                        history: history_pairs,
                        pipeline_state: SharedString::from(format!("{:?}", self.pipeline_state)),
                        is_dictating: self.is_dictating,
                    })),
            )
    }

    fn render_settings_page(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let locales = self.available_locales.clone();
        let current_locale = self.ui_locale.clone();
        let primary_color = cx.theme().primary;
        let muted_fg = cx.theme().muted_foreground;
        let locale_items: Vec<gpui::AnyElement> = locales
            .iter()
            .map(|loc| {
                let is_current = *loc == current_locale;
                let primary = primary_color;
                let muted = muted_fg;
                div()
                    .px_3()
                    .py_1()
                    .hover(move |s| s.bg(primary.opacity(0.1)))
                    .text_color(if is_current { primary } else { muted })
                    .child(SharedString::from(loc.clone()))
                    .into_any_element()
            })
            .collect();

        let dictation_label = if self.is_dictating {
            "Stop Dictation"
        } else {
            "Start Dictation"
        };

        let focused = self.focused_field;
        let focus_handle = self.focus_handle.clone();

        div()
            .track_focus(&focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .p_4()
            .gap_3()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.handle_key_down(event, cx);
            }))
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted.opacity(0.1))
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| {
                                s.bg(cx.theme().primary.opacity(0.15))
                                    .text_color(cx.theme().primary)
                            })
                            .cursor_pointer()
                            .text_sm()
                            .id("back-to-main")
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.current_page = CurrentPage::Main;
                                this.focused_field = ActiveField::None;
                                cx.notify();
                            }))
                            .child(SharedString::from("\u{2190} Back")),
                    )
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary)
                            .child(SharedString::from("Settings")),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .bg(cx.theme().primary.opacity(0.12))
                    .overflow_y_scrollbar()
                    .child({
                        let active = focused == ActiveField::SilenceThreshold;
                        let border = if active {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        };
                        let bg = cx.theme().muted.opacity(0.15);
                        let display_val = if self.silence_threshold_secs.is_empty() {
                            SharedString::from("(click to edit)")
                        } else {
                            SharedString::from(self.silence_threshold_secs.clone())
                        };
                        h_flex()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("Silence Threshold (s)")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(bg)
                                    .text_color(cx.theme().foreground)
                                    .cursor_text()
                                    .id("field-silence-threshold")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.focused_field = ActiveField::SilenceThreshold;
                                        cx.notify();
                                    }))
                                    .child(display_val),
                            )
                    })
                    .child({
                        let active = focused == ActiveField::OscTarget;
                        let border = if active {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        };
                        let bg = cx.theme().muted.opacity(0.15);
                        let display_val = if self.osc_target.is_empty() {
                            SharedString::from("(click to edit)")
                        } else {
                            SharedString::from(self.osc_target.clone())
                        };
                        h_flex()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("OSC Target")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(bg)
                                    .text_color(cx.theme().foreground)
                                    .cursor_text()
                                    .id("field-osc-target")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.focused_field = ActiveField::OscTarget;
                                        cx.notify();
                                    }))
                                    .child(display_val),
                            )
                    })
                    .child({
                        let active = focused == ActiveField::TargetLanguage;
                        let border = if active {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        };
                        let bg = cx.theme().muted.opacity(0.15);
                        let display_val = if self.target_language.is_empty() {
                            SharedString::from("(click to edit)")
                        } else {
                            SharedString::from(self.target_language.clone())
                        };
                        h_flex()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("Target Language")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(bg)
                                    .text_color(cx.theme().foreground)
                                    .cursor_text()
                                    .id("field-target-language")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.focused_field = ActiveField::TargetLanguage;
                                        cx.notify();
                                    }))
                                    .child(display_val),
                            )
                    })
                    .child({
                        let active = focused == ActiveField::ApiKey;
                        let border = if active {
                            cx.theme().primary
                        } else {
                            cx.theme().border
                        };
                        let bg = cx.theme().muted.opacity(0.15);
                        let display_val = if self.api_key.is_empty() {
                            SharedString::from("(click to edit)")
                        } else {
                            SharedString::from("*".repeat(self.api_key.len().min(16)))
                        };
                        h_flex()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0))
                                    .child(SharedString::from("DeepSeek API Key")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .px_3()
                                    .py_1p5()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(bg)
                                    .text_color(if self.api_key.is_empty() {
                                        cx.theme().muted_foreground.opacity(0.6)
                                    } else {
                                        cx.theme().foreground
                                    })
                                    .cursor_text()
                                    .id("field-api-key")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.focused_field = ActiveField::ApiKey;
                                        cx.notify();
                                    }))
                                    .child(display_val),
                            )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .py_1()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_color(cx.theme().muted_foreground)
                                            .text_sm()
                                            .flex_shrink_0()
                                            .w(px(160.0))
                                            .child(SharedString::from("UI Language")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .px_3()
                                            .py_1()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .bg(cx.theme().muted.opacity(0.1))
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(self.ui_locale.clone())),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .max_h(px(120.0))
                                    .overflow_y_scrollbar()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .rounded_md()
                                    .children(locale_items),
                            ),
                    )
                    .child(StatusRow::new(
                        "Dictation Provider",
                        if self.stt_configured {
                            "Whisper (local) — loaded"
                        } else {
                            "Whisper (local) — no model"
                        },
                        self.stt_configured,
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(cx.theme().primary)
                                    .text_color(cx.theme().primary_foreground)
                                    .cursor_pointer()
                                    .text_sm()
                                    .id("browse-model")
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_model_dialog(window, cx);
                                    }))
                                    .child(SharedString::from("Browse Model…")),
                            )
                            .child(if self.model_path.is_some() {
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .bg(cx.theme().muted.opacity(0.3))
                                    .text_color(cx.theme().muted_foreground)
                                    .cursor_pointer()
                                    .text_sm()
                                    .id("clear-model")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.model_path = None;
                                        this.stt_configured = false;
                                        if let Ok(mut p) = this.pipeline.lock() {
                                            let new_stt: Box<dyn dictation::SttProvider> =
                                                Box::new(WhisperProvider::new());
                                            p.update_stt(new_stt);
                                        }
                                        cx.notify();
                                    }))
                                    .child(SharedString::from("Clear"))
                                    .into_any_element()
                            } else {
                                div().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(cx.theme().muted_foreground)
                                    .text_xs()
                                    .child(SharedString::from(
                                        self.model_path
                                            .as_deref()
                                            .unwrap_or("GGML model file (.bin)"),
                                    )),
                            ),
                    )
                    .child(StatusRow::new(
                        "Translation Provider",
                        if self.translator_configured {
                            "DeepSeek — API key set"
                        } else {
                            "DeepSeek — no API key"
                        },
                        self.translator_configured,
                    ))
                    .child({
                        let btn_label = dictation_label.to_string();
                        let is_running = self.is_dictating;
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .mt_1()
                            .rounded_md()
                            .text_center()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .bg(if is_running {
                                cx.theme().danger
                            } else {
                                cx.theme().primary
                            })
                            .text_color(if is_running {
                                cx.theme().danger_foreground
                            } else {
                                cx.theme().primary_foreground
                            })
                            .cursor_pointer()
                            .id(if is_running { "stop" } else { "start" })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                this.is_dictating = !this.is_dictating;
                                if let Ok(mut p) = this.pipeline.lock() {
                                    p.set_paused(!this.is_dictating);
                                }
                                cx.notify();
                            }))
                            .child(SharedString::from(btn_label))
                    }),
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

    // Multi-threaded runtime so that `Handle::block_on()` from the audio
    // pipeline thread can execute async work on a Tokio worker thread without
    // blocking the main thread (which runs gpui's event loop).
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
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
        // Initialize gpui-component theme system
        gpui_component::init(cx);

        let bounds = Bounds::centered(None, size(px(780.0), px(640.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let pipeline_ref = Arc::clone(&pipeline);
                let locales = available_locales.clone();

                let view = cx.new(move |cx| RootView {
                    silence_threshold_secs: format!("{:.1}", app_settings.silence_threshold_secs),
                    osc_target: app_settings.osc_target.to_string(),
                    target_language: app_settings.target_language.clone(),
                    ui_locale: app_settings.ui_locale.clone(),
                    api_key: String::new(),
                    model_path: None,
                    available_locales: locales,
                    current_page: CurrentPage::Main,
                    focused_field: ActiveField::None,
                    focus_handle: cx.focus_handle(),
                    translated_text: None,
                    source_text: None,
                    translation_error: None,
                    stt_error: None,
                    osc_unreachable: false,
                    pipeline_state: PipelineState::Idle,
                    is_dictating: false,
                    stt_configured: false,
                    translator_configured: false,
                    history: Vec::new(),
                    pipeline: pipeline_ref,
                    event_rx: Some(event_rx),
                    pending_model_rx: None,
                });

                // Start with the pipeline paused — user clicks Start Dictation to begin.
                {
                    let mut p = pipeline.lock().expect("pipeline mutex poisoned");
                    p.set_paused(true);
                }

                // Wrap in gpui-component Root for theming
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .unwrap();

        cx.activate(true);
        info!("VR2Chatty window opened");
    });

    info!("VR2Chatty shutting down");
}
