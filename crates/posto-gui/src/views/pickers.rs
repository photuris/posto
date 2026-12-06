//! Filterable modal pickers: move-to-mailbox, labels, and classifier trays.

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px,
};
use posto_core::classify::Tray;
use posto_core::store::mailbox_groups;

use crate::app::{
    AppState, LabelState, enabled_ids, label_intent, label_removable, label_state, selected_emails,
    tray_label,
};
use crate::views::input::{Ownership, observe_value};
use crate::views::{
    PICKER_WIDTH, RADIUS_LG, RADIUS_SM, categorical_color, role_color, text, tray_color,
};

gpui_kit::actions!(posto_picker, [PickerUp, PickerDown, PickerConfirm]);

/// Fixed key bindings for moving the active row and confirming inside a picker.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("up", PickerUp, Some("Picker || Picker > Input")),
        KeyBinding::new("down", PickerDown, Some("Picker || Picker > Input")),
        KeyBinding::new("enter", PickerConfirm, Some("Picker && !Input")),
    ]
}

/// Which picker modal a [`ListPicker`] instance drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    /// Moves the selected messages into a mailbox group.
    Move,
    /// Toggles label groups on the selected messages; stays open after toggle.
    Label,
    /// Files the selected messages under a classifier tray.
    Classify,
}

/// How a [`PickerRow`]'s color dot is tinted from the active theme.
enum PickerDot {
    /// Mailbox role (when present) or label name via [`role_color`] / [`categorical_color`].
    Mailbox { role: Option<String>, name: String },
    /// Label name via [`categorical_color`].
    Label(String),
    /// Effective classifier tray key via [`tray_color`].
    Tray(String),
}

/// One filtered row displayed inside [`ListPicker`].
struct PickerRow {
    /// Group key or tray key passed back on selection.
    key: String,
    /// Visible row label.
    label: String,
    /// Leading harmonized color dot source.
    dot: PickerDot,
    /// Label-picker specific decoration: `(check_state, blocked)`.
    label_meta: Option<(LabelState, bool)>,
}

/// Filterable list picker shared by the Move, Label, and Classify modals.
pub struct ListPicker {
    /// Central application state.
    state: Entity<AppState>,
    /// Which picker mode this instance represents.
    kind: PickerKind,
    /// Single-line filter input entity.
    filter: Entity<InputState>,
    /// Focus handle for the picker card and its focus trap.
    card_focus: FocusHandle,
    /// Current filter text.
    query: String,
    /// Highlighted row index within the filtered rows.
    index: usize,
    /// Subscriptions on `state` and `filter`.
    _subs: Vec<Subscription>,
}

impl ListPicker {
    /// Opens a Move picker over the enabled accounts' mailbox groups.
    pub fn move_picker(
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(state, PickerKind::Move, window, cx)
    }

    /// Opens a Label picker over role-less and inbox mailbox groups.
    pub fn label_picker(
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(state, PickerKind::Label, window, cx)
    }

    /// Opens a Classify picker over the configured classifier trays.
    pub fn classify_picker(
        state: Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(state, PickerKind::Classify, window, cx)
    }

    /// Creates a new [`ListPicker`] for `kind` and focuses its filter input.
    fn new(
        state: Entity<AppState>,
        kind: PickerKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match kind {
            PickerKind::Move => "Filter mailboxes",
            PickerKind::Label => "Filter labels",
            PickerKind::Classify => "Filter trays",
        };
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let card_focus = cx.focus_handle();
        let (_sync, mut subs) = observe_value(
            &filter,
            window,
            cx,
            |_, _| Ownership::Current,
            |this: &mut Self, value, _, cx| {
                this.query = value;
                this.index = 0;
                cx.notify();
            },
        );

        subs.push(
            cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        ..
                    }
                ) {
                    this.pick_active(cx);
                }
            }),
        );
        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));

        filter.update(cx, |input, cx| input.focus(window, cx));

        Self {
            state,
            kind,
            filter,
            card_focus,
            query: String::new(),
            index: 0,
            _subs: subs,
        }
    }

    /// Returns the focus handle for the picker card container.
    pub fn card_focus_handle(&self) -> &FocusHandle {
        &self.card_focus
    }

    /// Returns the focus handle for the picker's filter input.
    pub fn filter_focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.read(cx).focus_handle(cx)
    }

    /// Modal heading text for this picker kind.
    fn title(&self) -> &'static str {
        match self.kind {
            PickerKind::Move => "Move to…",
            PickerKind::Label => "Labels",
            PickerKind::Classify => "Classify as…",
        }
    }

    /// Computes the currently visible rows matching `self.query`.
    fn rows(&self, cx: &App) -> Vec<PickerRow> {
        let needle = self.query.to_lowercase();
        let s = self.state.read(cx);

        match self.kind {
            PickerKind::Move => {
                let ids = enabled_ids(&s.backend.cfg);

                mailbox_groups(&s.mailboxes, &ids)
                    .into_iter()
                    .filter(|g| g.name.to_lowercase().contains(&needle))
                    .map(|g| {
                        let dot = PickerDot::Mailbox {
                            role: g.role,
                            name: g.name.clone(),
                        };

                        PickerRow {
                            key: g.key,
                            label: g.name,
                            dot,
                            label_meta: None,
                        }
                    })
                    .collect()
            }
            PickerKind::Label => {
                let selected = selected_emails(&s.emails, &s.selection);
                let ids = enabled_ids(&s.backend.cfg);

                mailbox_groups(&s.mailboxes, &ids)
                    .into_iter()
                    .filter(|g| {
                        g.members.iter().all(|(account, id)| {
                            s.mailboxes
                                .iter()
                                .find(|m| m.account_id == *account && m.id == *id)
                                .is_some_and(|m| m.role.as_deref().is_none_or(|r| r == "inbox"))
                        })
                    })
                    .filter(|g| g.name.to_lowercase().contains(&needle))
                    .map(|g| {
                        let blocked = label_intent(&selected, &g.members) == Some(false)
                            && !label_removable(&selected, &g.members);
                        let state = label_state(&selected, &g.members);
                        let dot = PickerDot::Label(g.name.clone());

                        PickerRow {
                            key: g.key,
                            label: g.name,
                            dot,
                            label_meta: Some((state, blocked)),
                        }
                    })
                    .collect()
            }
            PickerKind::Classify => Tray::all(&s.backend.cfg.classify)
                .into_iter()
                .map(|t| (t.as_str().to_string(), tray_label(&s.backend.cfg, &t)))
                .filter(|(_, label)| label.to_lowercase().contains(&needle))
                .map(|(key, label)| {
                    let dot = PickerDot::Tray(key.clone());

                    PickerRow {
                        key,
                        label,
                        dot,
                        label_meta: None,
                    }
                })
                .collect(),
        }
    }

    /// Moves the active row highlight up or down within bounds.
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.rows(cx).len();
        let last = len.saturating_sub(1);
        let active = self.index.min(last);

        self.index = if delta < 0 {
            active.saturating_sub(delta.unsigned_abs())
        } else {
            active.saturating_add(delta as usize).min(last)
        };
        cx.notify();
    }

    /// Picks the currently highlighted row, if any.
    fn pick_active(&self, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        let last = rows.len().saturating_sub(1);
        let active = self.index.min(last);

        if let Some(row) = rows.get(active) {
            self.pick_key(row.key.clone(), cx);
        }
    }

    /// Runs the picker's action for `key`.
    fn pick_key(&self, key: String, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| match self.kind {
            PickerKind::Move => s.move_selected(key, cx),
            PickerKind::Label => s.toggle_label(key, cx),
            PickerKind::Classify => s.classify_selected(Tray::new(key), cx),
        });
    }

    /// Closes this picker and returns focus to the root shell.
    fn close(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            match self.kind {
                PickerKind::Move => s.show_move_picker = false,
                PickerKind::Label => s.show_label_picker = false,
                PickerKind::Classify => s.show_classify_picker = false,
            }

            s.focus_root(cx);
        });
    }
}

impl Render for ListPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let last = rows.len().saturating_sub(1);
        let active = self.index.min(last);
        let title = self.title();
        let is_label = self.kind == PickerKind::Label;
        let filter_for_rows = self.filter.clone();

        let theme = cx.theme();
        let row_elements = rows.into_iter().enumerate().map(|(i, row)| {
            let key_shared = SharedString::from(row.key.clone());
            let key_for_click = row.key;
            let is_active = i == active;
            let blocked = row.label_meta.is_some_and(|(_, b)| b);
            let filter_for_click = filter_for_rows.clone();
            let dot_color = match &row.dot {
                PickerDot::Mailbox {
                    role: Some(role), ..
                } => role_color(Some(role.as_str()), theme),
                PickerDot::Mailbox { role: None, name } | PickerDot::Label(name) => {
                    categorical_color(name, theme)
                }
                PickerDot::Tray(key) => tray_color(key, theme),
            };

            h_flex()
                .id((ElementId::from("picker-row"), key_shared))
                .test_support()
                .relative()
                .w_full()
                .items_center()
                .gap(px(8.0))
                .py(px(6.0))
                .pl(px(12.0))
                .pr(px(10.0))
                .rounded(px(RADIUS_SM))
                .when(blocked, |this| {
                    this.opacity(0.5)
                        .cursor_not_allowed()
                        .tooltip(|window, cx| {
                            Tooltip::new("A message must keep at least one label").build(window, cx)
                        })
                })
                .when(!blocked, |this| this.cursor_pointer())
                .when(is_active, |this| {
                    this.bg(theme.list_active)
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .top(px(5.0))
                                .bottom(px(5.0))
                                .w(px(3.0))
                                .rounded_r(px(2.0))
                                .bg(theme.primary),
                        )
                })
                .when(!is_active, |this| {
                    this.hover(|style| style.bg(theme.list_hover))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.pick_key(key_for_click.clone(), cx);

                    if is_label {
                        filter_for_click.update(cx, |input, cx| input.focus(window, cx));
                    }
                }))
                .when_some(row.label_meta, |this, (state, _)| {
                    let (icon, icon_color) = match state {
                        LabelState::All => (IconName::SquareCheck, theme.primary),
                        LabelState::Some => (IconName::SquareMinus, theme.primary),
                        LabelState::None => (IconName::Square, theme.muted_foreground),
                    };

                    this.child(Icon::new(icon).size_4().text_color(icon_color))
                })
                .child(div().flex_none().size(px(8.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(text::text(row.label)),
                )
        });

        let card = v_flex()
            .id("picker")
            .test_support()
            .key_context("Modal Picker")
            .w(px(PICKER_WIDTH))
            .max_h(px(540.0))
            .p(px(12.0))
            .gap(px(8.0))
            .rounded(px(RADIUS_LG))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &PickerUp, _, cx| {
                this.step(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerDown, _, cx| {
                this.step(1, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerConfirm, _, cx| {
                this.pick_active(cx);
            }))
            .child(
                div()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(text::text(title)),
            )
            .child(Input::new(&self.filter).id("picker-filter").small())
            .child(
                v_flex()
                    .id("picker-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(2.0))
                    .children(row_elements),
            )
            .focus_trap("picker", &self.card_focus);

        div()
            .id("picker-scrim")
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
                this.close(cx);
            }))
            .child(card)
    }
}
