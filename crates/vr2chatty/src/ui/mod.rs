// UI module — gpui-component based views and app state.
//
// Provides reusable components:
// - SettingsPanel: settings form with input fields and action buttons
// - DisplayPanel: main display area with translation output and history
// - HistoryList: scrollable list of last 5 dictation → translation entries
// - PasswordInput: masked password entry (reused for API key)

pub mod display_panel;
pub mod history;
pub mod password_input;
pub mod settings_panel;

pub use display_panel::{DisplayPanel, DisplayPanelProps};
pub use settings_panel::{ActiveField, StatusRow};

use gpui::SharedString;

/// A single history entry: source (dictation) text → translated text.
#[derive(Clone, Debug)]
pub struct HistoryEntryData {
    pub source: SharedString,
    pub translated: SharedString,
}

impl HistoryEntryData {
    pub fn new(source: impl Into<SharedString>, translated: impl Into<SharedString>) -> Self {
        Self {
            source: source.into(),
            translated: translated.into(),
        }
    }
}
