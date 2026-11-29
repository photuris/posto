//! Shortcuts page: editable comma-separated chords per action, with validation.

use std::collections::BTreeMap;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, px,
};
use posto_core::shortcuts::{Action, Chord, Keymap};

use crate::keymap::{self, ALL_ACTIONS};
use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::text;

use super::SettingsDraft;

/// The effective chord text of every action, in settings order.
pub fn chord_rows(overrides: &BTreeMap<String, String>) -> Vec<(Action, String)> {
    let map = Keymap::from_config(overrides).unwrap_or_else(|_| Keymap::defaults());

    ALL_ACTIONS
        .into_iter()
        .map(|a| {
            let text: Vec<_> = map.chords_for(a).iter().map(keymap::chord_text).collect();

            (a, text.join(", "))
        })
        .collect()
}

/// Parses every row's comma-separated chords; `None` marks text that is not a shortcut.
pub fn parse_rows(rows: &[(Action, String)]) -> Vec<Option<Vec<Chord>>> {
    rows.iter()
        .map(|(_, text)| Keymap::parse_chords(text).ok())
        .collect()
}

/// A message per row that is invalid or shares its chord with another action.
pub fn row_errors(rows: &[(Action, String)], parsed: &[Option<Vec<Chord>>]) -> Vec<Option<String>> {
    parsed
        .iter()
        .enumerate()
        .map(|(i, chord)| match chord {
            None => Some("Not a valid shortcut, e.g. ctrl+k".to_string()),
            Some(chords) => parsed
                .iter()
                .enumerate()
                .find(|(j, other)| {
                    *j != i
                        && other
                            .as_ref()
                            .is_some_and(|o| o.iter().any(|c| chords.contains(c)))
                })
                .map(|(j, _)| format!("Also used by {}", keymap::action_label(rows[j].0))),
        })
        .collect()
}

/// Shortcuts settings page entity owning one [`InputState`] per shortcut row.
pub struct ShortcutsPage {
    /// Shared settings draft holding the editable shortcut rows.
    draft: Entity<SettingsDraft>,
    /// Per-action `(action, input_state, sync)` rows in [`ALL_ACTIONS`] order.
    inputs: Vec<(Action, Entity<InputState>, ValueSync)>,
    /// Last reset revision synced into `inputs`.
    last_reset_rev: u64,
    /// Subscriptions on `draft` and every shortcut input.
    _subs: Vec<Subscription>,
}

impl ShortcutsPage {
    /// Creates a [`ShortcutsPage`] seeded from `draft`'s shortcut rows.
    pub(crate) fn new(
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (rows, reset_rev) = {
            let d = draft.read(cx);

            (d.rows.clone(), d.reset_rev)
        };
        let mut inputs = Vec::with_capacity(rows.len());
        let mut subs = Vec::new();

        for (i, (action, initial_text)) in rows.into_iter().enumerate() {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial_text));
            let (sync, input_subs) = observe_value(
                &input,
                window,
                cx,
                move |this: &mut Self, cx| {
                    let d = this.draft.read(cx);

                    if d.reset_rev != this.last_reset_rev {
                        Ownership::Replace(
                            d.rows.get(i).map(|(_, t)| t.clone()).unwrap_or_default(),
                        )
                    } else {
                        Ownership::Current
                    }
                },
                move |this: &mut Self, value, _, cx| {
                    this.draft.update(cx, |d, cx| {
                        if let Some(row) = d.rows.get_mut(i) {
                            row.1 = value;
                            cx.notify();
                        }
                    });
                },
            );

            subs.extend(input_subs);
            inputs.push((action, input, sync));
        }

        subs.push(cx.observe_in(&draft, window, |this, draft, window, cx| {
            let (reset_rev, rows) = {
                let d = draft.read(cx);

                (d.reset_rev, d.rows.clone())
            };

            if reset_rev != this.last_reset_rev {
                this.last_reset_rev = reset_rev;

                for ((_, input, sync), (_, text)) in this.inputs.iter().zip(rows) {
                    sync.set_value(input, text, window, cx);
                }
            }

            cx.notify();
        }));

        Self {
            draft,
            inputs,
            last_reset_rev: reset_rev,
            _subs: subs,
        }
    }
}

impl Render for ShortcutsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.draft.read(cx).rows.clone();
        let errors = row_errors(&current, &parse_rows(&current));
        let rows: Vec<_> = self
            .inputs
            .iter()
            .enumerate()
            .map(|(i, (action, input, _))| {
                let label = keymap::action_label(*action);
                let name = keymap::action_name(*action);
                let err = errors.get(i).cloned().flatten();
                let invalid = err.is_some();

                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(180.0))
                            .flex_none()
                            .child(text::text(label.clone())),
                    )
                    .child(
                        div().w(px(220.0)).flex_none().child(
                            Input::new(input)
                                .id((ElementId::from("shortcut-input"), SharedString::from(name)))
                                .aria_label(label)
                                .small()
                                .when(invalid, |this| this.border_color(cx.theme().danger)),
                        ),
                    )
                    .when_some(err, |this, e| {
                        this.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(cx.theme().danger)
                                .child(text::text(e)),
                        )
                    })
            })
            .collect();

        v_flex().w_full().gap(px(8.0)).children(rows)
    }
}
