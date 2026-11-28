//! Text helpers that record painted strings for headless UI tests.

use gpui_kit::base::TestTextExt as _;
use gpui_kit::{IntoElement, ParentElement as _, SharedString, div};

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
