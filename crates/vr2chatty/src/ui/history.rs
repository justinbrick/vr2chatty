// HistoryList — renders a list of translation/dictation history entries.
//
// Shows the last N entries (source → translated) in a compact scrollable list.

use gpui::{
    div, relative, App, FontWeight, IntoElement, ParentElement, RenderOnce, SharedString, Styled,
    Window,
};
use gpui_component::{h_flex, scroll::ScrollableElement, v_flex, ActiveTheme as _};

/// A single history entry row.
#[derive(IntoElement)]
pub struct HistoryEntry {
    source: SharedString,
    translated: SharedString,
    index: usize,
}

impl HistoryEntry {
    pub fn new(
        index: usize,
        source: impl Into<SharedString>,
        translated: impl Into<SharedString>,
    ) -> Self {
        Self {
            index,
            source: source.into(),
            translated: translated.into(),
        }
    }
}

impl RenderOnce for HistoryEntry {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let accent = cx.theme().primary;
        let surface = cx.theme().popover;

        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(border.opacity(0.5))
            .bg(surface.opacity(0.3))
            // Source (dictation) text
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .flex_shrink_0()
                            .child(SharedString::from(format!("#{}", self.index))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .line_height(relative(1.3))
                            .child(self.source),
                    ),
            )
            // Translated text
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .flex_shrink_0()
                            .child(SharedString::from("→")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(accent)
                            .font_weight(FontWeight::MEDIUM)
                            .line_height(relative(1.3))
                            .child(self.translated),
                    ),
            )
    }
}

/// A scrollable list of history entries (max 5 items shown).
#[derive(IntoElement)]
pub struct HistoryList {
    entries: Vec<(SharedString, SharedString)>,
    max_entries: usize,
}

impl HistoryList {
    pub fn new(entries: Vec<(SharedString, SharedString)>) -> Self {
        Self {
            entries,
            max_entries: 5,
        }
    }
}

impl RenderOnce for HistoryList {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        if self.entries.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(muted).child(SharedString::from(
                    "No history yet — start dictating to see results",
                )))
                .into_any_element();
        }

        let total = self.entries.len();
        let entries = self.entries.clone();

        v_flex()
            .size_full()
            .gap_0()
            .border_1()
            .border_color(border.opacity(0.3))
            .rounded_md()
            .overflow_y_scrollbar()
            .children(
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(i, (source, translated))| {
                        HistoryEntry::new(total - i, source, translated).into_any_element()
                    }),
            )
            .into_any_element()
    }
}
