// DisplayPanel — renders the main display area with current translation,
// source text, OSC status, and translation/dictation history.
//
// Split into two sections:
//   1. Current output (translated text + source + OSC status)
//   2. History (last 5 items)

use gpui::{
    div, px, App, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString, Styled, Window,
};
use gpui_component::{h_flex, v_flex, ActiveTheme as _};

use super::history::HistoryList;

/// Props passed to the display panel for rendering.
pub struct DisplayPanelProps {
    pub translated_text: Option<SharedString>,
    pub source_text: Option<SharedString>,
    pub translation_error: Option<SharedString>,
    pub stt_error: Option<SharedString>,
    pub osc_unreachable: bool,
    pub history: Vec<(SharedString, SharedString)>,
    pub pipeline_state: SharedString,
    pub is_dictating: bool,
}

/// The main display panel showing current output and history.
#[derive(IntoElement)]
pub struct DisplayPanel {
    props: DisplayPanelProps,
}

impl DisplayPanel {
    pub fn new(props: DisplayPanelProps) -> Self {
        Self { props }
    }
}

impl RenderOnce for DisplayPanel {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let props = self.props;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let surface = cx.theme().popover;
        let destructive = cx.theme().danger;
        let success = cx.theme().success;

        let error_display: Option<&str> = props
            .translation_error
            .as_deref()
            .or(props.stt_error.as_deref());

        v_flex()
            .size_full()
            .gap_3()
            .pt_2()
            // ── Current Translation Section ──────────────────────
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(border.opacity(0.4))
                    .rounded_md()
                    .bg(surface.opacity(0.4))
                    // Header
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .font_weight(FontWeight::MEDIUM)
                            .child(SharedString::from("Translated")),
                    )
                    // Translated text output
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if error_display.is_some() {
                                destructive.opacity(0.5)
                            } else {
                                border.opacity(0.4)
                            })
                            .bg(surface.opacity(0.6))
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .text_color(if error_display.is_some() {
                                destructive
                            } else {
                                cx.theme().foreground
                            })
                            .min_h(px(48.0))
                            .child(if let Some(err) = error_display {
                                SharedString::from(format!("\u{26A0} {}", err))
                            } else if let Some(text) = &props.translated_text {
                                text.clone()
                            } else {
                                SharedString::from("Waiting for speech…")
                            }),
                    )
                    // OSC status
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(
                                if props.osc_unreachable {
                                    destructive
                                } else {
                                    success
                                },
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if props.osc_unreachable {
                                        destructive
                                    } else {
                                        success
                                    })
                                    .child(SharedString::from(if props.osc_unreachable {
                                        "VRChat unreachable — check that VRChat is running"
                                    } else {
                                        "VRChat reachable"
                                    })),
                            ),
                    )
                    // Source text
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted.opacity(0.7))
                                    .child(SharedString::from("Source")),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border.opacity(0.3))
                                    .bg(surface.opacity(0.3))
                                    .text_color(muted)
                                    .min_h(px(28.0))
                                    .child(if let Some(text) = &props.source_text {
                                        text.clone()
                                    } else {
                                        SharedString::from("")
                                    }),
                            ),
                    ),
            )
            // ── History Section ──────────────────────────────────
            .child(
                v_flex()
                    .gap_2()
                    .flex_1()
                    // Header
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(SharedString::from("History (last 5)")),
                            )
                            .child(div().text_xs().text_color(muted.opacity(0.5)).child(
                                SharedString::from(format!("{} entries", props.history.len())),
                            )),
                    )
                    // History list
                    .child(div().flex_1().child(HistoryList::new(props.history))),
            )
    }
}
