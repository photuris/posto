//! Settings view in the main pane: side tabs on the left, one page at a time on the right.
//!
//! The draft config lives here, so edits survive switching pages and one
//! Save writes everything.

pub mod appearance;
pub mod classification;
pub mod general;
pub mod reading;
pub mod shortcuts;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::select::SelectItem;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window, div, px,
};
use posto_core::config::{Account, Config, Provider, Secrets};
use posto_core::shortcuts::{Action, Keymap};

use crate::app::AppState;
use crate::keymap;
use crate::views::{
    CONTROL, GAP, HEAD, RADIUS_MD, SETTINGS_MAX_WIDTH, SETTINGS_NAV_WIDTH, TRAY_GAP,
    sheet_toggle_inset, sidebar, text,
};

use appearance::AppearancePage;
use classification::ClassificationPage;
use general::GeneralPage;
use reading::ReadingPage;
use shortcuts::{ShortcutsPage, chord_rows, parse_rows, row_errors};

/// A labelled option offered by a Settings `Select` control, recording its
/// title for UI test text queries in both the trigger and dropdown rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectOption {
    /// Stored configuration value.
    pub value: SharedString,
    /// Human-readable label shown to the user.
    pub label: SharedString,
}

impl SelectOption {
    /// Builds an option from its stored `value` and display `label`.
    pub(super) fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

impl SelectItem for SelectOption {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(text::text(self.label.clone()).into_any_element())
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        text::text(self.label.clone())
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

/// Shared draft state edited across all five Settings pages until Save or Close.
pub(crate) struct SettingsDraft {
    /// Editable copy of `AppState::backend.cfg`.
    pub cfg: Config,
    /// Editable shortcut chord strings, one row per action in display order.
    pub rows: Vec<(Action, String)>,
    /// Raw text of the unsure-margin field so invalid text can be rejected on Save.
    pub margin_text: String,
    /// Raw text of the urgency-threshold field so invalid text can be rejected on Save.
    pub urgency_text: String,
    /// Incremented when "Reset to defaults" replaces draft fields.
    pub reset_rev: u64,
    /// Incremented when a sign-in fills an empty account email address.
    pub email_fill_rev: u64,
}

impl SettingsDraft {
    /// Creates a draft initialised from `cfg`.
    pub(crate) fn new(cfg: Config) -> Self {
        let rows = chord_rows(&cfg.shortcuts);
        let margin_text = cfg.classify.unsure_margin.to_string();
        let urgency_text = cfg.classify.flag_urgency_at.to_string();

        Self {
            cfg,
            rows,
            margin_text,
            urgency_text,
            reset_rev: 0,
            email_fill_rev: 0,
        }
    }
}

/// A settings tab. Adding a page: a variant here, its label and icon, and a
/// view entity in [`ActivePage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    /// Accounts, credentials, and refresh interval.
    General,
    /// Remote content policy, trusted senders, and blocked senders.
    Reading,
    /// Classifier switch, API key, thresholds, trays, and per-account toggles.
    Classification,
    /// Editable keyboard shortcuts.
    Shortcuts,
    /// Window decorations, column widths, and theme status.
    Appearance,
}

impl Page {
    /// Every tab in sidebar order.
    pub const ALL: [Page; 5] = [
        Page::General,
        Page::Reading,
        Page::Classification,
        Page::Shortcuts,
        Page::Appearance,
    ];

    /// Visible tab title.
    pub fn label(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Reading => "Reading",
            Page::Classification => "Classification",
            Page::Shortcuts => "Shortcuts",
            Page::Appearance => "Appearance",
        }
    }

    /// Leading Lucide icon for this tab.
    pub fn icon(self) -> IconName {
        match self {
            Page::General => IconName::Settings,
            Page::Reading => IconName::BookOpen,
            Page::Classification => IconName::ListTree,
            Page::Shortcuts => IconName::Menu,
            Page::Appearance => IconName::Sun,
        }
    }
}

/// Closes Settings and returns keyboard focus to the root shell.
fn close(state: &Entity<AppState>, cx: &mut App) {
    state.update(cx, |s, cx| {
        s.show_settings = false;
        s.focus_root(cx);
    });
}

/// Cleans up the draft and checks everything Save depends on, apart from the
/// shortcuts: account fields, the classification numbers as typed, names.
pub(crate) fn prepare(
    mut cfg: Config,
    margin: &str,
    urgency: &str,
) -> std::result::Result<Config, String> {
    for a in &mut cfg.accounts {
        a.id = a.id.trim().to_string();
        a.name = a.name.trim().to_string();
        a.email = a.email.trim().to_string();
        a.username = a.username.trim().to_string();

        match a.provider {
            Provider::Jmap => {
                let url = a.session_url.trim();

                a.session_url = if url.is_empty() {
                    Account::default().session_url
                } else {
                    url.to_string()
                };
            }
            Provider::Proton if a.username.is_empty() && a.email.is_empty() => {
                return Err("A Proton account needs a username or an email".into());
            }
            Provider::Proton => {}
            Provider::Gmail => {}
        }
    }

    classification::tidy(&mut cfg.classify);
    cfg.validate().map_err(|e| e.to_string())?;
    classification::apply_numbers(&mut cfg.classify, margin, urgency)?;

    match classification::problems(&cfg.classify) {
        Some(e) => Err(e),
        None => Ok(cfg),
    }
}

/// The currently mounted settings page entity.
enum ActivePage {
    /// General page entity.
    General(Entity<GeneralPage>),
    /// Reading page entity.
    Reading(Entity<ReadingPage>),
    /// Classification page entity.
    Classification(Entity<ClassificationPage>),
    /// Shortcuts page entity.
    Shortcuts(Entity<ShortcutsPage>),
    /// Appearance page entity.
    Appearance(Entity<AppearancePage>),
}

/// Shared section heading (`h3`) inside a settings page.
pub(super) fn section_heading(title: &'static str, cx: &App) -> impl IntoElement {
    div()
        .pt(px(8.0))
        .text_size(px(14.0))
        .font_semibold()
        .text_color(cx.theme().foreground)
        .child(text::text(title))
}

/// A settings row wraps controls that can't fit alongside their label.
fn setting_row(label: impl Into<SharedString>, window: &Window, cx: &App) -> gpui_kit::Div {
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .items_center()
        .gap_x(px(12.0))
        .gap_y(px(4.0))
        .py(px(8.0))
        .px(px(12.0))
        .rounded(px(RADIUS_MD))
        .bg(cx.theme().secondary)
        .child(
            div()
                .w(px(150.0))
                .when(window.viewport_size().width < px(480.0), |label| {
                    label.w_full()
                })
                .flex_none()
                .child(text::text(label)),
        )
}

/// Shared muted helper note under a setting row.
pub(super) fn hint(message: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .px(px(12.0))
        .pb(px(4.0))
        .text_size(px(12.0))
        .text_color(cx.theme().muted_foreground)
        .child(text::text(message))
}

/// Shared inline validation error line.
pub(super) fn error_line(message: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .text_size(px(12.0))
        .text_color(cx.theme().danger)
        .child(text::text(message))
}

/// Settings view entity mounted in the main pane while `show_settings` is true.
pub struct Settings {
    /// Central application state.
    state: Entity<AppState>,
    /// Shared draft edited across tabs.
    draft: Entity<SettingsDraft>,
    /// Selected tab.
    page: Page,
    /// Mounted page view entity for `page`.
    active: ActivePage,
    /// Last validation or persistence error shown above the footer.
    save_error: Option<String>,
    /// True while the inline reset confirmation buttons are shown.
    confirm_reset: bool,
    /// Subscriptions observing `state` and `draft`.
    _subs: Vec<Subscription>,
}

impl Settings {
    /// Creates a new [`Settings`] view with a fresh draft copied from `state`.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_cfg = state.read(cx).backend.cfg.clone();
        let draft = cx.new(|_| SettingsDraft::new(initial_cfg));
        let active = Self::build_page(Page::General, state.clone(), draft.clone(), window, cx);
        let subs = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe(&draft, |_, _, cx| cx.notify()),
        ];

        Self {
            state,
            draft,
            page: Page::General,
            active,
            save_error: None,
            confirm_reset: false,
            _subs: subs,
        }
    }

    /// Instantiates the page entity for `page`.
    fn build_page(
        page: Page,
        state: Entity<AppState>,
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ActivePage {
        match page {
            Page::General => {
                ActivePage::General(cx.new(|cx| GeneralPage::new(state, draft, window, cx)))
            }
            Page::Reading => ActivePage::Reading(cx.new(|cx| ReadingPage::new(draft, window, cx))),
            Page::Classification => ActivePage::Classification(
                cx.new(|cx| ClassificationPage::new(state, draft, window, cx)),
            ),
            Page::Shortcuts => {
                ActivePage::Shortcuts(cx.new(|cx| ShortcutsPage::new(draft, window, cx)))
            }
            Page::Appearance => {
                ActivePage::Appearance(cx.new(|cx| AppearancePage::new(state, draft, window, cx)))
            }
        }
    }

    /// Switches to `page`, mounting a fresh entity for it and dropping the old one.
    fn switch_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page == page {
            return;
        }

        self.page = page;
        self.active = Self::build_page(page, self.state.clone(), self.draft.clone(), window, cx);
        cx.notify();
    }

    /// Validates, saves, and applies the draft config and shortcuts, then closes Settings.
    fn save(&mut self, cx: &mut Context<Self>) {
        let (draft_cfg, rows, margin_text, urgency_text) = {
            let d = self.draft.read(cx);

            (
                d.cfg.clone(),
                d.rows.clone(),
                d.margin_text.clone(),
                d.urgency_text.clone(),
            )
        };
        let parsed = parse_rows(&rows);
        let mut cfg = match prepare(draft_cfg, &margin_text, &urgency_text) {
            Ok(cfg) => cfg,
            Err(e) => {
                self.save_error = Some(e);
                cx.notify();

                return;
            }
        };

        cfg.shortcuts.clear();

        let defaults = Keymap::defaults();

        for ((action, _), chords) in rows.iter().zip(&parsed) {
            if let Some(chords) = chords
                && defaults.chords_for(*action) != *chords
            {
                let text: Vec<_> = chords.iter().map(keymap::chord_text).collect();

                cfg.shortcuts
                    .insert(keymap::action_name(*action), text.join(", "));
            }
        }

        let keymap = match Keymap::from_config(&cfg.shortcuts) {
            Ok(keymap) => keymap,
            Err(e) => {
                self.save_error = Some(e.to_string());
                cx.notify();

                return;
            }
        };
        let (ui_test, removed, store) = {
            let s = self.state.read(cx);
            let removed: Vec<String> = s
                .backend
                .cfg
                .accounts
                .iter()
                .filter(|a| cfg.account(&a.id).is_none())
                .map(|a| a.id.clone())
                .collect();

            (s.backend.ui_test, removed, s.backend.store.clone())
        };

        // UI test mode runs on fixtures and must not touch the user's files.
        if !ui_test && let Err(e) = cfg.save() {
            self.save_error = Some(e.to_string());
            cx.notify();

            return;
        }

        // A removed account takes its cached mail and credentials with it.
        for id in &removed {
            if let Err(e) = store.delete_account(id) {
                self.save_error = Some(e.to_string());
                cx.notify();

                return;
            }

            if !ui_test && let Err(e) = Secrets::clear_account(id) {
                self.save_error = Some(e.to_string());
                cx.notify();

                return;
            }
        }

        self.save_error = None;
        self.state.update(cx, |s, cx| {
            s.backend.cfg = cfg;
            s.reset_clients(cx);
            s.reload_mailboxes(cx);
            s.reload_identities(cx);
            s.keymap = keymap;
            s.apply_keymap(cx);
            s.sync_soon(cx);
            s.reload_list(cx).detach();
        });

        close(&self.state, cx);
    }

    /// Resets shortcuts, trusted/blocked senders, remote content, and decorations to defaults.
    fn reset_to_defaults(&mut self, cx: &mut Context<Self>) {
        self.draft.update(cx, |d, cx| {
            d.cfg.blocked_senders.clear();
            d.cfg.trusted_senders.clear();
            d.cfg.remote_content = "ask".to_string();
            d.cfg.ui.decorations = "auto".to_string();
            d.rows = chord_rows(&Default::default());
            d.reset_rev += 1;
            cx.notify();
        });
        self.confirm_reset = false;
        cx.notify();
    }

    /// Returns the shared draft entity for tests.
    #[cfg(test)]
    pub(crate) fn draft(&self) -> &Entity<SettingsDraft> {
        &self.draft
    }

    /// Returns the mounted [`GeneralPage`] entity when the General tab is active.
    #[cfg(test)]
    pub(crate) fn general_page(&self) -> Option<Entity<GeneralPage>> {
        match &self.active {
            ActivePage::General(page) => Some(page.clone()),
            _ => None,
        }
    }
}

const COMPACT_WIDTH: f32 = 540.0;

fn inner_width(state: &AppState, window: &Window) -> f32 {
    let gutters = if state.sidebar_open {
        TRAY_GAP
    } else {
        2.0 * TRAY_GAP
    };
    state.mail_width(window) - gutters - 2.0
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (ui_test, sidebar_open, enabled_account_count, config_error) = {
            let s = self.state.read(cx);

            (
                s.backend.ui_test,
                s.sidebar_open,
                s.backend.cfg.accounts_enabled().count(),
                s.backend.config_error.clone(),
            )
        };
        let compact = inner_width(self.state.read(cx), window) < COMPACT_WIDTH;
        let show_local_toggle = !sidebar_open && enabled_account_count <= 1;
        let top_bar = show_local_toggle.then(|| {
            let inset = sheet_toggle_inset(window);
            h_flex()
                .flex_none()
                .h(px(HEAD + 1.0))
                .pl(inset)
                .pt(inset)
                .items_start()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(sidebar::sidebar_toggle(self.state.clone(), cx))
        });

        if let Some(e) = config_error {
            let state = self.state.clone();

            return v_flex()
                .id("settings")
                .test_support()
                .size_full()
                .overflow_hidden()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .when_some(top_bar, |this, bar| this.child(bar))
                .child(
                    div()
                        .id("settings-error")
                        .test_support()
                        .flex_1()
                        .p(px(GAP))
                        .text_color(cx.theme().danger)
                        .child(text::text(format!(
                            "Settings are disabled: config.toml could not be loaded ({e}). Fix the file and restart."
                        ))),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(GAP))
                        .py(px(8.0))
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(div().flex_1())
                        .child(text::labelled(
                            Button::new("settings-close")
                                .small().h(px(CONTROL))
                                .label("Close")
                                .on_click(move |_, _, cx| close(&state, cx)),
                            "Close",
                        )),
                )
                .into_any_element();
        }

        let valid = {
            let d = self.draft.read(cx);
            let parsed = parse_rows(&d.rows);

            row_errors(&d.rows, &parsed).iter().all(Option::is_none)
                && classification::apply_numbers(
                    &mut Default::default(),
                    &d.margin_text,
                    &d.urgency_text,
                )
                .is_ok()
        };
        let active_page = match &self.active {
            ActivePage::General(p) => p.clone().into_any_element(),
            ActivePage::Reading(p) => p.clone().into_any_element(),
            ActivePage::Classification(p) => p.clone().into_any_element(),
            ActivePage::Shortcuts(p) => p.clone().into_any_element(),
            ActivePage::Appearance(p) => p.clone().into_any_element(),
        };
        let nav_items: Vec<_> = Page::ALL
            .into_iter()
            .map(|p| {
                let active = p == self.page;
                let label = p.label();

                sidebar::nav_button(
                    (ElementId::from("settings-tab"), SharedString::from(label)),
                    label,
                    Some(p.icon()),
                    active,
                    cx,
                )
                .when(compact, |button| button.flex_1().min_w(px(140.0)))
                .when(!compact, |button| button.w_full())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.switch_page(p, window, cx);
                }))
            })
            .collect();
        let state_for_close = self.state.clone();

        v_flex()
            .id("settings")
            .test_support()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .when_some(top_bar, |this, bar| this.child(bar))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .when(compact, |this| this.flex_col())
                    .child(
                        div()
                            .id("settings-nav")
                            .test_support()
                            .flex_none()
                            .flex()
                            .bg(cx.theme().sidebar)
                            .p(px(8.0))
                            .gap(px(2.0))
                            .when(compact, |nav| nav.w_full().flex_wrap().border_b_1())
                            .when(!compact, |nav| {
                                nav.w(px(SETTINGS_NAV_WIDTH))
                                    .h_full()
                                    .flex_col()
                                    .border_r_1()
                            })
                            .border_color(cx.theme().border)
                            .children(nav_items),
                    )
                    .child(
                        div()
                            .id("settings-page")
                            .test_support()
                            .bg(cx.theme().background)
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .when(compact, |page| page.w_full())
                            .when(!compact, |page| page.h_full())
                            .overflow_y_scroll()
                            .px(px(GAP))
                            .py(px(GAP))
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_w(px(SETTINGS_MAX_WIDTH))
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("settings-heading")
                                            .test_support()
                                            .line_height(px(20.0))
                                            .text_size(px(16.0))
                                            .font_semibold()
                                            .child(text::text(self.page.label())),
                                    )
                                    .child(active_page),
                            ),
                    ),
            )
            .when_some(self.save_error.clone(), |this, e| {
                this.child(
                    div()
                        .id("settings-error")
                        .test_support()
                        .flex_none()
                        .px(px(GAP))
                        .py(px(8.0))
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .text_color(cx.theme().danger)
                        .child(text::text(e)),
                )
            })
            .child(
                h_flex()
                    .id("settings-footer")
                    .test_support()
                    .flex_none()
                    .flex_wrap()
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(GAP))
                    .py(px(8.0))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .when(ui_test, |this| {
                        this.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(text::text("UI test mode")),
                        )
                    })
                    .child(div().flex_1())
                    .when(self.confirm_reset, |this| {
                        this.child(text::labelled(
                            Button::new("settings-reset-confirm")
                                .danger()
                                .small()
                                .h(px(CONTROL))
                                .label("Clear shortcuts, senders and decorations")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.reset_to_defaults(cx);
                                })),
                            "Clear shortcuts, senders and decorations",
                        ))
                        .child(text::labelled(
                            Button::new("settings-reset-cancel")
                                .small()
                                .h(px(CONTROL))
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_reset = false;
                                    cx.notify();
                                })),
                            "Cancel",
                        ))
                    })
                    .when(!self.confirm_reset, |this| {
                        this.child(text::labelled(
                            Button::new("settings-reset")
                                .small()
                                .h(px(CONTROL))
                                .label("Reset to defaults…")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_reset = true;
                                    cx.notify();
                                })),
                            "Reset to defaults…",
                        ))
                    })
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(8.0))
                            .child(text::labelled(
                                Button::new("settings-close")
                                    .small()
                                    .h(px(CONTROL))
                                    .label("Close")
                                    .on_click(move |_, _, cx| close(&state_for_close, cx)),
                                "Close",
                            ))
                            .child(text::labelled(
                                Button::new("settings-save")
                                    .primary()
                                    .small()
                                    .h(px(CONTROL))
                                    .disabled(!valid)
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save(cx);
                                    })),
                                "Save",
                            )),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn save_refuses_numbers_that_are_not_numbers() {
        let cfg = Config::default();
        let kept = cfg.classify.unsure_margin;

        assert_eq!(
            prepare(cfg.clone(), "0.25", "3")
                .unwrap()
                .classify
                .unsure_margin,
            0.25
        );
        assert!(prepare(cfg.clone(), "nonsense", "3").is_err());
        assert!(prepare(cfg.clone(), "", "3").is_err());
        assert!(prepare(cfg.clone(), "0.25", "").is_err());
        assert!(prepare(cfg.clone(), "2", "3").is_err());
        assert_eq!(cfg.classify.unsure_margin, kept);
    }

    #[test]
    fn prepare_rejects_a_proton_account_without_login_name() {
        let mut cfg = Config::default();

        cfg.accounts[0] = Account::proton("pm", "");
        cfg.accounts[0].session_url.clear();

        let refused = prepare(cfg.clone(), "0.25", "3");

        assert!(
            refused.as_ref().is_err_and(|e| e.contains("Proton")),
            "{refused:?}"
        );

        cfg.accounts[0].username = " me ".into();

        let ok = prepare(cfg.clone(), "0.25", "3").unwrap();

        assert_eq!(ok.accounts[0].username, "me");
        assert_eq!(ok.accounts[0].session_url, "");

        // JMAP accounts still get the default URL.
        cfg.accounts[0] = Account::new("jm", "");
        cfg.accounts[0].session_url = "  ".into();

        assert_eq!(
            prepare(cfg, "0.25", "3").unwrap().accounts[0].session_url,
            Account::default().session_url
        );
    }

    #[test]
    fn pages_are_complete() {
        let distinct: HashSet<Page> = Page::ALL.into_iter().collect();

        assert_eq!(distinct.len(), 5);

        for page in Page::ALL {
            assert!(!page.label().is_empty(), "{page:?} has no label");
            assert!(
                !page.icon().path().is_empty(),
                "{page:?}: icon has empty asset path"
            );
        }
    }
}
