//! Right-click context menu driven by [`AppState::menu`].

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    MouseButton, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window, anchored, div, point, px,
};
use posto_core::shortcuts::{Action, Keymap};
use posto_core::store::EmailSummary;

use crate::app::{AppState, MenuKind, selected_emails};
use crate::keymap;
use crate::views::{MENU_MIN_WIDTH, RADIUS_MD, text};

/// Leading Lucide icon for a message context-menu action.
fn action_icon(action: Action, label: &str) -> IconName {
    match action {
        Action::Reply => IconName::Reply,
        Action::ReplyAll => IconName::ReplyAll,
        Action::ToggleRead if label == "Mark read" => IconName::MailOpen,
        Action::ToggleRead => IconName::Mail,
        Action::ToggleFlag => IconName::Flag,
        Action::Move => IconName::FolderInput,
        Action::Label => IconName::Tag,
        Action::Classify => IconName::Sparkles,
        Action::Archive => IconName::Archive,
        Action::Junk => IconName::Ban,
        Action::Delete | Action::DeleteConfirmed => IconName::Trash,
        _ => IconName::Command,
    }
}

/// Hairline horizontal separator between context-menu action groups.
fn menu_separator(cx: &App) -> gpui_kit::AnyElement {
    div()
        .h(px(1.0))
        .w_full()
        .my(px(4.0))
        .bg(cx.theme().border)
        .into_any_element()
}

gpui_kit::actions!(posto_menu, [MenuClose]);

/// Fixed key binding for the context menu.
pub fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new("escape", MenuClose, Some("ContextMenu"))]
}

/// Returns the ordered right-click context menu entries for `selected`, with
/// each action's first shortcut chord from `keymap`.
pub fn message_menu_items(
    selected: &[&EmailSummary],
    keymap: &Keymap,
) -> Vec<(&'static str, String, Action, Option<String>)> {
    if selected.is_empty() {
        return Vec::new();
    }

    let mut items = Vec::with_capacity(if selected.len() == 1 { 10 } else { 8 });
    let mut push = |id: &'static str, label: &str, action: Action| {
        let chord = keymap.chord_for(action).map(|c| keymap::chord_text(&c));

        items.push((id, label.to_string(), action, chord));
    };

    if selected.len() == 1 {
        push("menu-reply", "Reply", Action::Reply);
        push("menu-reply-all", "Reply all", Action::ReplyAll);
    }

    let read_label = if selected.iter().any(|e| e.is_unread()) {
        "Mark read"
    } else {
        "Mark unread"
    };
    let flag_label = if selected.iter().any(|e| !e.is_flagged()) {
        "Flag"
    } else {
        "Unflag"
    };

    push("menu-toggle-read", read_label, Action::ToggleRead);
    push("menu-toggle-flag", flag_label, Action::ToggleFlag);
    push("menu-move", "Move…", Action::Move);
    push("menu-label", "Labels…", Action::Label);
    push("menu-classify", "Classify as…", Action::Classify);
    push("menu-archive", "Archive", Action::Archive);
    push("menu-junk", "Junk", Action::Junk);
    push("menu-delete", "Delete", Action::Delete);

    items
}

/// Transparent backdrop and anchored popup menu shown at the right-click
/// position, kept inside the window bounds.
pub struct ContextMenuView {
    /// Central application state.
    state: Entity<AppState>,
    /// Focus handle for the open menu.
    focus: FocusHandle,
    /// Subscription observing `state`.
    _sub: Subscription,
}

impl ContextMenuView {
    /// Creates a new [`ContextMenuView`] and immediately focuses it.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let sub = cx.observe(&state, |_, _, cx| cx.notify());

        window.focus(&focus, cx);

        Self {
            state,
            focus,
            _sub: sub,
        }
    }

    /// Returns the focus handle for the menu card.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Closes the menu, optionally requesting focus back to the root shell.
    fn close(&self, refocus: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.menu = None;

            if refocus {
                s.focus_root(cx);
            } else {
                cx.notify();
            }
        });
    }

    /// Builds a left-aligned menu action button with leading icon, optional
    /// right-aligned `<kbd>` shortcut hint, and destructive danger tint when set.
    fn item_button(
        id: &'static str,
        icon: IconName,
        label: String,
        chord: Option<String>,
        destructive: bool,
        cx: &App,
        on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let icon_color = if destructive {
            theme.danger
        } else {
            theme.muted_foreground
        };
        let label_color = if destructive {
            theme.danger
        } else {
            theme.foreground
        };
        let btn = if destructive {
            let style = ButtonCustomVariant::new(cx)
                .color(theme.transparent)
                .foreground(theme.danger)
                .hover(theme.danger.opacity(0.12))
                .active(theme.danger.opacity(0.20));

            Button::new(id).custom(style)
        } else {
            Button::new(id).ghost()
        };

        btn.small()
            .w_full()
            .accessibility_label(label.clone())
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .child(Icon::new(icon).size(px(14.0)).text_color(icon_color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(label_color)
                                    .child(text::text(label)),
                            ),
                    )
                    .when_some(chord, |this, hint| {
                        this.child(
                            div()
                                .flex_none()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(theme.secondary)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(text::text(hint)),
                        )
                    }),
            )
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_click(window, cx);
            })
    }
}

impl Render for ContextMenuView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.state.read(cx).menu.clone() else {
            return div().into_any_element();
        };
        let state = self.state.clone();
        let mut items = Vec::new();

        match menu.kind {
            MenuKind::Empty { name, .. } => {
                items.push(
                    Self::item_button(
                        "menu-empty",
                        IconName::Trash,
                        format!("Empty {name}…"),
                        None,
                        true,
                        cx,
                        move |_, cx| {
                            state.update(cx, |s, cx| s.confirm_empty(cx));
                        },
                    )
                    .into_any_element(),
                );
            }
            MenuKind::Messages => {
                let menu_entries = {
                    let s = self.state.read(cx);
                    let selected = selected_emails(&s.emails, &s.selection);

                    message_menu_items(&selected, &s.keymap)
                };

                for (id, label, action, chord) in menu_entries {
                    if matches!(action, Action::Move | Action::Junk) && !items.is_empty() {
                        items.push(menu_separator(cx));
                    }

                    let icon = action_icon(action, &label);
                    let destructive = matches!(action, Action::Delete | Action::DeleteConfirmed);
                    let state = state.clone();

                    items.push(
                        Self::item_button(id, icon, label, chord, destructive, cx, move |_, cx| {
                            state.update(cx, |s, cx| s.menu_action(action, cx));
                        })
                        .into_any_element(),
                    );
                }
            }
        }

        let card = v_flex()
            .id("context-menu")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Modal ContextMenu")
            .min_w(px(MENU_MIN_WIDTH))
            .max_h(px(360.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(RADIUS_MD))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &MenuClose, _, cx| {
                this.close(true, cx);
            }))
            .children(items);

        div()
            .id("context-menu-backdrop")
            .test_support()
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close(false, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.close(false, cx);
                }),
            )
            .child(
                anchored()
                    .position(point(px(menu.x as f32), px(menu.y as f32)))
                    .snap_to_window_with_margin(px(4.0))
                    .child(card),
            )
            .into_any_element()
    }
}
