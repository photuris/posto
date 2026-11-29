//! Appearance page: window decorations, column widths, and theme status.

use gpui_kit::component::button::Button;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, px,
};
use posto_core::config::UiConfig;

use crate::app::AppState;
use crate::views::text;

use super::{SelectOption, SettingsDraft, hint, section_heading};

/// Decorations dropdown options in display order.
fn decoration_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new("auto", "Auto"),
        SelectOption::new("on", "On"),
        SelectOption::new("off", "Off"),
    ]
}

/// Maps a decorations config string to its option index in [`decoration_options`].
fn decoration_index(value: &str) -> IndexPath {
    let row = match value {
        "on" => 1,
        "off" => 2,
        _ => 0,
    };

    IndexPath::default().row(row)
}

/// Appearance settings page entity.
pub struct AppearancePage {
    /// Central application state (for pane widths and active theme).
    state: Entity<AppState>,
    /// Shared settings draft.
    draft: Entity<SettingsDraft>,
    /// Window decorations policy select state.
    decorations: Entity<SelectState<Vec<SelectOption>>>,
    /// Last reset counter seen from `draft`.
    last_reset_rev: u64,
    /// Subscriptions on `decorations`, `draft`, and `state`.
    _subs: Vec<Subscription>,
}

impl AppearancePage {
    /// Creates an [`AppearancePage`] initialised from `draft`.
    pub(crate) fn new(
        state: Entity<AppState>,
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (initial, reset_rev) = {
            let d = draft.read(cx);

            (d.cfg.ui.decorations.clone(), d.reset_rev)
        };
        let decorations = cx.new(|cx| {
            SelectState::new(
                decoration_options(),
                Some(decoration_index(&initial)),
                window,
                cx,
            )
        });
        let mut subs = Vec::new();

        subs.push(cx.subscribe_in(
            &decorations,
            window,
            |this, _, event: &SelectEvent<Vec<SelectOption>>, _, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let value = value.to_string();

                    this.draft.update(cx, |d, cx| {
                        d.cfg.ui.decorations = value;
                        cx.notify();
                    });
                }
            },
        ));
        subs.push(cx.observe_in(&draft, window, |this, draft, window, cx| {
            let (reset_rev, dec) = {
                let d = draft.read(cx);

                (d.reset_rev, d.cfg.ui.decorations.clone())
            };

            if reset_rev != this.last_reset_rev {
                this.last_reset_rev = reset_rev;
                let value = SharedString::from(dec);

                this.decorations.update(cx, |select, cx| {
                    select.set_selected_value(&value, window, cx);
                });
            }

            cx.notify();
        }));
        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));

        Self {
            state,
            draft,
            decorations,
            last_reset_rev: reset_rev,
            _subs: subs,
        }
    }
}

impl Render for AppearancePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let themed = self.state.read(cx).theme.is_some();
        let state = self.state.clone();
        let draft = self.draft.clone();

        v_flex()
            .w_full()
            .gap(px(10.0))
            .child(section_heading("Window decorations", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(div().w(px(150.0)).flex_none().child(text::text("Title bar")))
                    .child(
                        div().w(px(180.0)).child(
                            Select::new(&self.decorations)
                                .id("appearance-decorations")
                                .small()
                                .accessibility_label("Title bar"),
                        ),
                    ),
            )
            .child(hint(
                "Auto keeps the native title bar on macOS, Windows and desktop environments, and turns it off under tiling window managers. Takes effect after a restart.",
                cx,
            ))
            .child(section_heading("Columns", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(text::text("Mailbox and message-list widths"))
                    .child(div().flex_1())
                    .child(text::labelled(
                        Button::new("appearance-reset-columns")
                            .small()
                            .label("Reset column widths")
                            .on_click(move |_, _, cx| {
                                let ui = UiConfig::default();

                                state.update(cx, |s, cx| {
                                    s.sidebar_width = ui.sidebar_width;
                                    s.list_width = ui.list_width;
                                    cx.notify();
                                });
                                draft.update(cx, |d, cx| {
                                    d.cfg.ui.sidebar_width = ui.sidebar_width;
                                    d.cfg.ui.list_width = ui.list_width;
                                    cx.notify();
                                });
                            }),
                        "Reset column widths",
                    )),
            )
            .child(section_heading("Theme", cx))
            .child(hint(
                if themed {
                    "Theme: Omarchy palette detected"
                } else {
                    "Theme: system colours"
                },
                cx,
            ))
    }
}
