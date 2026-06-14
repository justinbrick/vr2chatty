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
mod encryption;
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
use settings::{AppSettings, DebouncedWriter};
use translation::deepseek::DeepseekProvider;
use translation::TranslationProvider;
use ui::{ActiveField, DisplayPanel, DisplayPanelProps, StatusRow};

/// Which page is currently displayed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CurrentPage {
    /// Password prompt — gates access to the main UI until password is resolved.
    PasswordPrompt,
    /// Main display panel with translation output and history.
    Main,
    /// Settings form for configuring providers, language, and thresholds.
    Settings,
}

/// The state of the password prompt page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PasswordPromptMode {
    /// First run — no settings file exists or no password has been set.
    Create,
    /// Returning user — encrypted secrets exist, prompt for password.
    Unlock,
    /// No secrets stored — prompt for password to establish key for future use.
    Establish,
}

/// The root view for the main application window.
struct RootView {
    // ── Settings ────────────────────────────────────────────────
    silence_threshold_secs: String,
    vad_sensitivity: String,
    osc_target: String,
    target_language: String,
    ui_locale: String,
    api_key: String,
    model_path: Option<String>,
    available_locales: Vec<String>,

    // ── Password / Encryption ───────────────────────────────────
    /// The encryption password set by the user (held in memory for the session).
    encryption_password: Option<String>,
    /// Current mode of the password prompt.
    password_prompt_mode: PasswordPromptMode,
    /// Current password being typed in the prompt.
    prompt_password: String,
    /// Error message to display on the password prompt.
    prompt_error: Option<String>,
    /// Whether encrypted secrets exist on disk (controls prompt mode).
    has_encrypted_secrets: bool,

    // ── Settings File State ─────────────────────────────────────
    /// Debounced writer for settings persistence.
    settings_writer: DebouncedWriter,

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
                        self.settings_writer.mark_dirty();
                    }
                }
                ActiveField::OscTarget => {
                    if let Ok(addr) = self.osc_target.parse::<std::net::SocketAddr>() {
                        if let Ok(mut p) = self.pipeline.lock() {
                            p.update_osc_target(addr);
                        }
                        self.settings_writer.mark_dirty();
                    }
                }
                ActiveField::TargetLanguage => {
                    if let Ok(mut p) = self.pipeline.lock() {
                        p.set_target_language(&self.target_language);
                    }
                    self.settings_writer.mark_dirty();
                }
                ActiveField::ApiKey => {
                    if let Ok(mut p) = self.pipeline.lock() {
                        let mut translator = DeepseekProvider::new();
                        translator.set_api_key(&self.api_key);
                        self.translator_configured = translator.is_configured();
                        p.update_translator(Box::new(translator));
                    }
                    self.settings_writer.mark_dirty();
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

    /// Handle key events for the password prompt page.
    fn handle_password_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = &event.keystroke.key;
        let modifiers = &event.keystroke.modifiers;

        // Ctrl+V paste
        if key.as_str() == "v" && (modifiers.control || modifiers.platform) {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
                    self.prompt_password.push_str(&clean);
                    self.prompt_error = None;
                    cx.notify();
                }
            }
            return;
        }

        // Enter — attempt unlock / set password
        if key.as_str() == "enter" {
            if self.prompt_password.len() < 8 {
                self.prompt_error = Some("Password must be at least 8 characters.".into());
                cx.notify();
                return;
            }

            match self.password_prompt_mode {
                PasswordPromptMode::Create | PasswordPromptMode::Establish => {
                    // Set the password and proceed.
                    self.encryption_password = Some(self.prompt_password.clone());
                    self.prompt_password.clear();
                    self.prompt_error = None;
                    self.proceed_to_main(cx);
                }
                PasswordPromptMode::Unlock => {
                    // Try to decrypt.
                    match encryption::decrypt_secrets_from_file(&self.prompt_password) {
                        Ok(vault) => {
                            self.encryption_password = Some(self.prompt_password.clone());
                            self.api_key = vault.api_key;
                            self.prompt_password.clear();
                            self.prompt_error = None;
                            self.update_translator_with_api_key();
                            self.proceed_to_main(cx);
                        }
                        Err(_) => {
                            self.prompt_error =
                                Some("Incorrect password. Please try again or reset.".into());
                            cx.notify();
                        }
                    }
                }
            }
            return;
        }

        // Escape — no-op on password prompt (can't skip)
        if key.as_str() == "escape" {
            return;
        }

        // Backspace
        if key.as_str() == "backspace" {
            self.prompt_password.pop();
            self.prompt_error = None;
            cx.notify();
            return;
        }

        // Regular text input
        let text = event.keystroke.key_char.as_deref().unwrap_or("");
        if text.is_empty() {
            return;
        }
        for ch in text.chars() {
            if !ch.is_control() {
                self.prompt_password.push(ch);
            }
        }
        self.prompt_error = None;
        cx.notify();
    }

    /// Handle the "Reset Password" action from the prompt page.
    fn reset_password_action(&mut self, cx: &mut Context<Self>) {
        self.encryption_password = Some(self.prompt_password.clone());
        self.prompt_password.clear();
        self.prompt_error = None;
        self.api_key.clear();
        self.has_encrypted_secrets = false;

        // Save settings without secrets
        let app_settings = self.build_app_settings();
        if let Err(e) = app_settings.save_with_password(None) {
            warn!("Failed to save settings after reset: {}", e);
        }
        self.translator_configured = false;
        self.proceed_to_main(cx);
    }

    /// Transition from password prompt to main UI.
    fn proceed_to_main(&mut self, cx: &mut Context<Self>) {
        // Configure translator with the decrypted API key.
        self.update_translator_with_api_key();

        // Apply settings to pipeline.
        self.apply_settings_to_pipeline();

        self.current_page = CurrentPage::Main;
        cx.notify();
    }

    /// Update the translator provider with the current API key.
    fn update_translator_with_api_key(&mut self) {
        if let Ok(mut p) = self.pipeline.lock() {
            let mut translator = DeepseekProvider::new();
            if !self.api_key.is_empty() {
                translator.set_api_key(&self.api_key);
            }
            self.translator_configured = translator.is_configured();
            p.update_translator(Box::new(translator));
        }
    }

    /// Apply current settings to the pipeline.
    fn apply_settings_to_pipeline(&mut self) {
        if let Ok(mut p) = self.pipeline.lock() {
            if let Ok(val) = self.silence_threshold_secs.parse::<f64>() {
                p.set_silence_threshold(val);
            }
            if let Ok(val) = self.vad_sensitivity.parse::<f32>() {
                p.set_vad_sensitivity(val.clamp(0.0, 1.0));
            }
            if let Ok(addr) = self.osc_target.parse::<std::net::SocketAddr>() {
                p.update_osc_target(addr);
            }
            p.set_target_language(&self.target_language);
        }
    }

    /// Build an `AppSettings` from the current UI state.
    fn build_app_settings(&self) -> AppSettings {
        AppSettings {
            silence_threshold_secs: self.silence_threshold_secs.parse().unwrap_or(1.5),
            vad_sensitivity: self
                .vad_sensitivity
                .parse::<f32>()
                .unwrap_or(0.5)
                .clamp(0.0, 1.0),
            osc_target: self
                .osc_target
                .parse()
                .unwrap_or_else(|_| "127.0.0.1:9000".parse().unwrap()),
            target_language: self.target_language.clone(),
            ui_locale: self.ui_locale.clone(),
            log_level: log::LevelFilter::Info,
            api_key: self.api_key.clone(),
        }
    }

    /// Flush pending settings to disk if debounce timer has elapsed.
    fn flush_settings_if_needed(&mut self) {
        if self.settings_writer.should_flush() {
            let app_settings = self.build_app_settings();
            let pw = self.encryption_password.as_deref();
            if let Err(e) = app_settings.save_with_password(pw) {
                warn!("Failed to save settings: {}", e);
            }
        }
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
        // Flush debounced settings writes.
        self.flush_settings_if_needed();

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
            CurrentPage::PasswordPrompt => self.render_password_prompt_page(cx).into_any_element(),
            CurrentPage::Main => self.render_main_page(cx).into_any_element(),
            CurrentPage::Settings => self.render_settings_page(cx).into_any_element(),
        }
    }
}

// ── Page rendering helpers ────────────────────────────────────────────────

impl RootView {
    /// Render the password prompt page — shown on startup before main UI.
    fn render_password_prompt_page(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match self.password_prompt_mode {
            PasswordPromptMode::Create => "Create Your Encryption Password",
            PasswordPromptMode::Unlock => "Enter Your Encryption Password",
            PasswordPromptMode::Establish => "Enter Your Encryption Password",
        };

        let button_label = match self.password_prompt_mode {
            PasswordPromptMode::Create => "Set Password",
            PasswordPromptMode::Establish => "Set Password",
            PasswordPromptMode::Unlock => "Unlock",
        };

        let masked_display: SharedString = if self.prompt_password.is_empty() {
            SharedString::default()
        } else {
            SharedString::from("•".repeat(self.prompt_password.len()))
        };

        let has_error = self.prompt_error.is_some();
        let show_reset =
            self.password_prompt_mode == PasswordPromptMode::Unlock && self.has_encrypted_secrets;

        let focus_handle = self.focus_handle.clone();

        div()
            .track_focus(&focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_key_down(cx.listener(
                |this, event: &KeyDownEvent, _window, cx| {
                    this.handle_password_key_down(event, cx);
                },
            ))
            .child(
                v_flex()
                    .gap_4()
                    .w(px(400.0))
                    .items_center()
                    // Title
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary)
                            .child(SharedString::from(title)),
                    )
                    // Password field
                    .child(
                        div()
                            .w_full()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if has_error {
                                cx.theme().danger
                            } else {
                                cx.theme().border
                            })
                            .bg(cx.theme().muted.opacity(0.15))
                            .text_color(if self.prompt_password.is_empty() {
                                cx.theme().muted_foreground.opacity(0.6)
                            } else {
                                cx.theme().foreground
                            })
                            .cursor_text()
                            .child(if masked_display.is_empty() {
                                SharedString::from("Enter password (min 8 characters)")
                            } else {
                                masked_display
                            }),
                    )
                    // Error message
                    .when(has_error, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(SharedString::from(
                                    self.prompt_error.clone().unwrap_or_default(),
                                )),
                        )
                    })
                    // Min length hint
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from("Password must be at least 8 characters.")),
                    )
                    // Buttons row
                    .child(
                        h_flex()
                            .gap_3()
                            .w_full()
                            .justify_center()
                            // Unlock / Set Password button
                            .child(
                                div()
                                    .px_6()
                                    .py_2()
                                    .rounded_md()
                                    .bg(cx.theme().primary)
                                    .text_color(cx.theme().primary_foreground)
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .id("password-submit")
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                        // Simulate Enter press
                                        if this.prompt_password.len() >= 8 {
                                            match this.password_prompt_mode {
                                                PasswordPromptMode::Create
                                                | PasswordPromptMode::Establish => {
                                                    this.encryption_password =
                                                        Some(this.prompt_password.clone());
                                                    this.prompt_password.clear();
                                                    this.prompt_error = None;
                                                    this.proceed_to_main(cx);
                                                }
                                                PasswordPromptMode::Unlock => {
                                                    match encryption::decrypt_secrets_from_file(
                                                        &this.prompt_password,
                                                    ) {
                                                        Ok(vault) => {
                                                            this.encryption_password =
                                                                Some(this.prompt_password.clone());
                                                            this.api_key = vault.api_key;
                                                            this.prompt_password.clear();
                                                            this.prompt_error = None;
                                                            this.update_translator_with_api_key();
                                                            this.proceed_to_main(cx);
                                                        }
                                                        Err(_) => {
                                                            this.prompt_error = Some(
                                                                "Incorrect password. Please try again or reset."
                                                                    .into(),
                                                            );
                                                            cx.notify();
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            this.prompt_error = Some(
                                                "Password must be at least 8 characters.".into(),
                                            );
                                            cx.notify();
                                        }
                                    }))
                                    .child(SharedString::from(button_label)),
                            )
                            // Reset Password button (only shown when unlocking)
                            .when(show_reset, |d| {
                                d.child(
                                    div()
                                        .px_4()
                                        .py_2()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(cx.theme().danger.opacity(0.6))
                                        .text_color(cx.theme().danger)
                                        .cursor_pointer()
                                        .id("password-reset")
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, _window, cx| {
                                                this.reset_password_action(cx);
                                            },
                                        ))
                                        .child(SharedString::from("Reset Password")),
                                )
                            }),
                    ),
            )
    }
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
        let locale_items: Vec<gpui::AnyElement> = locales
            .iter()
            .map(|loc| {
                let is_current = *loc == current_locale;
                let primary = cx.theme().primary;
                let muted = cx.theme().muted_foreground;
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
                    // ── VAD Sensitivity slider ──────────────────
                    .child({
                        let current_val = self.vad_sensitivity.parse::<f32>().unwrap_or(0.5);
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
                                    .child(SharedString::from("VAD Sensitivity")),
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
                                    .child(SharedString::from(format!("{:.2}", current_val))),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .bg(cx.theme().muted.opacity(0.15))
                                            .text_color(cx.theme().muted_foreground)
                                            .cursor_pointer()
                                            .id("vad-less")
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _window, cx| {
                                                    let val: f32 =
                                                        this.vad_sensitivity.parse().unwrap_or(0.5);
                                                    let new_val = (val - 0.05).max(0.0);
                                                    this.vad_sensitivity =
                                                        format!("{:.2}", new_val);
                                                    this.settings_writer.mark_dirty();
                                                    if let Ok(mut p) = this.pipeline.lock() {
                                                        p.set_vad_sensitivity(new_val);
                                                    }
                                                    cx.notify();
                                                },
                                            ))
                                            .child(SharedString::from("\u{2212}")),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .bg(cx.theme().muted.opacity(0.15))
                                            .text_color(cx.theme().muted_foreground)
                                            .cursor_pointer()
                                            .id("vad-more")
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, _window, cx| {
                                                    let val: f32 =
                                                        this.vad_sensitivity.parse().unwrap_or(0.5);
                                                    let new_val = (val + 0.05).min(1.0);
                                                    this.vad_sensitivity =
                                                        format!("{:.2}", new_val);
                                                    this.settings_writer.mark_dirty();
                                                    if let Ok(mut p) = this.pipeline.lock() {
                                                        p.set_vad_sensitivity(new_val);
                                                    }
                                                    cx.notify();
                                                },
                                            ))
                                            .child(SharedString::from("+")),
                                    ),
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
                    // ── Change Password / Clear Secrets ─────────
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .bg(cx.theme().muted.opacity(0.1))
                                    .text_color(cx.theme().muted_foreground)
                                    .cursor_pointer()
                                    .text_sm()
                                    .id("change-password")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        // Placeholder for change-password action.
                                        // Full implementation requires a sub-form;
                                        // for now, just log that it was clicked.
                                        info!("Change Password clicked");
                                        cx.notify();
                                    }))
                                    .child(SharedString::from("Change Password\u{2026}")),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().danger.opacity(0.5))
                                    .text_color(cx.theme().danger)
                                    .cursor_pointer()
                                    .text_sm()
                                    .id("clear-secrets")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        info!("Clear Secrets clicked");
                                        this.api_key.clear();
                                        this.translator_configured = false;
                                        if let Ok(mut p) = this.pipeline.lock() {
                                            let mut translator = DeepseekProvider::new();
                                            p.update_translator(Box::new(translator));
                                        }
                                        this.settings_writer.mark_dirty();
                                        cx.notify();
                                    }))
                                    .child(SharedString::from("Clear Secrets")),
                            ),
                    )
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
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");
    let _tokio_guard = tokio_rt.enter();

    // Load settings from disk (or defaults if missing).
    let settings_file = settings::SettingsFile::load();
    let has_encrypted_secrets = settings_file.encrypted_secrets.is_some();

    // Determine the password prompt mode.
    let prompt_mode = if has_encrypted_secrets {
        PasswordPromptMode::Unlock
    } else {
        // Check if a settings file already exists (means returning user
        // without secrets) or first run.
        if settings::SettingsFile::path().exists() {
            PasswordPromptMode::Establish
        } else {
            PasswordPromptMode::Create
        }
    };

    let app_settings = AppSettings {
        silence_threshold_secs: settings_file.silence_threshold_secs,
        vad_sensitivity: settings_file.vad_sensitivity,
        osc_target: settings_file.osc_target,
        target_language: settings_file.target_language.clone(),
        ui_locale: settings_file.ui_locale.clone(),
        log_level: settings_file.log_level,
        api_key: String::new(), // will be filled after password prompt
    };

    info!(
        "Settings: silence_threshold={:.1}s, vad_sensitivity={:.2}, osc_target={}, target_lang={}, locale={}, has_secrets={}",
        app_settings.silence_threshold_secs,
        app_settings.vad_sensitivity,
        app_settings.osc_target,
        app_settings.target_language,
        app_settings.ui_locale,
        has_encrypted_secrets,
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
    pipeline.set_vad_sensitivity(app_settings.vad_sensitivity);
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
                    vad_sensitivity: format!("{:.2}", app_settings.vad_sensitivity),
                    osc_target: app_settings.osc_target.to_string(),
                    target_language: app_settings.target_language.clone(),
                    ui_locale: app_settings.ui_locale.clone(),
                    api_key: String::new(),
                    model_path: None,
                    available_locales: locales,

                    // Password / Encryption
                    encryption_password: None,
                    password_prompt_mode: prompt_mode,
                    prompt_password: String::new(),
                    prompt_error: None,
                    has_encrypted_secrets,

                    // Settings file writer
                    settings_writer: DebouncedWriter::new(),

                    // UI State
                    current_page: CurrentPage::PasswordPrompt,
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
