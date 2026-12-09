//! Top-right toolbar: grouped message actions, palette trigger, and animated sync control.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div, px,
};
use posto_core::shortcuts::{Action, Keymap};

use crate::app::AppState;
use crate::keymap;
use crate::views::{HEAD, RADIUS_MD, RADIUS_SM, sheet_border_color, text};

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

/// Renders a standard ghost icon action button in the toolbar (or a
/// danger-tinted hover icon button when `danger_hover` is true).
#[allow(clippy::too_many_arguments)]
fn action_button(
    state: Entity<AppState>,
    icon: IconName,
    label: &'static str,
    action: Action,
    tip: String,
    disabled: bool,
    danger_hover: bool,
    cx: &App,
) -> gpui_kit::AnyElement {
    let theme = cx.theme();
    let danger = theme.danger;

    if danger_hover {
        let group = SharedString::from(format!("tool-danger-{label}"));
        let style = ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.foreground)
            .hover(danger.opacity(0.14))
            .active(danger.opacity(0.22));
        let icon_el = div()
            .flex()
            .items_center()
            .justify_center()
            .when(!disabled, |el| {
                el.group_hover(group.clone(), move |s| s.text_color(danger))
            })
            .child(Icon::new(icon).size_4());

        div()
            .group(group)
            .child(
                Button::new((ElementId::from("tool"), label))
                    .custom(style)
                    .small()
                    .w(px(28.0))
                    .px(px(0.0))
                    .disabled(disabled)
                    .accessibility_label(tip.clone())
                    .tooltip(tip)
                    .child(icon_el)
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.dispatch(action, false, cx));
                    }),
            )
            .into_any_element()
    } else {
        Button::new((ElementId::from("tool"), label))
            .ghost()
            .small()
            .disabled(disabled)
            .icon(Icon::new(icon).size_4())
            .accessibility_label(tip.clone())
            .tooltip(tip)
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| s.dispatch(action, false, cx));
            })
            .into_any_element()
    }
}

/// Renders the action toolbar above the reader pane.
pub fn render(state: Entity<AppState>, cx: &App) -> impl IntoElement + use<> {
    let (
        syncing,
        picked,
        sidebar_open,
        compose_tip,
        reply_tip,
        reply_all_tip,
        archive_tip,
        junk_tip,
        delete_tip,
        sync_tip,
        palette_label,
        palette_tip,
    ) = {
        let s = state.read(cx);
        let picked = s.selection.len();
        let syncing = s.is_syncing();
        let sidebar_open = s.sidebar_open;
        let palette_chord = s
            .keymap
            .chord_for(Action::CommandPalette)
            .map(|c| keymap::chord_text(&c));
        let palette_label = palette_chord.unwrap_or_else(|| "Commands".to_string());
        let palette_tip = title(&s.keymap, 0, "Command palette", Action::CommandPalette);

        (
            syncing,
            picked,
            sidebar_open,
            title(&s.keymap, picked, "Compose", Action::Compose),
            title(&s.keymap, picked, "Reply", Action::Reply),
            title(&s.keymap, picked, "Reply all", Action::ReplyAll),
            title(&s.keymap, picked, "Archive", Action::Archive),
            title(&s.keymap, picked, "Junk", Action::Junk),
            title(&s.keymap, picked, "Delete", Action::Delete),
            title(&s.keymap, picked, "Sync", Action::Sync),
            palette_label,
            palette_tip,
        )
    };

    let no_selection = picked == 0;
    let theme = cx.theme();
    let sync_button = {
        let state = state.clone();
        let btn = Button::new((ElementId::from("tool"), "Sync"))
            .ghost()
            .small()
            .accessibility_label(sync_tip.clone())
            .tooltip(sync_tip)
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| s.dispatch(Action::Sync, false, cx));
            });

        if syncing {
            btn.icon(
                Spinner::new()
                    .icon(IconName::RefreshCw)
                    .color(theme.primary)
                    .small(),
            )
        } else {
            btn.icon(Icon::new(IconName::RefreshCw).size_4())
        }
    };

    let palette_pill = {
        let state = state.clone();

        h_flex()
            .id("toolbar-palette")
            .test_support()
            .flex_none()
            .items_center()
            .gap(px(5.0))
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(RADIUS_SM))
            .bg(theme.secondary)
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover).text_color(theme.foreground))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(palette_tip.clone()).build(window, cx)
            })
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| s.dispatch(Action::CommandPalette, false, cx));
            })
            .child(Icon::new(IconName::Command).size(px(12.0)))
            .child(text::text(palette_label))
    };

    let capsule_border = sheet_border_color(theme);
    let reply_capsule = h_flex()
        .id("toolbar-reply-capsule")
        .test_support()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(RADIUS_MD))
        .bg(theme.secondary)
        .border_1()
        .border_color(capsule_border)
        .child(action_button(
            state.clone(),
            IconName::Reply,
            "Reply",
            Action::Reply,
            reply_tip,
            no_selection,
            false,
            cx,
        ))
        .child(action_button(
            state.clone(),
            IconName::ReplyAll,
            "Reply all",
            Action::ReplyAll,
            reply_all_tip,
            no_selection,
            false,
            cx,
        ));
    let disposition_capsule = h_flex()
        .id("toolbar-disposition-capsule")
        .test_support()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(RADIUS_MD))
        .bg(theme.secondary)
        .border_1()
        .border_color(capsule_border)
        .child(action_button(
            state.clone(),
            IconName::Archive,
            "Archive",
            Action::Archive,
            archive_tip,
            no_selection,
            false,
            cx,
        ))
        .child(action_button(
            state.clone(),
            IconName::Ban,
            "Junk",
            Action::Junk,
            junk_tip,
            no_selection,
            false,
            cx,
        ))
        .child(action_button(
            state.clone(),
            IconName::Trash,
            "Delete",
            Action::Delete,
            delete_tip,
            no_selection,
            true,
            cx,
        ));

    let left_cluster = h_flex()
        .items_center()
        .gap(px(8.0))
        .when(!sidebar_open, |this| {
            let state_compose = state.clone();

            this.child(
                Button::new((ElementId::from("tool"), "Compose"))
                    .primary()
                    .small()
                    .icon(Icon::new(IconName::SquarePen).size_4())
                    .accessibility_label(compose_tip.clone())
                    .tooltip(compose_tip)
                    .on_click(move |_, _, cx| {
                        state_compose.update(cx, |s, cx| s.dispatch(Action::Compose, false, cx));
                    }),
            )
        })
        .child(reply_capsule)
        .child(disposition_capsule);

    let right_cluster = h_flex()
        .items_center()
        .gap(px(6.0))
        .when(syncing, |this| {
            this.child(
                div()
                    .id("sync-indicator")
                    .test_support()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .mr(px(2.0))
                    .child(text::text("Syncing…")),
            )
        })
        .child(palette_pill)
        .child(sync_button);

    h_flex()
        .id("toolbar")
        .test_support()
        .flex_none()
        .h(px(HEAD))
        .px(px(12.0))
        .gap(px(8.0))
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(theme.border)
        .child(left_cluster)
        .child(right_cluster)
}
