//! Text helpers that record painted strings for headless UI tests.

use std::sync::{Arc, LazyLock};

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _};
use gpui_kit::{
    App, FontFeatures, IntoElement, ParentElement as _, SharedString, Styled as _, div, px,
};

/// OpenType tabular-numerals font feature (`tnum = 1`) for aligned counts and timestamps.
pub(super) fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_string(), 1)]));

    FontFeatures(TNUM.clone())
}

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
        .flex()
        .items_center()
        .h(px(20.0))
        .px(px(4.0))
        .rounded(px(4.0))
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .text_size(px(11.0))
        .font_semibold()
        .line_height(px(16.0))
        .text_color(cx.theme().foreground)
        .child(text(chord))
}
