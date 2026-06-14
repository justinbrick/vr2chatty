// Masked password input component for gpui.
//
// Since gpui's built-in `TextInput` doesn't natively support masked/password
// mode, this custom component intercepts keystrokes, stores the real password
// in a hidden `String`, and renders `•` characters for each stored character.
//
// Also used for the API key field in settings to provide consistent masking.

use gpui::{
    div, App, InteractiveElement, IntoElement, ParentElement, RenderOnce, SharedString, Styled,
    Window,
};
use gpui_component::ActiveTheme as _;

/// A single-line masked text input suitable for passwords and API keys.
#[derive(IntoElement)]
pub struct PasswordInput {
    /// Unique element ID for targeting.
    id: SharedString,
    /// The real password string (hidden from rendering).
    value: SharedString,
    /// Placeholder text shown when empty.
    placeholder: SharedString,
    /// If true, the field currently has keyboard focus.
    focused: bool,
}

impl PasswordInput {
    /// Create a new password input with the given element ID.
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            value: SharedString::default(),
            placeholder: SharedString::default(),
            focused: false,
        }
    }

    /// Set the placeholder text.
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// Set the current value.
    pub fn value(mut self, val: impl Into<SharedString>) -> Self {
        self.value = val.into();
        self
    }

    /// Set whether this input is focused.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Returns the masked display string (• characters).
    fn masked_display(&self) -> SharedString {
        if self.value.is_empty() {
            SharedString::default()
        } else {
            SharedString::from("•".repeat(self.value.len()))
        }
    }
}

impl RenderOnce for PasswordInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let border = if self.focused {
            cx.theme().primary
        } else {
            cx.theme().border
        };
        let bg = if self.focused {
            cx.theme().popover
        } else {
            cx.theme().muted.opacity(0.15)
        };
        let display = if self.value.is_empty() {
            if self.placeholder.is_empty() {
                SharedString::from("(click to edit)")
            } else {
                self.placeholder.clone()
            }
        } else {
            self.masked_display()
        };
        let text_color = if self.value.is_empty() {
            cx.theme().muted_foreground.opacity(0.6)
        } else {
            cx.theme().foreground
        };

        let id = self.id.clone();

        div()
            .flex_1()
            .px_3()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .text_color(text_color)
            .cursor_text()
            .id(id)
            .child(display)
    }
}
