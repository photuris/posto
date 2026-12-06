//! Small yes/no confirmation modal driven by [`AppState::confirm`].

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding, MouseButton,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window, div, px,
};

use crate::app::AppState;
use crate::views::{DIALOG_MAX_WIDTH, RADIUS_LG, text};

gpui_kit::actions!(posto_confirm, [ConfirmAccept, ConfirmCancel]);

/// Fixed key bindings for the confirmation modal, independent of user
/// shortcut overrides.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("enter", ConfirmAccept, Some("Confirm")),
        KeyBinding::new("escape", ConfirmCancel, Some("Confirm")),
    ]
}

/// Modal confirmation dialog with title, body, Cancel, and a primary accept
/// button.
pub struct ConfirmView {
    /// Central application state.
    state: Entity<AppState>,
    /// Focus handle for the modal card and its focus trap.
    focus: FocusHandle,
    /// Last button variant passed to `confirm-accept` (for UI tests).
    #[cfg(test)]
    last_accept_variant: Option<ButtonVariant>,
    /// Subscription observing `state`.
    _sub: Subscription,
}

impl ConfirmView {
    /// Creates a new [`ConfirmView`] and immediately focuses the modal card.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let sub = cx.observe(&state, |_, _, cx| cx.notify());

        window.focus(&focus, cx);

        Self {
            state,
            focus,
            #[cfg(test)]
            last_accept_variant: None,
            _sub: sub,
        }
    }

    /// Returns the last [`ButtonVariant`] rendered on `confirm-accept`.
    #[cfg(test)]
    pub fn last_accept_variant(&self) -> Option<ButtonVariant> {
        self.last_accept_variant
    }

    /// Returns the focus handle for the confirmation card.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Closes the confirmation modal and runs its accepted action when
    /// `accept` is true.
    fn finish(&self, accept: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            let pending = s.confirm.take();

            s.focus_root(cx);

            if let (true, Some(confirm)) = (accept, pending) {
                s.accept(confirm.on_accept, cx);
            }
        });
    }
}

impl Render for ConfirmView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(confirm) = self.state.read(cx).confirm.clone() else {
            return div().into_any_element();
        };
        let variant = if confirm.is_destructive() {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Primary
        };
        #[cfg(test)]
        {
            self.last_accept_variant = Some(variant);
        }
        let accept_label = confirm.accept_label;
        let card = v_flex()
            .id("confirm")
            .test_support()
            .key_context("Modal Confirm")
            .w(px(DIALOG_MAX_WIDTH))
            .max_w_full()
            .p(px(14.0))
            .gap(px(10.0))
            .rounded(px(RADIUS_LG))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &ConfirmAccept, _, cx| {
                this.finish(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ConfirmCancel, _, cx| {
                this.finish(false, cx);
            }))
            .child(
                div()
                    .text_base()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(text::text(confirm.title)),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(text::text(confirm.body)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.0))
                    .child(text::labelled(
                        Button::new("confirm-cancel")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.finish(false, cx);
                            })),
                        "Cancel",
                    ))
                    .child(text::labelled(
                        Button::new("confirm-accept")
                            .with_variant(variant)
                            .small()
                            .label(accept_label.clone())
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.finish(true, cx);
                            })),
                        accept_label,
                    )),
            )
            .focus_trap("confirm", &self.focus);

        div()
            .id("confirm-scrim")
            .test_support()
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().overlay)
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.finish(false, cx);
            }))
            .child(card)
            .into_any_element()
    }
}
