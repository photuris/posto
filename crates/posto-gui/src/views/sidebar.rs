//! Mailbox sidebar view: search box, folder list with unread badges, and
//! Settings footer button.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    px,
};
use posto_core::store::mailbox_groups;

use crate::app::{AppState, SidebarRow, enabled_ids, sidebar_rows};
use crate::state::Folder;
use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::{HEAD, RADIUS_SM, text};

/// Maps a mailbox role to its Lucide [`IconName`].
fn role_icon(role: Option<&str>) -> IconName {
    match role {
        Some("inbox") => IconName::Inbox,
        Some("drafts") => IconName::SquarePen,
        Some("sent") => IconName::Send,
        Some("archive") => IconName::Archive,
        Some("junk") => IconName::Ban,
        Some("trash") => IconName::Trash,
        _ => IconName::Folder,
    }
}

/// The name a Trash or Spam row's "Empty …" menu shows; `None` for other roles.
fn emptyable(role: Option<&str>, name: &str) -> Option<String> {
    matches!(role, Some("trash" | "junk")).then(|| name.to_string())
}

/// The eyebrow before row `at` of a list whose rows have `roles`: `"Mailboxes"`
/// above the first row when it has a role, `"Folders"` above the first row
/// without a role.
fn eyebrow(roles: &[bool], at: usize) -> Option<&'static str> {
    match (at, roles.get(at)) {
        (0, _) if roles.first() == Some(&true) => Some("Mailboxes"),
        (_, Some(false)) if !roles[..at].contains(&false) => Some("Folders"),
        _ => None,
    }
}

/// Button that restores a collapsed sidebar, placed at the top-left of the
/// main pane.
pub fn sidebar_open_button(state: Entity<AppState>) -> impl IntoElement {
    Button::new("show-sidebar")
        .ghost()
        .small()
        .icon(Icon::new(IconName::PanelLeftOpen).size_4())
        .accessibility_label("Show sidebar (Ctrl+B)")
        .tooltip("Show sidebar (Ctrl+B)")
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| s.toggle_sidebar(cx));
        })
}

/// Renders an uppercase section eyebrow inside the sidebar list.
fn render_eyebrow(title: &'static str, cx: &App) -> impl IntoElement {
    div()
        .pt(px(12.0))
        .px(px(8.0))
        .pb(px(4.0))
        .text_size(px(11.0))
        .text_color(cx.theme().muted_foreground)
        .child(text::text(title.to_uppercase()))
}

/// Properties for one clickable folder row in the sidebar.
struct RowSpec {
    /// Element key under `("folder", key)`.
    key: String,
    /// Leading Lucide icon.
    icon: IconName,
    /// Display label.
    name: String,
    /// Unread message count shown when positive.
    unread: i64,
    /// Whether this row is the active folder.
    selected: bool,
    /// Folder selected on click.
    folder: Folder,
    /// Indented under an expanded group when true.
    member: bool,
    /// Group key for double-click expand/collapse on merged rows.
    group_key: Option<String>,
    /// Display name for the Trash/Spam "Empty …" menu on right-click.
    empty_name: Option<String>,
}

/// Renders a single folder or group row in the sidebar.
fn render_row(spec: RowSpec, state: Entity<AppState>, cx: &App) -> impl IntoElement {
    let id = (ElementId::from("folder"), SharedString::from(spec.key));
    let selected = spec.selected;
    let folder = spec.folder;
    let group_key = spec.group_key;
    let empty_name = spec.empty_name;
    let icon_color = if selected {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };

    h_flex()
        .id(id)
        .test_support()
        .w_full()
        .items_center()
        .gap(px(8.0))
        .py(px(6.0))
        .pr(px(8.0))
        .pl(px(if spec.member { 32.0 } else { 8.0 }))
        .rounded(px(RADIUS_SM))
        .cursor_pointer()
        .when(selected, |this| {
            this.bg(cx.theme().list_active).font_semibold()
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(cx.theme().list_hover))
        })
        .on_click({
            let state = state.clone();
            let folder = folder.clone();
            move |ev, _, cx| {
                if ev.click_count() == 2
                    && let Some(key) = group_key.as_deref()
                {
                    state.update(cx, |s, cx| s.toggle_expanded(key, cx));
                } else {
                    state.update(cx, |s, cx| s.select_mailbox(folder.clone(), cx));
                }
            }
        })
        .when_some(empty_name, |this, name| {
            this.on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                cx.stop_propagation();
                state.update(cx, |s, cx| {
                    s.open_empty_menu(
                        folder.clone(),
                        name.clone(),
                        f64::from(ev.position.x.as_f32()),
                        f64::from(ev.position.y.as_f32()),
                        cx,
                    );
                });
            })
        })
        .child(Icon::new(spec.icon).size_4().text_color(icon_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(text::text(spec.name)),
        )
        .when(spec.unread > 0, |this| {
            this.child(
                div()
                    .flex_none()
                    .min_w(px(18.0))
                    .px(px(6.0))
                    .rounded(px(9.0))
                    .bg(cx.theme().primary)
                    .text_color(cx.theme().primary_foreground)
                    .text_size(px(11.0))
                    .font_semibold()
                    .text_center()
                    .child(text::text(spec.unread.to_string())),
            )
        })
}

/// Left sidebar view owning the search field entity and observing [`AppState`].
pub struct SidebarView {
    /// Central application state.
    state: Entity<AppState>,
    /// Single-line search input entity.
    search: Entity<InputState>,
    /// Programmatic replacement synchroniser for `search`.
    sync: ValueSync,
    /// Last `search_query` value forwarded from or synchronised with `state`.
    last_state_query: String,
    /// Last explicit replacement revision observed from `state.search_replace_rev`.
    last_replace_rev: u64,
    /// Subscriptions keeping the search input and state in sync.
    _subs: Vec<Subscription>,
}

impl SidebarView {
    /// Creates a new [`SidebarView`] bound to `state`.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (initial_query, initial_replace_rev) = {
            let s = state.read(cx);

            (s.search_query.clone(), s.search_replace_rev)
        };
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search")
                .clean_on_escape()
                .default_value(initial_query.clone())
        });
        let state_for_own = state.clone();
        let state_for_val = state.clone();
        let state_for_blur = state.clone();
        let (sync, mut subs) = observe_value(
            &search,
            window,
            cx,
            move |this: &mut Self, cx| {
                let s = state_for_own.read(cx);

                if s.search_replace_rev != this.last_replace_rev {
                    let query = s.search_query.clone();

                    this.last_replace_rev = s.search_replace_rev;
                    this.last_state_query = query.clone();
                    Ownership::Replace(query)
                } else {
                    Ownership::Current
                }
            },
            move |this: &mut Self, value, _, cx| {
                this.last_state_query = value.clone();
                state_for_val.update(cx, |s, cx| s.search_input(value, cx));
                cx.notify();
            },
        );
        let blur_sub = cx.subscribe_in(
            &search,
            window,
            move |this: &mut Self, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    let (query, replace_rev) = {
                        let s = state_for_blur.read(cx);

                        (s.search_query.clone(), s.search_replace_rev)
                    };

                    this.last_replace_rev = replace_rev;
                    this.last_state_query = query.clone();

                    if input.read(cx).value().as_str() != query {
                        this.sync.set_value(input, query, window, cx);
                    }

                    cx.notify();
                }
            },
        );
        let state_obs = cx.observe_in(&state, window, |this, state, window, cx| {
            let (query, replace_rev) = {
                let s = state.read(cx);

                (s.search_query.clone(), s.search_replace_rev)
            };

            if replace_rev != this.last_replace_rev {
                this.last_replace_rev = replace_rev;
                this.last_state_query = query.clone();
                this.sync.set_value(&this.search, query, window, cx);
            } else if query != this.last_state_query
                && !this.search.read(cx).focus_handle(cx).is_focused(window)
            {
                this.last_state_query = query.clone();
                this.sync.set_value(&this.search, query, window, cx);
            }

            cx.notify();
        });

        subs.push(blur_sub);
        subs.push(state_obs);

        Self {
            state,
            search,
            sync,
            last_state_query: initial_query,
            last_replace_rev: initial_replace_rev,
            _subs: subs,
        }
    }

    /// Moves keyboard focus into the sidebar's search input.
    pub fn focus_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Returns the search [`InputState`] entity for focused-input race tests.
    #[cfg(test)]
    pub fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }
}

impl Render for SidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            selected,
            mailboxes,
            unsure,
            triage,
            expanded,
            show_settings,
            accounts,
            enabled_account_ids,
        ) = {
            let s = self.state.read(cx);
            let accounts: Vec<(String, String, bool)> = s
                .backend
                .cfg
                .accounts_enabled()
                .map(|a| {
                    (
                        a.id.clone(),
                        a.display_name().to_string(),
                        s.backend.cfg.classify_enabled_for(a),
                    )
                })
                .collect();
            let ids = enabled_ids(&s.backend.cfg);

            (
                s.selected_mailbox.clone(),
                s.mailboxes.clone(),
                s.unsure.clone(),
                s.triage,
                s.expanded.clone(),
                s.show_settings,
                accounts,
                ids,
            )
        };
        let multi = accounts.len() > 1;
        let rows = if multi {
            let names: Vec<(String, String)> = accounts
                .iter()
                .map(|(id, name, _)| (id.clone(), name.clone()))
                .collect();

            sidebar_rows(
                &mailbox_groups(&mailboxes, &enabled_account_ids),
                &expanded,
                &names,
                &mailboxes,
            )
        } else {
            Vec::new()
        };
        let mut own: Vec<_> = accounts
            .first()
            .filter(|_| !multi)
            .map(|(id, _, _)| mailboxes.iter().filter(|m| m.account_id == *id).collect())
            .unwrap_or_default();

        own.sort_by_key(|m| m.role.is_none());

        let mut role = false;
        let group_roles: Vec<bool> = rows
            .iter()
            .map(|row| {
                if let SidebarRow::Group { role: r, .. } = row {
                    role = r.is_some();
                }

                role
            })
            .collect();
        let own_roles: Vec<bool> = own.iter().map(|m| m.role.is_some()).collect();
        let unsure_count: usize = unsure.values().sum();
        let classifying = accounts.iter().any(|(_, _, on)| *on);
        let state = self.state.clone();
        let mut items: Vec<gpui_kit::AnyElement> = Vec::new();

        items.push(
            render_row(
                RowSpec {
                    key: "triage".into(),
                    icon: IconName::SquareCheck,
                    name: "Triage".into(),
                    unread: triage as i64,
                    selected: selected == Some(Folder::Triage),
                    folder: Folder::Triage,
                    member: false,
                    group_key: None,
                    empty_name: None,
                },
                state.clone(),
                cx,
            )
            .into_any_element(),
        );

        for (at, row) in rows.into_iter().enumerate() {
            if let Some(title) = eyebrow(&group_roles, at) {
                items.push(render_eyebrow(title, cx).into_any_element());
            }

            match row {
                SidebarRow::Group {
                    key,
                    name,
                    role,
                    unread,
                    ..
                } => {
                    let folder = Folder::Merged { key: key.clone() };
                    let empty_name = emptyable(role.as_deref(), &name);

                    items.push(
                        render_row(
                            RowSpec {
                                key: key.clone(),
                                icon: role_icon(role.as_deref()),
                                name,
                                unread,
                                selected: selected.as_ref() == Some(&folder),
                                folder,
                                member: false,
                                group_key: Some(key),
                                empty_name,
                            },
                            state.clone(),
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                SidebarRow::Member {
                    folder,
                    label,
                    unread,
                } => {
                    let key = format!("{folder:?}");
                    let empty_name = match &folder {
                        Folder::Mailbox { account_id, id } => mailboxes
                            .iter()
                            .find(|m| m.account_id == *account_id && m.id == *id)
                            .and_then(|m| emptyable(m.role.as_deref(), &label)),
                        _ => None,
                    };

                    items.push(
                        render_row(
                            RowSpec {
                                key,
                                icon: IconName::Folder,
                                name: label,
                                unread,
                                selected: selected.as_ref() == Some(&folder),
                                folder,
                                member: true,
                                group_key: None,
                                empty_name,
                            },
                            state.clone(),
                            cx,
                        )
                        .into_any_element(),
                    );
                }
            }
        }

        for (at, m) in own.into_iter().enumerate() {
            if let Some(title) = eyebrow(&own_roles, at) {
                items.push(render_eyebrow(title, cx).into_any_element());
            }

            let folder = Folder::Mailbox {
                account_id: m.account_id.clone(),
                id: m.id.clone(),
            };

            items.push(
                render_row(
                    RowSpec {
                        key: format!("{}/{}", m.account_id, m.id),
                        icon: role_icon(m.role.as_deref()),
                        name: m.name.clone(),
                        unread: m.unread,
                        selected: selected.as_ref() == Some(&folder),
                        folder,
                        member: false,
                        group_key: None,
                        empty_name: emptyable(m.role.as_deref(), &m.name),
                    },
                    state.clone(),
                    cx,
                )
                .into_any_element(),
            );
        }

        if classifying || unsure_count > 0 {
            items.push(
                render_row(
                    RowSpec {
                        key: "unsure".into(),
                        icon: IconName::Flag,
                        name: "Unsure".into(),
                        unread: unsure_count as i64,
                        selected: selected == Some(Folder::Unsure),
                        folder: Folder::Unsure,
                        member: false,
                        group_key: None,
                        empty_name: None,
                    },
                    state.clone(),
                    cx,
                )
                .into_any_element(),
            );
        }

        let has_search_text = !self.search.read(cx).value().is_empty();
        let head = h_flex()
            .flex_none()
            .h(px(HEAD))
            .px(px(8.0))
            .gap(px(4.0))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("hide-sidebar")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::PanelLeftClose).size_4())
                    .accessibility_label("Hide sidebar (Ctrl+B)")
                    .tooltip("Hide sidebar (Ctrl+B)")
                    .on_click({
                        let state = state.clone();
                        move |_, _, cx| {
                            state.update(cx, |s, cx| s.toggle_sidebar(cx));
                        }
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.search).id("search").small()),
            )
            .when(has_search_text, |this| {
                let state = state.clone();

                this.child(
                    Button::new("clear-search")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::X).size(px(14.0)))
                        .accessibility_label("Clear search")
                        .tooltip("Clear search")
                        .on_click(move |_, _, cx| {
                            state.update(cx, |s, cx| s.clear_search(cx));
                        }),
                )
            });

        let footer = div()
            .flex_none()
            .p(px(8.0))
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("open-settings")
                    .ghost()
                    .w_full()
                    .selected(show_settings)
                    .icon(Icon::new(IconName::Settings).size_4())
                    .accessibility_label("Settings")
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .child(text::text("Settings")),
                    )
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.open_settings(cx));
                    }),
            );

        v_flex()
            .id("sidebar")
            .test_support()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().foreground)
            .child(head)
            .child(
                v_flex()
                    .id("mailboxes")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(8.0))
                    .gap(px(2.0))
                    .children(items),
            )
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eyebrows_head_the_role_rows_and_the_first_folder() {
        let roles = [true, true, false, false];

        assert_eq!(eyebrow(&roles, 0), Some("Mailboxes"));
        assert_eq!(eyebrow(&roles, 1), None);
        assert_eq!(eyebrow(&roles, 2), Some("Folders"));
        assert_eq!(eyebrow(&roles, 3), None);
        assert_eq!(eyebrow(&[false], 0), Some("Folders"));
        assert_eq!(eyebrow(&[], 0), None);
    }
}
