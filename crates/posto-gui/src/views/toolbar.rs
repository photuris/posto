//! Top-right toolbar: message actions.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _, div, px,
};
use posto_core::shortcuts::{Action, Keymap};

use crate::app::AppState;
use crate::keymap;
use crate::views::{HEAD, text};

/// Formats a toolbar button tooltip such as `Archive (e)` or
/// `Archive (e) (3 selected)`.
fn title(keymap: &Keymap, picked: usize, label: &str, action: Action) -> String {
    let mut text = match keymap.chord_for(action) {
        Some(chord) => format!("{label} ({})", keymap::chord_text(&chord)),
        None => label.to_string(),
    };

    if picked > 1 && matches!(action, Action::Archive | Action::Junk | Action::Delete) {
        text.push_str(&format!(" ({picked} selected)"));
    }

    text
}

/// Renders the action toolbar above the reader pane.
pub fn render(state: Entity<AppState>, cx: &App) -> impl IntoElement + use<> {
    let buttons = [
        (IconName::SquarePen, "Compose", Action::Compose),
        (IconName::Reply, "Reply", Action::Reply),
        (IconName::ReplyAll, "Reply all", Action::ReplyAll),
        (IconName::Archive, "Archive", Action::Archive),
        (IconName::Ban, "Junk", Action::Junk),
        (IconName::Trash, "Delete", Action::Delete),
        (IconName::RefreshCw, "Sync", Action::Sync),
    ];
    let (syncing, items): (bool, Vec<(IconName, &'static str, Action, String)>) = {
        let s = state.read(cx);
        let picked = s.selection.len();
        let syncing = s.is_syncing();

        let items = buttons
            .into_iter()
            .map(|(icon, label, action)| {
                let tip = title(&s.keymap, picked, label, action);

                (icon, label, action, tip)
            })
            .collect();

        (syncing, items)
    };

    h_flex()
        .id("toolbar")
        .test_support()
        .flex_none()
        .h(px(HEAD))
        .px(px(12.0))
        .gap(px(6.0))
        .items_center()
        .justify_end()
        .border_b_1()
        .border_color(cx.theme().border)
        .when(syncing, |this| {
            this.child(
                div()
                    .id("sync-indicator")
                    .test_support()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .mr(px(4.0))
                    .child(text::text("Syncing…")),
            )
        })
        .children(items.into_iter().map(|(icon, label, action, tip)| {
            let state = state.clone();

            Button::new((ElementId::from("tool"), label))
                .ghost()
                .small()
                .icon(Icon::new(icon).size_4())
                .accessibility_label(tip.clone())
                .tooltip(tip)
                .on_click(move |_, _, cx| {
                    state.update(cx, |s, cx| s.dispatch(action, false, cx));
                })
        }))
}
