//! Mailbox sidebar view: search box, folder list with unread badges, and
//! Settings footer button.

use std::sync::{Arc, LazyLock};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, Focusable as _, FontFeatures,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    px,
};
use posto_core::shortcuts::Action;

use crate::app::{AppState, SidebarRow, sidebar_rows};
use crate::keymap;
use crate::state::Folder;
use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::{
    HEAD, RADIUS_SM, TRAY_GAP, account_color, categorical_color, pill_colors, role_color, text,
};

/// OpenType tabular-numerals font feature (`tnum = 1`) for aligned badge counts.
fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_string(), 1)]));

    FontFeatures(TNUM.clone())
}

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
/// above the first row when it has a role, `"Labels"` above the first row
/// without a role.
fn eyebrow(roles: &[bool], at: usize) -> Option<&'static str> {
    match (at, roles.get(at)) {
        (0, _) if roles.first() == Some(&true) => Some("Mailboxes"),
        (_, Some(false)) if !roles[..at].contains(&false) => Some("Labels"),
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
        .px(px(10.0))
        .pb(px(4.0))
        .text_size(px(11.0))
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(text::text(title.to_uppercase()))
}

/// Semantic tint for a sidebar navigation icon.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarIconTint {
    /// High-signal primary tint (`Triage`).
    Primary,
    /// Attention warning tint (`Unsure`).
    Warning,
    /// Mailbox role semantic tint (`inbox`, `drafts`, `sent`, `archive`, `junk`, `trash`).
    Role(String),
}

/// Leading visual marker for a sidebar navigation row.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowMarker {
    /// Semantic role or focus icon tinted from the active theme palette.
    Icon(IconName, SidebarIconTint),
    /// Custom label color dot tinted by label name via [`categorical_color`].
    LabelDot(String),
    /// Expanded account sub-row dot tinted by `account_id` via [`account_color`].
    AccountDot(String),
}

/// Resolves the leading marker for a mailbox or custom label row: role rows get
/// a semantic role icon, while role-less custom labels get a colored dot.
fn row_marker(role: Option<&str>, name: &str) -> RowMarker {
    if let Some(role) = role {
        RowMarker::Icon(
            role_icon(Some(role)),
            SidebarIconTint::Role(role.to_string()),
        )
    } else {
        RowMarker::LabelDot(name.to_string())
    }
}

/// Resolves the icon color for a sidebar navigation row from the active theme.
fn row_icon_color(tint: &SidebarIconTint, theme: &gpui_kit::component::Theme) -> gpui_kit::Hsla {
    match tint {
        SidebarIconTint::Primary => theme.primary,
        SidebarIconTint::Warning => theme.warning,
        SidebarIconTint::Role(role) => role_color(Some(role.as_str()), theme),
    }
}

/// Count badge tier for a sidebar row.
#[derive(Clone, Copy)]
enum BadgeTier {
    /// High-signal primary tinted pill (Triage, Inbox).
    Primary,
    /// Attention warning tinted pill (Unsure).
    Warning,
    /// Calm muted tabular numeral (all other mailboxes and labels).
    Muted,
}

/// One cached display entry inside [`SidebarView`], rebuilt only when
/// `AppState::sidebar_rev` advances.
enum CachedSidebarItem {
    /// Section eyebrow label (`"Focus"` / `"Mailboxes"` / `"Labels"`).
    Eyebrow(&'static str),
    /// Clickable folder or group row specification.
    Row(RowSpec),
}

/// Properties for one clickable folder row in the sidebar.
struct RowSpec {
    /// Element key under `("folder", key)`.
    key: String,
    /// Leading semantic icon or account dot.
    marker: RowMarker,
    /// Display label.
    name: String,
    /// Unread message count shown when positive.
    unread: i64,
    /// Badge prominence tier.
    badge_tier: BadgeTier,
    /// Whether this row is the active folder.
    selected: bool,
    /// Folder selected on click.
    folder: Folder,
    /// Indented under an expanded group when true.
    member: bool,
    /// Group key for expand/collapse on merged rows.
    group_key: Option<String>,
    /// Whether this merged group row is currently expanded.
    expanded: bool,
    /// Display name for the Trash/Spam "Empty …" menu on right-click.
    empty_name: Option<String>,
}

/// Renders a single folder or group row in the sidebar.
fn render_row(
    spec: &RowSpec,
    enabled_account_ids: &[&str],
    state: Entity<AppState>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let id = (
        ElementId::from("folder"),
        SharedString::from(spec.key.clone()),
    );
    let selected = spec.selected;
    let folder = spec.folder.clone();
    let group_key = spec.group_key.clone();
    let empty_name = spec.empty_name.clone();
    let row_surface = if selected {
        theme.list_active
    } else {
        theme.sidebar
    };
    let leading = match &spec.marker {
        RowMarker::Icon(icon, tint) => Icon::new(*icon)
            .size_4()
            .text_color(row_icon_color(tint, theme))
            .into_any_element(),
        RowMarker::LabelDot(name) => div()
            .flex_none()
            .size(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(7.0))
                    .rounded_full()
                    .bg(categorical_color(name, theme)),
            )
            .into_any_element(),
        RowMarker::AccountDot(account_id) => div()
            .flex_none()
            .size(px(8.0))
            .mx(px(4.0))
            .rounded_full()
            .bg(account_color(account_id, enabled_account_ids, theme))
            .into_any_element(),
    };

    h_flex()
        .id(id)
        .test_support()
        .relative()
        .w_full()
        .items_center()
        .gap(px(8.0))
        .py(px(6.0))
        .pr(px(8.0))
        .pl(px(if spec.member { 30.0 } else { 10.0 }))
        .rounded(px(RADIUS_SM))
        .cursor_pointer()
        .when(selected, |this| {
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
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme.list_hover))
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
            let state = state.clone();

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
        .child(leading)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(text::text(spec.name.clone())),
        )
        .when(spec.unread > 0, |this| {
            let count_text = spec.unread.to_string();

            match spec.badge_tier {
                BadgeTier::Primary => {
                    let pill = pill_colors(theme.primary, row_surface);

                    this.child(
                        div()
                            .flex_none()
                            .min_w(px(20.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(9.0))
                            .bg(pill.bg)
                            .border_1()
                            .border_color(pill.border)
                            .text_color(pill.fg)
                            .text_size(px(11.0))
                            .font_semibold()
                            .font_features(tabular_nums())
                            .text_center()
                            .child(text::text(count_text)),
                    )
                }
                BadgeTier::Warning => {
                    let pill = pill_colors(theme.warning, row_surface);

                    this.child(
                        div()
                            .flex_none()
                            .min_w(px(20.0))
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(9.0))
                            .bg(pill.bg)
                            .border_1()
                            .border_color(pill.border)
                            .text_color(pill.fg)
                            .text_size(px(11.0))
                            .font_semibold()
                            .font_features(tabular_nums())
                            .text_center()
                            .child(text::text(count_text)),
                    )
                }
                BadgeTier::Muted => this.child(
                    div()
                        .flex_none()
                        .px(px(4.0))
                        .text_color(theme.muted_foreground)
                        .text_size(px(11.0))
                        .font_normal()
                        .font_features(tabular_nums())
                        .text_right()
                        .child(text::text(count_text)),
                ),
            }
        })
        .when_some(spec.group_key.clone(), |this, key| {
            let state = state.clone();
            let chevron = if spec.expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            let label = if spec.expanded {
                format!("Collapse {}", spec.name)
            } else {
                format!("Expand {}", spec.name)
            };

            this.child(
                div()
                    .id((
                        ElementId::from("folder-toggle"),
                        SharedString::from(key.clone()),
                    ))
                    .test_support()
                    .flex_none()
                    .size(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS_SM))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.list_hover))
                    .aria_label(label)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        state.update(cx, |s, cx| s.toggle_expanded(&key, cx));
                    })
                    .child(
                        Icon::new(chevron)
                            .size(px(12.0))
                            .text_color(theme.muted_foreground),
                    ),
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
    /// Revision `cached_items` was built for (`AppState::sidebar_rev`).
    cached_rev: Option<u64>,
    /// Precomputed sidebar eyebrow and folder rows.
    cached_items: Vec<CachedSidebarItem>,
    /// Test-only counter of cached row rebuilds.
    #[cfg(test)]
    rebuild_count: usize,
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
            cached_rev: None,
            cached_items: Vec::new(),
            #[cfg(test)]
            rebuild_count: 0,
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

    /// Returns how many times the cached sidebar row model has been rebuilt.
    #[cfg(test)]
    pub fn rebuild_count(&self) -> usize {
        self.rebuild_count
    }

    /// Rebuilds the cached sidebar row model from `AppState` for `sidebar_rev`.
    fn rebuild_items(&mut self, sidebar_rev: u64, cx: &App) {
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
        let selected = &s.selected_mailbox;
        let mailboxes = &s.mailboxes;
        let multi = accounts.len() > 1;
        let rows = if multi {
            let names: Vec<(String, String)> = accounts
                .iter()
                .map(|(id, name, _)| (id.clone(), name.clone()))
                .collect();

            sidebar_rows(s.mailbox_groups(), &s.expanded, &names, mailboxes)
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
        let unsure_count: usize = s.unsure.values().sum();
        let classifying = accounts.iter().any(|(_, _, on)| *on);
        let mut items = Vec::new();

        items.push(CachedSidebarItem::Eyebrow("Focus"));
        items.push(CachedSidebarItem::Row(RowSpec {
            key: "triage".into(),
            marker: RowMarker::Icon(IconName::SquareCheck, SidebarIconTint::Primary),
            name: "Triage".into(),
            unread: s.triage as i64,
            badge_tier: BadgeTier::Primary,
            selected: *selected == Some(Folder::Triage),
            folder: Folder::Triage,
            member: false,
            group_key: None,
            expanded: false,
            empty_name: None,
        }));

        if classifying || unsure_count > 0 {
            items.push(CachedSidebarItem::Row(RowSpec {
                key: "unsure".into(),
                marker: RowMarker::Icon(IconName::Flag, SidebarIconTint::Warning),
                name: "Unsure".into(),
                unread: unsure_count as i64,
                badge_tier: BadgeTier::Warning,
                selected: *selected == Some(Folder::Unsure),
                folder: Folder::Unsure,
                member: false,
                group_key: None,
                expanded: false,
                empty_name: None,
            }));
        }

        for (at, row) in rows.into_iter().enumerate() {
            if let Some(title) = eyebrow(&group_roles, at) {
                items.push(CachedSidebarItem::Eyebrow(title));
            }

            match row {
                SidebarRow::Group {
                    key,
                    name,
                    role,
                    unread,
                    expanded,
                } => {
                    let folder = Folder::Merged { key: key.clone() };
                    let empty_name = emptyable(role.as_deref(), &name);
                    let badge_tier = if role.as_deref() == Some("inbox") {
                        BadgeTier::Primary
                    } else {
                        BadgeTier::Muted
                    };
                    let marker = row_marker(role.as_deref(), &name);

                    items.push(CachedSidebarItem::Row(RowSpec {
                        key: key.clone(),
                        marker,
                        name,
                        unread,
                        badge_tier,
                        selected: selected.as_ref() == Some(&folder),
                        folder,
                        member: false,
                        group_key: Some(key),
                        expanded,
                        empty_name,
                    }));
                }
                SidebarRow::Member {
                    folder,
                    label,
                    unread,
                } => {
                    let key = format!("{folder:?}");
                    let (account_id, empty_name) = match &folder {
                        Folder::Mailbox { account_id, id } => {
                            let empty = mailboxes
                                .iter()
                                .find(|m| m.account_id == *account_id && m.id == *id)
                                .and_then(|m| emptyable(m.role.as_deref(), &label));
                            (account_id.clone(), empty)
                        }
                        _ => (String::new(), None),
                    };

                    items.push(CachedSidebarItem::Row(RowSpec {
                        key,
                        marker: RowMarker::AccountDot(account_id),
                        name: label,
                        unread,
                        badge_tier: BadgeTier::Muted,
                        selected: selected.as_ref() == Some(&folder),
                        folder,
                        member: true,
                        group_key: None,
                        expanded: false,
                        empty_name,
                    }));
                }
            }
        }

        for (at, m) in own.into_iter().enumerate() {
            if let Some(title) = eyebrow(&own_roles, at) {
                items.push(CachedSidebarItem::Eyebrow(title));
            }

            let folder = Folder::Mailbox {
                account_id: m.account_id.clone(),
                id: m.id.clone(),
            };
            let badge_tier = if m.role.as_deref() == Some("inbox") {
                BadgeTier::Primary
            } else {
                BadgeTier::Muted
            };
            let marker = row_marker(m.role.as_deref(), &m.name);

            items.push(CachedSidebarItem::Row(RowSpec {
                key: format!("{}/{}", m.account_id, m.id),
                marker,
                name: m.name.clone(),
                unread: m.unread,
                badge_tier,
                selected: selected.as_ref() == Some(&folder),
                folder,
                member: false,
                group_key: None,
                expanded: false,
                empty_name: emptyable(m.role.as_deref(), &m.name),
            }));
        }

        self.cached_items = items;
        self.cached_rev = Some(sidebar_rev);
        #[cfg(test)]
        {
            self.rebuild_count += 1;
        }
    }
}

impl Render for SidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sidebar_rev, show_settings, compose_chord, enabled_account_ids) = {
            let s = self.state.read(cx);
            let chord = s
                .keymap
                .chord_for(Action::Compose)
                .map(|c| keymap::chord_text(&c));
            let enabled: Vec<String> = s
                .backend
                .cfg
                .accounts_enabled()
                .map(|a| a.id.clone())
                .collect();

            (s.sidebar_rev, s.show_settings, chord, enabled)
        };

        if self.cached_rev != Some(sidebar_rev) {
            self.rebuild_items(sidebar_rev, cx);
        }

        let enabled_refs: Vec<&str> = enabled_account_ids.iter().map(String::as_str).collect();
        let state = self.state.clone();
        let items: Vec<gpui_kit::AnyElement> = self
            .cached_items
            .iter()
            .map(|entry| match entry {
                CachedSidebarItem::Eyebrow(title) => render_eyebrow(title, cx).into_any_element(),
                CachedSidebarItem::Row(spec) => {
                    render_row(spec, &enabled_refs, state.clone(), cx).into_any_element()
                }
            })
            .collect();

        let has_search_text = !self.search.read(cx).value().is_empty();
        let head = h_flex()
            .flex_none()
            .h(px(HEAD))
            .pl(px(8.0))
            .pr(px(TRAY_GAP))
            .gap(px(4.0))
            .items_center()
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

        let compose_cta = div()
            .flex_none()
            .pl(px(8.0))
            .pr(px(TRAY_GAP))
            .pt(px(8.0))
            .pb(px(4.0))
            .child(
                Button::new("sidebar-compose")
                    .primary()
                    .small()
                    .w_full()
                    .rounded_full()
                    .icon(Icon::new(IconName::SquarePen).size_4())
                    .accessibility_label("Compose")
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(div().font_medium().child(text::text("Compose")))
                            .when_some(compose_chord, |this, chord| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded_full()
                                        .bg(cx.theme().primary_foreground.opacity(0.16))
                                        .text_size(px(11.0))
                                        .text_color(cx.theme().primary_foreground.opacity(0.9))
                                        .child(text::text(chord)),
                                )
                            }),
                    )
                    .on_click({
                        let state = state.clone();
                        move |_, _, cx| {
                            state.update(cx, |s, cx| s.dispatch(Action::Compose, false, cx));
                        }
                    }),
            );

        let footer = div()
            .flex_none()
            .pl(px(8.0))
            .pr(px(TRAY_GAP))
            .py(px(8.0))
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
            .child(compose_cta)
            .child(
                v_flex()
                    .id("mailboxes")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pl(px(8.0))
                    .pr(px(TRAY_GAP))
                    .pt(px(2.0))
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
        assert_eq!(eyebrow(&roles, 2), Some("Labels"));
        assert_eq!(eyebrow(&roles, 3), None);
        assert_eq!(eyebrow(&[false], 0), Some("Labels"));
        assert_eq!(eyebrow(&[], 0), None);
    }

    #[gpui_kit::test]
    fn row_icon_color_uses_semantic_theme_hues(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let theme = cx.theme();

            assert_eq!(
                row_icon_color(&SidebarIconTint::Primary, theme),
                theme.primary
            );
            assert_eq!(
                row_icon_color(&SidebarIconTint::Warning, theme),
                theme.warning
            );
            assert_eq!(
                row_icon_color(&SidebarIconTint::Role("inbox".into()), theme),
                theme.blue
            );
            assert_eq!(
                row_icon_color(&SidebarIconTint::Role("trash".into()), theme),
                theme.danger
            );
        });
    }

    #[test]
    fn sidebar_uses_label_dot_for_custom_labels_and_semantic_icon_for_roles() {
        assert_eq!(
            row_marker(Some("inbox"), "Inbox"),
            RowMarker::Icon(IconName::Inbox, SidebarIconTint::Role("inbox".to_string()))
        );
        assert_eq!(
            row_marker(Some("trash"), "Trash"),
            RowMarker::Icon(IconName::Trash, SidebarIconTint::Role("trash".to_string()))
        );
        assert_eq!(
            row_marker(None, "Receipts"),
            RowMarker::LabelDot("Receipts".to_string())
        );
    }
}
