//! Text helpers that record painted strings for headless UI tests.

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{App, IntoElement, ParentElement as _, SharedString, Styled as _, div, px};

/// Renders `s` and records the same string for UI test text queries.
pub fn text(s: impl Into<SharedString>) -> impl IntoElement {
    let text: SharedString = s.into();
    div().child(text.clone()).test_text(text)
}

/// Wraps a control that draws `s` as its own label and records `s` for UI test
/// text queries.
pub fn labelled<E: IntoElement>(control: E, s: impl Into<SharedString>) -> impl IntoElement {
    control.test_text(s)
}

pub(super) fn keycap(chord: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .flex_none()
        .px(px(6.0))
        .rounded(px(4.0))
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(cx.theme().foreground)
        .child(text(chord))
}
