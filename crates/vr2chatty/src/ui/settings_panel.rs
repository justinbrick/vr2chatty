// SettingsPanel — rendering helpers and view for the settings form section.
//
// Uses gpui-component primitives (Button, Label) for a polished
// settings UI. The panel is rendered inline as RenderOnce elements.

use gpui::{
    div, prelude::*, px, App, ClickEvent, IntoElement, ParentElement, RenderOnce, SharedString,
    Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _,
};

/// Which input field currently has keyboard focus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActiveField {
    None,
    SilenceThreshold,
    OscTarget,
    TargetLanguage,
    ApiKey,
}

/// A single labeled text input field for the settings panel.
#[derive(IntoElement)]
pub struct SettingsField {
    label: SharedString,
    value: SharedString,
    field_id: ActiveField,
    focused_field: ActiveField,
    is_password: bool,
}

impl SettingsField {
    pub fn new(
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        field_id: ActiveField,
        focused_field: ActiveField,
    ) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            field_id,
            focused_field,
            is_password: false,
        }
    }

    pub fn password(mut self) -> Self {
        self.is_password = true;
        self
    }
}

impl RenderOnce for SettingsField {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let active = self.focused_field == self.field_id;
        let border = if active {
            cx.theme().primary
        } else {
            cx.theme().border
        };
        let bg = if active {
            cx.theme().popover
        } else {
            cx.theme().muted.opacity(0.15)
        };
        let display = if self.is_password && !self.value.is_empty() {
            SharedString::from("*".repeat(self.value.len().min(16)))
        } else if self.value.is_empty() {
            SharedString::from("(click to edit)")
        } else {
            self.value.clone()
        };
        let text_color = if self.value.is_empty() {
            cx.theme().muted_foreground.opacity(0.6)
        } else {
            cx.theme().foreground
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
                    .child(self.label.clone()),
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
                    .text_color(text_color)
                    .cursor_text()
                    .child(display),
            )
    }
}

/// A label-value status row for provider status displays.
#[derive(IntoElement)]
pub struct StatusRow {
    label: SharedString,
    value: SharedString,
    is_ok: bool,
}

impl StatusRow {
    pub fn new(
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        is_ok: bool,
    ) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            is_ok,
        }
    }
}

impl RenderOnce for StatusRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let status_color = if self.is_ok {
            cx.theme().success
        } else {
            cx.theme().danger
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
                    .child(self.label),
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
                    .text_color(status_color)
                    .child(self.value),
            )
    }
}

/// Renders an action button using gpui-component Button.
pub fn action_button(
    label: impl Into<SharedString>,
    variant: &str, // "primary", "secondary", "danger", "ghost"
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let label: SharedString = label.into();
    let mut btn = Button::new(label.clone()).label(label).compact();

    match variant {
        "primary" => btn = btn.primary(),
        "danger" => btn = btn.danger(),
        "ghost" => btn = btn.ghost(),
        _ => btn = btn.secondary(),
    }

    btn.on_click(on_click)
}

/// Renders a locale selector dropdown as a row of clickable locale items.
#[derive(IntoElement)]
pub struct LocaleSelector {
    current: SharedString,
    available: Vec<SharedString>,
    on_select: Option<Box<dyn Fn(&SharedString, &mut Window, &mut App)>>,
}

impl LocaleSelector {
    pub fn new(current: impl Into<SharedString>, available: Vec<SharedString>) -> Self {
        Self {
            current: current.into(),
            available,
            on_select: None,
        }
    }

    pub fn on_select(
        mut self,
        handler: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for LocaleSelector {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let current = self.current.clone();
        let locales = self.available.clone();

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
                v_flex()
                    .flex_1()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().muted.opacity(0.1))
                            .text_color(cx.theme().foreground)
                            .child(current.clone()),
                    )
                    .children(locales.iter().map(|loc| {
                        let _loc_s = loc.clone();
                        let is_current = *loc == current;
                        div()
                            .px_3()
                            .py_1()
                            .hover(|s| s.bg(cx.theme().primary.opacity(0.1)))
                            .text_color(if is_current {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            })
                            .cursor_pointer()
                            .child(loc.clone())
                    })),
            )
    }
}
