//! Reading page: remote content policy, trusted senders, and blocked senders.

use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, px,
};

use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::{RADIUS_SM, text};

use super::{SelectOption, SettingsDraft, section_heading};

/// Remote content policy options.
fn remote_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new("ask", "Ask per message"),
        SelectOption::new("always", "Always load"),
    ]
}

/// Maps a remote-content policy string to its option index.
fn remote_index(policy: &str) -> IndexPath {
    IndexPath::default().row(usize::from(policy == "always"))
}

/// Reading settings page entity.
pub struct ReadingPage {
    /// Shared settings draft.
    draft: Entity<SettingsDraft>,
    /// Remote-content policy select state.
    remote: Entity<SelectState<Vec<SelectOption>>>,
    /// Input state for adding a trusted sender or domain.
    trusted_input: Entity<InputState>,
    /// Replacement synchroniser for `trusted_input`.
    trusted_sync: ValueSync,
    /// Current text typed in `trusted_input`.
    trusted_text: String,
    /// Pending authoritative replacement for `trusted_input`, if any.
    trusted_replace: Option<String>,
    /// Input state for adding a blocked sender or domain.
    blocked_input: Entity<InputState>,
    /// Replacement synchroniser for `blocked_input`.
    blocked_sync: ValueSync,
    /// Current text typed in `blocked_input`.
    blocked_text: String,
    /// Pending authoritative replacement for `blocked_input`, if any.
    blocked_replace: Option<String>,
    /// Last reset counter observed from `draft`.
    last_reset_rev: u64,
    /// Subscriptions on controls and `draft`.
    _subs: Vec<Subscription>,
}

impl ReadingPage {
    /// Creates a [`ReadingPage`] bound to `draft`.
    pub(crate) fn new(
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (policy, reset_rev) = {
            let d = draft.read(cx);

            (d.cfg.remote_content.clone(), d.reset_rev)
        };
        let remote = cx
            .new(|cx| SelectState::new(remote_options(), Some(remote_index(&policy)), window, cx));
        let trusted_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Trusted address or domain"));
        let blocked_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Address or domain"));
        let mut subs = Vec::new();

        subs.push(cx.subscribe_in(
            &remote,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption>>, _, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let policy = if value.as_ref() == "always" {
                        "always"
                    } else {
                        "ask"
                    };

                    this.draft.update(cx, |d, cx| {
                        d.cfg.remote_content = policy.to_string();
                        cx.notify();
                    });
                }
            },
        ));

        let (trusted_sync, trusted_subs) = observe_value(
            &trusted_input,
            window,
            cx,
            |this: &mut Self, _| {
                if let Some(replace) = this.trusted_replace.take() {
                    Ownership::Replace(replace)
                } else {
                    Ownership::Current
                }
            },
            |this: &mut Self, value, _, cx| {
                this.trusted_text = value;
                cx.notify();
            },
        );
        subs.extend(trusted_subs);

        let (blocked_sync, blocked_subs) = observe_value(
            &blocked_input,
            window,
            cx,
            |this: &mut Self, _| {
                if let Some(replace) = this.blocked_replace.take() {
                    Ownership::Replace(replace)
                } else {
                    Ownership::Current
                }
            },
            |this: &mut Self, value, _, cx| {
                this.blocked_text = value;
                cx.notify();
            },
        );
        subs.extend(blocked_subs);

        subs.push(cx.observe_in(&draft, window, |this, draft, window, cx| {
            let (reset_rev, policy) = {
                let d = draft.read(cx);

                (d.reset_rev, d.cfg.remote_content.clone())
            };

            if reset_rev != this.last_reset_rev {
                this.last_reset_rev = reset_rev;
                let value = SharedString::from(if policy == "always" { "always" } else { "ask" });

                this.remote.update(cx, |select, cx| {
                    select.set_selected_value(&value, window, cx);
                });
            }

            cx.notify();
        }));

        Self {
            draft,
            remote,
            trusted_input,
            trusted_sync,
            trusted_text: String::new(),
            trusted_replace: None,
            blocked_input,
            blocked_sync,
            blocked_text: String::new(),
            blocked_replace: None,
            last_reset_rev: reset_rev,
            _subs: subs,
        }
    }

    /// Adds the current trusted-sender text to the draft and clears the input.
    fn add_trusted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self.trusted_text.trim().to_lowercase();

        if !entry.is_empty() {
            self.draft.update(cx, |d, cx| {
                if !d.cfg.trusted_senders.contains(&entry) {
                    d.cfg.trusted_senders.push(entry);
                    cx.notify();
                }
            });
        }

        self.trusted_text.clear();
        self.trusted_replace = Some(String::new());
        self.trusted_sync
            .set_value(&self.trusted_input, String::new(), window, cx);
        self.trusted_replace = None;
        cx.notify();
    }

    /// Adds the current blocked-sender text to the draft and clears the input.
    fn add_blocked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self.blocked_text.trim().to_lowercase();

        if !entry.is_empty() {
            self.draft.update(cx, |d, cx| {
                if !d.cfg.blocked_senders.contains(&entry) {
                    d.cfg.blocked_senders.push(entry);
                    cx.notify();
                }
            });
        }

        self.blocked_text.clear();
        self.blocked_replace = Some(String::new());
        self.blocked_sync
            .set_value(&self.blocked_input, String::new(), window, cx);
        self.blocked_replace = None;
        cx.notify();
    }
}

impl Render for ReadingPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (trusted, blocked) = {
            let d = self.draft.read(cx);

            (d.cfg.trusted_senders.clone(), d.cfg.blocked_senders.clone())
        };
        let trusted_rows: Vec<_> = trusted
            .into_iter()
            .enumerate()
            .map(|(i, entry)| {
                let draft = self.draft.clone();

                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(RADIUS_SM))
                    .bg(cx.theme().secondary)
                    .child(text::text(entry))
                    .child(text::labelled(
                        Button::new(("reading-remove-trusted", i))
                            .small()
                            .label("Remove")
                            .on_click(move |_, _, cx| {
                                draft.update(cx, |d, cx| {
                                    if i < d.cfg.trusted_senders.len() {
                                        d.cfg.trusted_senders.remove(i);
                                        cx.notify();
                                    }
                                });
                            }),
                        "Remove",
                    ))
            })
            .collect();
        let blocked_rows: Vec<_> = blocked
            .into_iter()
            .enumerate()
            .map(|(i, entry)| {
                let draft = self.draft.clone();

                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(RADIUS_SM))
                    .bg(cx.theme().secondary)
                    .child(text::text(entry))
                    .child(text::labelled(
                        Button::new(("reading-remove-blocked", i))
                            .small()
                            .label("Remove")
                            .on_click(move |_, _, cx| {
                                draft.update(cx, |d, cx| {
                                    if i < d.cfg.blocked_senders.len() {
                                        d.cfg.blocked_senders.remove(i);
                                        cx.notify();
                                    }
                                });
                            }),
                        "Remove",
                    ))
            })
            .collect();

        v_flex()
            .w_full()
            .gap(px(10.0))
            .child(section_heading("Remote Content", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(180.0))
                            .flex_none()
                            .child(text::text("Remote images and styles")),
                    )
                    .child(
                        div().w(px(200.0)).child(
                            Select::new(&self.remote)
                                .id("reading-remote-content")
                                .small()
                                .accessibility_label("Remote images and styles"),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.trusted_input)
                                .id("reading-trusted-input")
                                .aria_label("Trusted address or domain")
                                .small(),
                        ),
                    )
                    .child(text::labelled(
                        Button::new("reading-trusted-add")
                            .small()
                            .disabled(self.trusted_text.trim().is_empty())
                            .label("Add")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_trusted(window, cx);
                            })),
                        "Add",
                    )),
            )
            .children(trusted_rows)
            .child(section_heading("Blocked Senders", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.blocked_input)
                                .id("reading-blocked-input")
                                .aria_label("Address or domain")
                                .small(),
                        ),
                    )
                    .child(text::labelled(
                        Button::new("reading-blocked-add")
                            .small()
                            .disabled(self.blocked_text.trim().is_empty())
                            .label("Add")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_blocked(window, cx);
                            })),
                        "Add",
                    )),
            )
            .children(blocked_rows)
    }
}
