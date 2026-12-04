//! Classification page: the Jev switch and key, tuning, tray mailboxes,
//! keep-in-inbox and the per-account opt-in.

use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputContentType, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px,
};
use posto_core::classify::Tray;
use posto_core::classify::jev::tray_criteria;
use posto_core::config::{ClassifyConfig, Secrets};
use posto_core::store::SenderTray;

use crate::app::{AppState, tray_label};
use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::text;

use super::{SettingsDraft, error_line, hint, section_heading};

/// The trays with a mailbox of their own; spam always goes to Junk.
fn filed(c: &ClassifyConfig) -> Vec<Tray> {
    Tray::all(c)
        .into_iter()
        .filter(|t| *t != Tray::SPAM)
        .collect()
}

/// What is wrong with the classifier settings, if anything.
pub fn problems(c: &ClassifyConfig) -> Option<String> {
    if c.model.trim().is_empty() {
        return Some("Enter the Jev model name.".into());
    }

    if !(0.0..=1.0).contains(&c.unsure_margin) {
        return Some("The unsure margin must be between 0 and 1.".into());
    }

    if !(1..=5).contains(&c.flag_urgency_at) {
        return Some("The flag threshold must be between 1 and 5.".into());
    }

    if c.trays.contains_key(Tray::SPAM.as_str()) {
        return Some("Spam always goes to Junk; it cannot have a tray mailbox.".into());
    }

    if let Err(e) = tray_criteria(c) {
        return Some(e.to_string());
    }

    let filed = filed(c);
    let names: Vec<String> = filed
        .iter()
        .map(|t| {
            c.trays
                .get(t.as_str())
                .map(|n| n.trim().to_lowercase())
                .unwrap_or_default()
        })
        .collect();
    let unsure = c.unsure_mailbox.trim().to_lowercase();

    for (i, name) in names.iter().enumerate() {
        if name.is_empty() {
            return Some("Every tray needs a mailbox name.".into());
        }

        if *name == "inbox" || *name == unsure {
            return Some(format!(
                "{:?} cannot be a tray mailbox.",
                c.trays[filed[i].as_str()].trim()
            ));
        }

        if names[..i].contains(name) {
            return Some(format!(
                "Two trays use the mailbox {:?}.",
                c.trays[filed[i].as_str()].trim()
            ));
        }
    }

    None
}

/// Parses the two numeric fields as typed and stores them in `c`.
///
/// The page keeps the raw text of both inputs, so text that is not a number
/// is an error here instead of being dropped and leaving the old value.
pub fn apply_numbers(c: &mut ClassifyConfig, margin: &str, urgency: &str) -> Result<(), String> {
    c.unsure_margin = margin
        .trim()
        .parse()
        .map_err(|_| "The unsure margin must be a number between 0 and 1.".to_string())?;
    c.flag_urgency_at = urgency
        .trim()
        .parse()
        .map_err(|_| "The flag threshold must be a whole number between 1 and 5.".to_string())?;

    Ok(())
}

/// Strips stray spaces from the names the user typed.
pub fn tidy(c: &mut ClassifyConfig) {
    c.model = c.model.trim().to_string();
    c.unsure_mailbox = c.unsure_mailbox.trim().to_string();

    for name in c.trays.values_mut() {
        *name = name.trim().to_string();
    }
}

/// The next opt-in state when an account's checkbox is clicked: follow the
/// global switch, then on, then off, then back.
fn cycle(state: Option<bool>) -> Option<bool> {
    match state {
        None => Some(true),
        Some(true) => Some(false),
        Some(false) => None,
    }
}

/// The page's label for a tray: its key with spaces, capitalised
/// (`needs_reply` is "Needs reply").
fn tray_title(tray: &Tray) -> String {
    let words = tray.as_str().replace('_', " ");
    let mut chars = words.chars();

    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Classification settings page entity.
pub struct ClassificationPage {
    /// Central application state.
    state: Entity<AppState>,
    /// Shared settings draft.
    draft: Entity<SettingsDraft>,
    /// Whether the inline TypeSafe API key entry row is open.
    key_open: bool,
    /// Unsaved TypeSafe API key currently typed.
    key_value: String,
    /// Transient masked input for the API key; dropped when `key_open` is false.
    key_input: Option<(Entity<InputState>, ValueSync, Vec<Subscription>)>,
    /// Bumped after saving a key to re-read credential state.
    key_rev: u32,
    /// Error from saving the API key.
    key_error: Option<String>,
    /// Model name input state.
    model_input: Entity<InputState>,
    /// Unsure margin input state.
    margin_input: Entity<InputState>,
    /// Flag urgency threshold input state.
    urgency_input: Entity<InputState>,
    /// One mailbox-name input state per non-spam tray.
    tray_inputs: Vec<(Tray, Entity<InputState>)>,
    /// Remembered sender-to-tray rules loaded from the store.
    sender_trays: Vec<SenderTray>,
    /// Error loading or forgetting a remembered sender rule.
    sender_error: Option<String>,
    /// Subscriptions on `draft`, `state`, and persistent inputs.
    _subs: Vec<Subscription>,
}

impl ClassificationPage {
    /// Creates a [`ClassificationPage`] initialised from `draft`.
    pub(crate) fn new(
        state: Entity<AppState>,
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (model, margin, urgency, trays) = {
            let d = draft.read(cx);
            let c = &d.cfg.classify;
            let trays: Vec<(Tray, String)> = filed(c)
                .into_iter()
                .map(|t| {
                    let val = c.trays.get(t.as_str()).cloned().unwrap_or_default();

                    (t, val)
                })
                .collect();

            (
                c.model.clone(),
                d.margin_text.clone(),
                d.urgency_text.clone(),
                trays,
            )
        };
        let mut subs = Vec::new();
        let model_input = cx.new(|cx| InputState::new(window, cx).default_value(model));
        let (_model_sync, model_subs) = observe_value(
            &model_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this: &mut Self, value, _, cx| {
                this.draft.update(cx, |d, cx| {
                    d.cfg.classify.model = value;
                    cx.notify();
                });
            },
        );
        subs.extend(model_subs);

        let margin_input = cx.new(|cx| InputState::new(window, cx).default_value(margin));
        let (_margin_sync, margin_subs) = observe_value(
            &margin_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this: &mut Self, value, _, cx| {
                this.draft.update(cx, |d, cx| {
                    d.margin_text = value;
                    cx.notify();
                });
            },
        );
        subs.extend(margin_subs);

        let urgency_input = cx.new(|cx| InputState::new(window, cx).default_value(urgency));
        let (_urgency_sync, urgency_subs) = observe_value(
            &urgency_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this: &mut Self, value, _, cx| {
                this.draft.update(cx, |d, cx| {
                    d.urgency_text = value;
                    cx.notify();
                });
            },
        );
        subs.extend(urgency_subs);

        let mut tray_inputs = Vec::with_capacity(trays.len());

        for (tray, initial) in trays {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
            let key = tray.as_str().to_string();
            let (_sync, tray_subs) = observe_value(
                &input,
                window,
                cx,
                |_, _| Ownership::Current,
                move |this: &mut Self, value, _, cx| {
                    let key = key.clone();

                    this.draft.update(cx, |d, cx| {
                        d.cfg.classify.trays.insert(key, value);
                        cx.notify();
                    });
                },
            );

            subs.extend(tray_subs);
            tray_inputs.push((tray, input));
        }

        subs.push(cx.observe(&draft, |_, _, cx| cx.notify()));
        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));

        let (sender_trays, sender_error) = match state.read(cx).backend.store.sender_trays() {
            Ok(rows) => (rows, None),
            Err(e) => (
                Vec::new(),
                Some(format!("Could not load remembered senders: {e}")),
            ),
        };

        Self {
            state,
            draft,
            key_open: false,
            key_value: String::new(),
            key_input: None,
            key_rev: 0,
            key_error: None,
            model_input,
            margin_input,
            urgency_input,
            tray_inputs,
            sender_trays,
            sender_error,
            _subs: subs,
        }
    }

    /// Toggles the inline TypeSafe API key panel, creating or dropping its input.
    fn toggle_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.key_open = !self.key_open;

        if self.key_open {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste API key")
                    .masked(true)
                    .default_value(self.key_value.clone())
            });
            let (sync, subs) = observe_value(
                &input,
                window,
                cx,
                |this: &mut Self, _| {
                    if this.key_open {
                        Ownership::Current
                    } else {
                        Ownership::Stale
                    }
                },
                |this: &mut Self, value, _, cx| {
                    this.key_value = value;
                    cx.notify();
                },
            );

            input.update(cx, |state, cx| state.focus(window, cx));
            self.key_input = Some((input, sync, subs));
        } else {
            self.key_input = None;
        }

        cx.notify();
    }

    /// Saves the entered TypeSafe API key to `secrets.toml` (skipped in UI test mode).
    fn save_key(&mut self, cx: &mut Context<Self>) {
        let key = self.key_value.trim().to_string();

        if key.is_empty() {
            self.key_error = Some("Enter a key first".into());
            cx.notify();

            return;
        }

        if self.state.read(cx).backend.ui_test {
            self.state.update(cx, |s, cx| {
                s.set_status("UI test mode: the key is not stored.", cx);
            });
            self.key_open = false;
            self.key_input = None;
            self.key_value.clear();
            cx.notify();

            return;
        }

        match Secrets::set_typesafe_key(&key) {
            Ok(()) => {
                self.key_rev += 1;
                self.key_error = None;
                self.key_open = false;
                self.key_input = None;
                self.key_value.clear();
            }
            Err(e) => {
                self.key_error = Some(e.to_string());
            }
        }

        cx.notify();
    }

    /// Forgets a remembered sender rule in the store and reloads the list on
    /// success, or records the error while keeping the row visible on failure.
    fn forget_sender(&mut self, sender: &str, cx: &mut Context<Self>) {
        let store = self.state.read(cx).backend.store.clone();

        match store.forget_sender_tray(sender) {
            Ok(_) => match store.sender_trays() {
                Ok(rows) => {
                    self.sender_error = None;
                    self.sender_trays = rows;
                }
                Err(e) => {
                    self.sender_error = Some(format!("Could not reload remembered senders: {e}"));
                }
            },
            Err(e) => {
                self.sender_error = Some(format!("Could not forget sender: {e}"));
            }
        }

        cx.notify();
    }
}

impl Render for ClassificationPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_test = self.state.read(cx).backend.ui_test;
        let _ = self.key_rev;
        let (cfg, margin_text, urgency_text) = {
            let d = self.draft.read(cx);

            (d.cfg.clone(), d.margin_text.clone(), d.urgency_text.clone())
        };
        let c = &cfg.classify;
        let key_set = !ui_test && Secrets::typesafe_key().ok().flatten().is_some();
        let mut typed = c.clone();
        let error = apply_numbers(&mut typed, &margin_text, &urgency_text)
            .err()
            .or_else(|| problems(&typed));
        let draft_for_enable = self.draft.clone();
        let key_status = if ui_test {
            "Not needed (UI test mode)"
        } else if key_set {
            "Key configured"
        } else {
            "No key configured"
        };
        let tray_rows: Vec<_> = self
            .tray_inputs
            .iter()
            .map(|(tray, input)| {
                let title = tray_title(tray);
                let key = tray.as_str().to_string();
                let keep = c.keep_in_inbox.iter().any(|k| k == tray.as_str());
                let draft = self.draft.clone();

                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(150.0))
                            .flex_none()
                            .child(text::text(title.clone())),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(input)
                                .id((
                                    ElementId::from("classify-tray"),
                                    SharedString::from(key.clone()),
                                ))
                                .aria_label(title.clone())
                                .small(),
                        ),
                    )
                    .child(
                        Checkbox::new((
                            ElementId::from("classify-keep"),
                            SharedString::from(key.clone()),
                        ))
                        .checked(keep)
                        .accessibility_label(format!("{title}: Keep in inbox"))
                        .child(text::text("Keep in inbox"))
                        .on_change(move |checked, _, cx| {
                            let key = key.clone();
                            let checked = *checked;

                            draft.update(cx, |d, cx| {
                                let keep_list = &mut d.cfg.classify.keep_in_inbox;

                                keep_list.retain(|k| k != &key);

                                if checked {
                                    keep_list.push(key);
                                }

                                cx.notify();
                            });
                        }),
                    )
            })
            .collect();
        let account_rows: Vec<_> = cfg
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let state = a.classify;
                let effective = state.unwrap_or(c.enabled);
                let draft = self.draft.clone();
                let name = a.display_name().to_string();
                let status_text = match state {
                    None if effective => "follow global (on)",
                    None => "follow global (off)",
                    Some(true) => "on",
                    Some(false) => "off",
                };

                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        Checkbox::new(("classify-account", i))
                            .checked(effective)
                            .accessibility_label(name.clone())
                            .on_change(move |_, _, cx| {
                                draft.update(cx, |d, cx| {
                                    if let Some(a) = d.cfg.accounts.get_mut(i) {
                                        a.classify = cycle(a.classify);
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                    .child(text::text(name))
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text(status_text)),
                    )
            })
            .collect();
        let sender_rows: Vec<_> = self
            .sender_trays
            .iter()
            .map(|rule| {
                let sender_shared = SharedString::from(rule.sender.clone());
                let sender_for_click = rule.sender.clone();
                let tray_name = tray_label(&cfg, &Tray::new(rule.tray.clone()));

                h_flex()
                    .id((ElementId::from("sender-rule"), sender_shared.clone()))
                    .test_support()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(text::text(rule.sender.clone())),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text(tray_name)),
                    )
                    .child(text::labelled(
                        Button::new((ElementId::from("forget-sender"), sender_shared))
                            .small()
                            .label("Forget")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.forget_sender(&sender_for_click, cx);
                            })),
                        "Forget",
                    ))
            })
            .collect();

        v_flex()
            .w_full()
            .gap(px(10.0))
            .child(section_heading("Jev", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(150.0))
                            .flex_none()
                            .child(text::text("Classify new mail")),
                    )
                    .child(
                        Checkbox::new("classify-enabled")
                            .checked(c.enabled)
                            .accessibility_label("Classify new mail")
                            .on_change(move |checked, _, cx| {
                                let checked = *checked;

                                draft_for_enable.update(cx, |d, cx| {
                                    d.cfg.classify.enabled = checked;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text("After each sync, for the accounts switched on below.")),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(150.0))
                            .flex_none()
                            .child(text::text("TypeSafe API key")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text(key_status)),
                    )
                    .child(text::labelled(
                        Button::new("classify-set-key")
                            .small()
                            .label("Set Key…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_key(window, cx);
                            })),
                        "Set Key…",
                    )),
            )
            .when_some(self.key_input.as_ref().map(|(i, _, _)| i.clone()), |this, input| {
                this.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&input)
                                    .id("classify-key-input")
                                    .aria_label("TypeSafe API key")
                                    .content_type(InputContentType::Password)
                                    .small(),
                            ),
                        )
                        .child(text::labelled(
                            Button::new("classify-key-save")
                                .small()
                                .label("Save")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_key(cx);
                                })),
                            "Save",
                        )),
                )
            })
            .when_some(self.key_error.clone(), |this, e| this.child(error_line(e, cx)))
            .child(hint(
                "Stored in secrets.toml in the Posto data folder (mode 0600); TYPESAFE_API_KEY overrides it.",
                cx,
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(div().w(px(150.0)).flex_none().child(text::text("Model")))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.model_input)
                                .id("classify-model")
                                .aria_label("Model")
                                .small(),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(150.0))
                            .flex_none()
                            .child(text::text("Unsure margin")),
                    )
                    .child(
                        div().w(px(100.0)).child(
                            Input::new(&self.margin_input)
                                .id("classify-margin")
                                .aria_label("Unsure margin")
                                .small(),
                        ),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text("0 to 1")),
                    ),
            )
            .child(hint(
                "When Jev's two best trays are closer than this, the message stays in the inbox and is marked Unsure.",
                cx,
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(150.0))
                            .flex_none()
                            .child(text::text("Flag urgent replies at")),
                    )
                    .child(
                        div().w(px(100.0)).child(
                            Input::new(&self.urgency_input)
                                .id("classify-urgency")
                                .aria_label("Flag urgent replies at")
                                .small(),
                        ),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text("urgency 1 to 5")),
                    ),
            )
            .child(section_heading("Trays", cx))
            .children(tray_rows)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(div().w(px(150.0)).flex_none().child(text::text("Spam")))
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text("Junk (fixed)")),
                    ),
            )
            .child(hint(
                "Each tray is a top-level mailbox, created when first needed. Unsure messages always stay in the inbox. To add a tray, give it a mailbox under [classify.trays] and a description under [classify.criteria] in config.toml.",
                cx,
            ))
            .child(section_heading("Accounts", cx))
            .children(account_rows)
            .child(section_heading("Remembered senders", cx))
            .when(self.sender_trays.is_empty(), |this| {
                this.child(hint(
                    "No remembered senders yet. Filing two messages in a row from the same sender under an eligible tray teaches Posto to file future mail automatically.",
                    cx,
                ))
            })
            .when(!self.sender_trays.is_empty(), |this| {
                this.children(sender_rows)
            })
            .when_some(self.sender_error.clone(), |this, e| {
                this.child(error_line(e, cx))
            })
            .when_some(error, |this, e| this.child(error_line(e, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_rejects_bad_settings() {
        let ok = ClassifyConfig::default();

        assert_eq!(problems(&ok), None);

        let mut empty = ok.clone();

        empty.trays.insert("social".into(), "  ".into());
        assert!(problems(&empty).unwrap().contains("mailbox name"));

        let mut twice = ok.clone();

        twice.trays.insert("social".into(), "RECEIPTS".into());
        assert!(problems(&twice).unwrap().contains("Two trays"));

        let mut clash = ok.clone();

        clash.trays.insert("social".into(), "unsure".into());
        assert!(problems(&clash).unwrap().contains("cannot be"));

        let mut spam = ok.clone();

        spam.trays.insert("spam".into(), "Spam".into());
        assert!(problems(&spam).unwrap().contains("Junk"));

        let mut undescribed = ok.clone();

        undescribed.trays.insert("bills".into(), "Bills".into());
        assert!(
            problems(&undescribed)
                .unwrap()
                .contains("[classify.criteria]")
        );

        let mut margin = ok.clone();

        margin.unsure_margin = 1.5;
        assert!(problems(&margin).is_some());

        let mut urgency = ok;

        urgency.flag_urgency_at = 0;
        assert!(problems(&urgency).is_some());
    }

    #[test]
    fn typed_numbers_must_parse() {
        let mut c = ClassifyConfig::default();

        assert_eq!(apply_numbers(&mut c, " 0.3 ", "4"), Ok(()));
        assert_eq!((c.unsure_margin, c.flag_urgency_at), (0.3, 4));

        for (margin, urgency) in [
            ("nonsense", "4"),
            ("", "4"),
            ("0.3", ""),
            ("0.3", "x"),
            ("0.3", "300"),
        ] {
            let mut c = ClassifyConfig::default();

            assert!(
                apply_numbers(&mut c, margin, urgency).is_err(),
                "{margin:?} {urgency:?}"
            );
        }
    }

    #[test]
    fn account_toggle_cycles_through_follow_on_off() {
        assert_eq!(cycle(None), Some(true));
        assert_eq!(cycle(Some(true)), Some(false));
        assert_eq!(cycle(Some(false)), None);
    }
}
