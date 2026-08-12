// UI module — gpui-component based views and app state.
//
// Provides reusable components:
// - DisplayPanel: main display area with translation output and history
// - HistoryList: scrollable list of last 5 dictation → translation entries
//
// All input fields, buttons, and labels use gpui-component primitives
// (Input, Button, Label) directly in main.rs.

pub mod display_panel;
pub mod history;
pub mod settings_panel;

pub use display_panel::{DisplayPanel, DisplayPanelProps};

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
