//! Right-click context menu driven by [`AppState::menu`].

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::{
    Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding, MouseButton,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window, anchored, div, point, px,
};
use posto_core::shortcuts::Action;

use crate::app::{AppState, MenuKind};
use crate::views::{MENU_MIN_WIDTH, RADIUS_MD, text};

gpui_kit::actions!(posto_menu, [MenuClose]);

/// Fixed key binding for the context menu.
pub fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new("escape", MenuClose, Some("ContextMenu"))]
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

    /// Builds a left-aligned menu action button.
    fn item_button(
        id: &'static str,
        label: String,
        on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        Button::new(id)
            .ghost()
            .small()
            .w_full()
            .accessibility_label(label.clone())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .child(text::text(label)),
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
                    Self::item_button("menu-empty", format!("Empty {name}…"), move |_, cx| {
                        state.update(cx, |s, cx| s.confirm_empty(cx));
                    })
                    .into_any_element(),
                );
            }
            MenuKind::Messages => {
                let state_archive = state.clone();
                let state_delete = state;

                items.push(
                    Self::item_button("menu-archive", "Archive".into(), move |_, cx| {
                        state_archive.update(cx, |s, cx| s.menu_action(Action::Archive, cx));
                    })
                    .into_any_element(),
                );
                items.push(
                    Self::item_button("menu-delete", "Delete".into(), move |_, cx| {
                        state_delete.update(cx, |s, cx| s.menu_action(Action::Delete, cx));
                    })
                    .into_any_element(),
                );
            }
        }

        let card = v_flex()
            .id("context-menu")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Modal ContextMenu")
            .min_w(px(MENU_MIN_WIDTH))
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
