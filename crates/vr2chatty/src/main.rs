use gpui::{
    div, prelude::*, px, size, App, Bounds, ClickEvent, Context, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    Window, WindowBounds, WindowOptions,
};
use log::{error, info, warn};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    scroll::ScrollableElement,
    v_flex, ActiveTheme as _, Root, Sizable as _,
};
use osc::OscClient;
use pipeline::{ChunkedPipeline, PipelineEvent, PipelineState};
use settings::{AppSettings, DebouncedWriter};
use translation::deepseek::DeepseekProvider;
use translation::TranslationProvider;
use ui::{DisplayPanel, DisplayPanelProps};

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
    dictation_language: String,
    target_language: String,
    ui_locale: String,
    api_key: String,
    model_path: Option<String>,
    available_locales: Vec<String>,

    // ── Input state entities (gpui-component) ───────────────────
    silence_threshold_input: Entity<InputState>,
    osc_target_input: Entity<InputState>,
    dictation_language_input: Entity<InputState>,
    target_language_input: Entity<InputState>,
    api_key_input: Entity<InputState>,
    password_input: Entity<InputState>,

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

    // ── Subscriptions ───────────────────────────────────────────
    /// Input event subscriptions that must be kept alive.
    _input_subscriptions: Vec<Subscription>,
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

    /// Create a new RootView with InputState entities for all fields.
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        app_settings: &AppSettings,
        prompt_mode: PasswordPromptMode,
        has_encrypted_secrets: bool,
        locales: Vec<String>,
        pipeline: Arc<Mutex<ChunkedPipeline>>,
        event_rx: mpsc::Receiver<Vec<PipelineEvent>>,
    ) -> Self {
        let silence_threshold_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. 1.5")
                .default_value(format!("{:.1}", app_settings.silence_threshold_secs))
        });
        let osc_target_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. 127.0.0.1:9000")
                .default_value(app_settings.osc_target.to_string())
        });
        let dictation_language_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. en")
                .default_value(app_settings.dictation_language.clone())
        });
        let target_language_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. ja")
                .default_value(app_settings.target_language.clone())
        });
        let api_key_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("sk-…").masked(true));
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Enter password (min 8 characters)")
                .masked(true)
        });

        // Subscribe to InputEvent::Change on each settings input to keep
        // RootView string fields in sync (no mark_dirty — too expensive per keystroke).
        //
        // Also subscribe to InputEvent::PressEnter to apply the current value
        // to the pipeline and schedule a settings save.
        let _input_subscriptions = vec![
            // ── Silence threshold ─────────────────────────────
            cx.subscribe_in(&silence_threshold_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.silence_threshold_input.read(cx).value().to_string();
                        this.silence_threshold_secs = val;
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Ok(val) = this.silence_threshold_secs.parse::<f64>() {
                            if let Ok(mut p) = this.pipeline.lock() {
                                p.set_silence_threshold(val);
                            }
                            this.settings_writer.mark_dirty();
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }),
            // ── OSC target ────────────────────────────────────
            cx.subscribe_in(&osc_target_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.osc_target_input.read(cx).value().to_string();
                        this.osc_target = val;
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Ok(addr) = this.osc_target.parse::<std::net::SocketAddr>() {
                            if let Ok(mut p) = this.pipeline.lock() {
                                p.update_osc_target(addr);
                            }
                            this.settings_writer.mark_dirty();
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }),
            // ── Dictation language ────────────────────────────
            cx.subscribe_in(&dictation_language_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.dictation_language_input.read(cx).value().to_string();
                        this.dictation_language = val;
                    }
                    InputEvent::PressEnter { .. } => {
                        // Load the model *before* taking the pipeline lock so
                        // slow disk I/O doesn't block the audio-pipeline thread.
                        let mut provider = WhisperProvider::new();
                        if let Some(ref path) = this.model_path {
                            if let Err(e) = provider.load_model(std::path::Path::new(path)) {
                                warn!("Failed to reload model after language change: {:?}", e);
                                this.stt_configured = false;
                            } else {
                                this.stt_configured = true;
                            }
                        }
                        provider.set_language(&this.dictation_language);
                        if let Ok(mut p) = this.pipeline.lock() {
                            p.update_stt(Box::new(provider));
                        }
                        this.settings_writer.mark_dirty();
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            // ── Target language ───────────────────────────────
            cx.subscribe_in(&target_language_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.target_language_input.read(cx).value().to_string();
                        this.target_language = val;
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Ok(mut p) = this.pipeline.lock() {
                            p.set_target_language(&this.target_language);
                        }
                        this.settings_writer.mark_dirty();
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            // ── API key ────────────────────────────────────────
            cx.subscribe_in(&api_key_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.api_key_input.read(cx).value().to_string();
                        this.api_key = val;
                    }
                    InputEvent::PressEnter { .. } => {
                        this.update_translator_with_api_key();
                        this.settings_writer.mark_dirty();
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            // ── Password prompt ────────────────────────────────
            cx.subscribe_in(&password_input, window, {
                |this: &mut Self, _input, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = this.password_input.read(cx).value().to_string();
                        this.prompt_password = val;
                        this.prompt_error = None;
                    }
                    InputEvent::PressEnter { .. } => {
                        this.submit_password(cx);
                    }
                    _ => {}
                }
            }),
        ];

        // Poll the pipeline event channel periodically so translations and
        // state changes appear in the UI even when the user isn't actively
        // interacting. Without this, the bounded event channel could fill up
        // and block the audio-pipeline thread.
        cx.spawn(|this: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp| {
            let mut cx = cx.clone();
            async move {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    if this
                        .update(&mut cx, |this, cx| {
                            this.poll_events_and_dialogs(cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        })
        .detach();

        Self {
            silence_threshold_secs: format!("{:.1}", app_settings.silence_threshold_secs),
            vad_sensitivity: format!("{:.2}", app_settings.vad_sensitivity),
            osc_target: app_settings.osc_target.to_string(),
            dictation_language: app_settings.dictation_language.clone(),
            target_language: app_settings.target_language.clone(),
            ui_locale: app_settings.ui_locale.clone(),
            api_key: String::new(),
            model_path: None,
            available_locales: locales,

            silence_threshold_input,
            osc_target_input,
            dictation_language_input,
            target_language_input,
            api_key_input,
            password_input,

            encryption_password: None,
            password_prompt_mode: prompt_mode,
            prompt_password: String::new(),
            prompt_error: None,
            has_encrypted_secrets,

            settings_writer: DebouncedWriter::new(),

            current_page: CurrentPage::PasswordPrompt,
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
            pipeline,
            event_rx: Some(event_rx),
            pending_model_rx: None,

            _input_subscriptions,
        }
    }

    /// Handle password prompt submission (called from Button on_click or subscription).
    fn submit_password(&mut self, cx: &mut Context<Self>) {
        self.prompt_password = self.password_input.read(cx).value().to_string();
        if self.prompt_password.len() < 8 {
            self.prompt_error = Some("Password must be at least 8 characters.".into());
            cx.notify();
            return;
        }

        match self.password_prompt_mode {
            PasswordPromptMode::Create | PasswordPromptMode::Establish => {
                self.encryption_password = Some(self.prompt_password.clone());
                self.prompt_password.clear();
                self.prompt_error = None;
                self.proceed_to_main(cx);
            }
            PasswordPromptMode::Unlock => {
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
    }

    /// Handle the "Reset Password" action from the prompt page.
    fn reset_password_action(&mut self, cx: &mut Context<Self>) {
        self.prompt_password = self.password_input.read(cx).value().to_string();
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
            dictation_language: self.dictation_language.clone(),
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
                            provider.set_language(&self.dictation_language);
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

        let has_error = self.prompt_error.is_some();
        let show_reset =
            self.password_prompt_mode == PasswordPromptMode::Unlock && self.has_encrypted_secrets;

        let password_input = self.password_input.clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                v_flex()
                    .gap_4()
                    .w(px(400.0))
                    .items_center()
                    // Title
                    .child(
                        Label::new(title)
                            .text_xl()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary),
                    )
                    // Password input field
                    .child(Input::new(&password_input).mask_toggle().small().w_full())
                    // Error message
                    .when(has_error, |d| {
                        d.child(
                            Label::new(self.prompt_error.clone().unwrap_or_default().as_str())
                                .text_sm()
                                .text_color(cx.theme().danger),
                        )
                    })
                    // Min length hint
                    .child(
                        Label::new("Password must be at least 8 characters.")
                            .text_xs()
                            .text_color(cx.theme().muted_foreground),
                    )
                    // Buttons row
                    .child(
                        h_flex()
                            .gap_3()
                            .w_full()
                            .justify_center()
                            .child(
                                Button::new("password-submit")
                                    .label(button_label)
                                    .primary()
                                    .compact()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.submit_password(cx);
                                    })),
                            )
                            .when(show_reset, |d| {
                                d.child(
                                    Button::new("password-reset")
                                        .label("Reset Password")
                                        .danger()
                                        .ghost()
                                        .compact()
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, _window, cx| {
                                                this.reset_password_action(cx);
                                            },
                                        )),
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

        div()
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
                        Label::new("VR2Chatty")
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                Label::new(format!(
                                    "Pipeline: {:?} | {}",
                                    self.pipeline_state,
                                    if self.is_dictating {
                                        "Dictating"
                                    } else {
                                        "Idle"
                                    }
                                ))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                Button::new("open-settings")
                                    .label("\u{2699} Settings")
                                    .secondary()
                                    .compact()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.current_page = CurrentPage::Settings;
                                        cx.notify();
                                    })),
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

        let _dictation_label = if self.is_dictating {
            "Stop Dictation"
        } else {
            "Start Dictation"
        };

        let muted = cx.theme().muted_foreground;

        // Clone all input entities for use in closures
        let silence_input = self.silence_threshold_input.clone();
        let osc_input = self.osc_target_input.clone();
        let dict_lang_input = self.dictation_language_input.clone();
        let target_lang_input = self.target_language_input.clone();
        let api_key_input = self.api_key_input.clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Button::new("back-to-main")
                            .label("\u{2190} Back")
                            .secondary()
                            .compact()
                            .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                this.current_page = CurrentPage::Main;
                                cx.notify();
                            })),
                    )
                    .child(
                        Label::new("Settings")
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(cx.theme().primary),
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
                    // ── Silence Threshold ──────────────────
                    .child(settings_input_row(
                        "Silence Threshold (s)",
                        &silence_input,
                        cx,
                    ))
                    // ── VAD Sensitivity ───────────────────
                    .child({
                        let current_val = self.vad_sensitivity.parse::<f32>().unwrap_or(0.5);
                        h_flex()
                            .items_center()
                            .py_1()
                            .gap_2()
                            .child(
                                Label::new("VAD Sensitivity")
                                    .text_color(muted)
                                    .text_sm()
                                    .flex_shrink_0()
                                    .w(px(160.0)),
                            )
                            .child(
                                Label::new(format!("{:.2}", current_val))
                                    .flex_1()
                                    .px_3()
                                    .py_1(),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("vad-less")
                                            .label("\u{2212}")
                                            .secondary()
                                            .compact()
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
                                            )),
                                    )
                                    .child(
                                        Button::new("vad-more")
                                            .label("+")
                                            .secondary()
                                            .compact()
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
                                            )),
                                    ),
                            )
                    })
                    // ── OSC Target ────────────────────────
                    .child(settings_input_row("OSC Target", &osc_input, cx))
                    // ── Dictation Language ────────────────
                    .child(settings_input_row(
                        "Dictation Language",
                        &dict_lang_input,
                        cx,
                    ))
                    // ── Target Language ───────────────────
                    .child(settings_input_row(
                        "Target Language",
                        &target_lang_input,
                        cx,
                    ))
                    // ── DeepSeek API Key ──────────────────
                    .child(settings_input_row("DeepSeek API Key", &api_key_input, cx))
                    // ── UI Language ───────────────────────
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .py_1()
                                    .gap_2()
                                    .child(
                                        Label::new("UI Language")
                                            .text_color(muted)
                                            .text_sm()
                                            .flex_shrink_0()
                                            .w(px(160.0)),
                                    )
                                    .child(
                                        Label::new(self.ui_locale.clone()).flex_1().px_3().py_1(),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .max_h(px(120.0))
                                    .overflow_y_scrollbar()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .rounded_md()
                                    .children(locales.iter().map(|loc| {
                                        let loc_s = loc.clone();
                                        let is_current = *loc == current_locale;
                                        let primary = cx.theme().primary;
                                        let muted_fg = cx.theme().muted_foreground;
                                        div()
                                            .px_3()
                                            .py_1()
                                            .hover(move |s| s.bg(primary.opacity(0.1)))
                                            .text_color(if is_current { primary } else { muted_fg })
                                            .cursor_pointer()
                                            .child(SharedString::from(loc_s))
                                            .into_any_element()
                                    })),
                            ),
                    )
                    // ── Dictation Provider status ────────
                    .child(status_row(
                        "Dictation Provider",
                        if self.stt_configured {
                            "Whisper (local) — loaded"
                        } else {
                            "Whisper (local) — no model"
                        },
                        self.stt_configured,
                        cx,
                    ))
                    // ── Model selection ──────────────────
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Button::new("browse-model")
                                    .label("Browse Model\u{2026}")
                                    .primary()
                                    .compact()
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_model_dialog(window, cx);
                                    })),
                            )
                            .child(if self.model_path.is_some() {
                                Button::new("clear-model")
                                    .label("Clear")
                                    .secondary()
                                    .compact()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        this.model_path = None;
                                        this.stt_configured = false;
                                        if let Ok(mut p) = this.pipeline.lock() {
                                            let mut new_provider = WhisperProvider::new();
                                            new_provider.set_language(&this.dictation_language);
                                            p.update_stt(Box::new(new_provider));
                                        }
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            } else {
                                div().into_any_element()
                            })
                            .child(
                                Label::new(
                                    self.model_path
                                        .as_deref()
                                        .unwrap_or("GGML model file (.bin)"),
                                )
                                .flex_1()
                                .text_color(muted)
                                .text_xs(),
                            ),
                    )
                    // ── Translation Provider status ──────
                    .child(status_row(
                        "Translation Provider",
                        if self.translator_configured {
                            "DeepSeek — API key set"
                        } else {
                            "DeepSeek — no API key"
                        },
                        self.translator_configured,
                        cx,
                    ))
                    // ── Change Password / Clear Secrets ──
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("change-password")
                                    .label("Change Password\u{2026}")
                                    .secondary()
                                    .compact()
                                    .on_click(cx.listener(|_this, _: &ClickEvent, _window, cx| {
                                        info!("Change Password clicked");
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("clear-secrets")
                                    .label("Clear Secrets")
                                    .danger()
                                    .compact()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _window, cx| {
                                        info!("Clear Secrets clicked");
                                        this.api_key.clear();
                                        this.translator_configured = false;
                                        if let Ok(mut p) = this.pipeline.lock() {
                                            let translator = DeepseekProvider::new();
                                            p.update_translator(Box::new(translator));
                                        }
                                        this.settings_writer.mark_dirty();
                                        cx.notify();
                                    })),
                            ),
                    )
                    // ── Start/Stop Dictation ─────────────
                    .child({
                        let is_running = self.is_dictating;
                        if is_running {
                            Button::new("stop")
                                .label("Stop Dictation")
                                .danger()
                                .w_full()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                    this.is_dictating = false;
                                    if let Ok(mut p) = this.pipeline.lock() {
                                        p.set_paused(true);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        } else {
                            Button::new("start")
                                .label("Start Dictation")
                                .primary()
                                .w_full()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                                    this.is_dictating = true;
                                    if let Ok(mut p) = this.pipeline.lock() {
                                        p.set_paused(false);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        }
                    }),
            )
    }
}

/// Helper: render a labeled settings input row with a gpui-component Input.
fn settings_input_row(label: &str, input: &Entity<InputState>, cx: &mut App) -> impl IntoElement {
    h_flex()
        .items_center()
        .py_1()
        .gap_2()
        .child(
            Label::new(label)
                .text_color(cx.theme().muted_foreground)
                .text_sm()
                .flex_shrink_0()
                .w(px(160.0)),
        )
        .child(Input::new(input).small().flex_1())
}

/// Helper: render a status row with label.
fn status_row(label: &str, value: &str, is_ok: bool, cx: &mut App) -> impl IntoElement {
    let status_color = if is_ok {
        cx.theme().success
    } else {
        cx.theme().danger
    };

    h_flex()
        .items_center()
        .py_1()
        .gap_2()
        .child(
            Label::new(label)
                .text_color(cx.theme().muted_foreground)
                .text_sm()
                .flex_shrink_0()
                .w(px(160.0)),
        )
        .child(
            Label::new(value)
                .text_color(status_color)
                .flex_1()
                .px_3()
                .py_1(),
        )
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
        dictation_language: settings_file.dictation_language.clone(),
        target_language: settings_file.target_language.clone(),
        ui_locale: settings_file.ui_locale.clone(),
        log_level: settings_file.log_level,
        api_key: String::new(), // will be filled after password prompt
    };

    info!(
        "Settings: silence_threshold={:.1}s, vad_sensitivity={:.2}, osc_target={}, dict_lang={}, target_lang={}, locale={}, has_secrets={}",
        app_settings.silence_threshold_secs,
        app_settings.vad_sensitivity,
        app_settings.osc_target,
        app_settings.dictation_language,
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

    let mut stt_provider = WhisperProvider::new();
    stt_provider.set_language(&app_settings.dictation_language);
    let stt: Box<dyn dictation::SttProvider> = Box::new(stt_provider);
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
                        // Use recv_timeout so we can detect when the audio
                        // capture stream stops producing chunks (e.g., the
                        // device was suspended or the system audio daemon
                        // paused the stream).  Without this, the thread
                        // would block silently forever and the VAD scores
                        // would simply stop appearing in the log.
                        match chunk_rx.recv_timeout(Duration::from_secs(5)) {
                            Ok(chunk) => {
                                // Phase 1: ingest audio + VAD chunking (fast,
                                // under the pipeline lock).
                                let (mut events, finalize_req) = {
                                    let mut p = pipeline_clone
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    let out = p.feed_audio(&chunk);
                                    (out.events, out.finalize)
                                };

                                // Phase 2: blocking STT + translation + OSC.
                                // No lock is held here, so the UI thread can
                                // still update settings while this runs.
                                if let Some(req) = finalize_req {
                                    let outcome = pipeline::run_finalize(req);
                                    let mut p = pipeline_clone
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    events.extend(p.complete_finalize(outcome));
                                }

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
                                    // Sent outside the pipeline lock so a full
                                    // event channel can never deadlock the
                                    // pipeline thread.
                                    let _ = event_tx.send(events);
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                warn!(
                                    "Audio pipeline: no audio chunk received for 5 s — \
                                     the capture stream may have stopped"
                                );
                                // Continue looping; if the stream resumes we'll
                                // pick up where we left off.
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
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

                let view = cx.new(|cx| {
                    RootView::new(
                        window,
                        cx,
                        &app_settings,
                        prompt_mode,
                        has_encrypted_secrets,
                        locales,
                        pipeline_ref,
                        event_rx,
                    )
                });

                // Start with the pipeline paused — user clicks Start Dictation to begin.
                {
                    let mut p = pipeline
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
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
