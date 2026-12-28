//! Top-right toolbar: grouped message actions, palette trigger, and animated sync control.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    Styled as _, TestSupportExt as _, div, px,
};
use posto_core::shortcuts::{Action, Keymap};

use crate::app::AppState;
use crate::keymap;
use crate::views::{CONTROL, HEAD, RADIUS_MD, sheet_border_color, text};

/// Formats a toolbar button tooltip such as `Archive (e)` or
/// `Archive (e) (3 selected)`.
fn title(keymap: &Keymap, picked: usize, label: &str, action: Action) -> String {
    let mut text = keymap::action_tip(keymap, action, label);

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
            .child(Icon::new(icon).size(px(16.0)));

        div()
            .group(group)
            .child(
                Button::new((ElementId::from("tool"), label))
                    .custom(style)
                    .small()
                    .size(px(CONTROL))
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
            .size(px(CONTROL))
            .disabled(disabled)
            .px_0()
            .child(Icon::new(icon).size(px(16.0)))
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
            .map(|c| c.to_string());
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
            .size(px(CONTROL))
            .px_0()
            .accessibility_label(sync_tip.clone())
            .tooltip(sync_tip)
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| s.dispatch(Action::Sync, false, cx));
            });

        if syncing {
            btn.child(
                Spinner::new()
                    .icon(IconName::RefreshCw)
                    .color(theme.primary)
                    .with_size(px(16.0)),
            )
        } else {
            btn.child(Icon::new(IconName::RefreshCw).size(px(16.0)))
        }
    };

    let palette_button = {
        let state = state.clone();

        Button::new("toolbar-palette")
            .small()
            .h(px(CONTROL))
            .rounded(px(RADIUS_MD))
            .accessibility_label(palette_tip.clone())
            .tooltip(palette_tip)
            .child(div().text_size(px(12.0)).child(text::text(palette_label)))
            .on_click(move |_, _, cx| {
                state.update(cx, |s, cx| s.dispatch(Action::CommandPalette, false, cx));
            })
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
                    .size(px(CONTROL))
                    .rounded(px(CONTROL / 2.0))
                    .px_0()
                    .child(Icon::new(IconName::SquarePen).size(px(16.0)))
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
        .gap(px(8.0))
        .when(syncing, |this| {
            this.child(
                div()
                    .id("sync-indicator")
                    .test_support()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(text::text("Syncing…")),
            )
        })
        .child(palette_button)
        .child(sync_button);

    h_flex()
        .id("toolbar")
        .test_support()
        .flex_none()
        .h(px(HEAD))
        .px(px(12.0))
        .pt(px(5.0))
        .pb(px(4.0))
        .gap(px(8.0))
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(theme.border)
        .child(left_cluster)
        .child(right_cluster)
}
