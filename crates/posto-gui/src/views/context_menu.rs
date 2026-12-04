//! Right-click context menu driven by [`AppState::menu`].

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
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

    /// Builds a left-aligned menu action button with an optional right-aligned
    /// shortcut chord hint.
    fn item_button(
        id: &'static str,
        label: String,
        chord: Option<String>,
        cx: &App,
        on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        Button::new(id)
            .ghost()
            .small()
            .w_full()
            .accessibility_label(label.clone())
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(text::text(label)),
                    )
                    .when_some(chord, |this, hint| {
                        this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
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
                        format!("Empty {name}…"),
                        None,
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
                    let state = state.clone();

                    items.push(
                        Self::item_button(id, label, chord, cx, move |_, cx| {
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
