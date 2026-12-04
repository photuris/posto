//! Middle pane: virtualised list with one row per email (avatar, sender, date,
//! subject, preview, status marks, and mailbox/classification chips).

#[cfg(test)]
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use chrono::NaiveDate;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _, VirtualListScrollHandle,
    h_flex, v_flex, v_virtual_list,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Render, ScrollStrategy, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    px, size,
};
use posto_core::classify::Tray;
use posto_core::shortcuts::Action;
use posto_core::store::mailbox_groups;

use crate::app::{AppState, enabled_ids, tray_label};
use crate::format;
use crate::selection::{Click, Selection};
use crate::state::{Folder, row_key};
use crate::views::{HEAD, RADIUS_MD, hue_color, on_hue_color, sidebar, text};

/// Base height of a row with sender + subject only (px), excluding the vertical gutter.
const ROW_BASE_HEIGHT: f32 = 60.0;
/// Additional height allocated when a row has a non-empty preview (px).
const ROW_PREVIEW_HEIGHT: f32 = 34.0;
/// Additional height allocated when a row has any mailbox/account/tray/unsure chips (px).
const ROW_CHIPS_HEIGHT: f32 = 24.0;
/// Bottom gutter included inside every row wrapper so item heights are exact (px).
const ROW_GUTTER: f32 = 2.0;
/// Height of the trailing "Load more" item when `has_more` is true (px).
const LOAD_MORE_HEIGHT: f32 = 44.0;

/// Precomputed display data for a single email row, rebuilt only when
/// `(AppState::list_rev, local_date)` changes.
struct PreparedRow {
    /// Account-scoped row key (`<account>/<id>`).
    key: SharedString,
    /// Hover group name for swapping the date with quick-action buttons.
    group_name: SharedString,
    /// Sender (or recipient in Sent/Drafts) display name.
    name: SharedString,
    /// Avatar initials derived from `name`.
    initials: SharedString,
    /// Deterministic avatar hue in `0..360`.
    hue: u16,
    /// Subject line text.
    subject: SharedString,
    /// Preview snippet (empty when none).
    preview: SharedString,
    /// Formatted short date string.
    date_text: SharedString,
    /// Whether the email is unread.
    is_unread: bool,
    /// Whether the email is flagged.
    is_flagged: bool,
    /// Whether the email has attachments.
    has_attachment: bool,
    /// Account + mailbox label chips `(label, hue)`.
    chips: Vec<(SharedString, u16)>,
    /// Unapplied classifier tray chip, if shown.
    tray_chip: Option<SharedString>,
    /// Whether to show the `Unsure` classifier chip.
    unsure_chip: bool,
    /// Total height supplied to `v_virtual_list` (including [`ROW_GUTTER`]).
    row_height: f32,
}

/// Virtualised message-list pane entity owned by [`crate::app::Shell`].
pub struct MessageListView {
    /// Central application state.
    state: Entity<AppState>,
    /// Scroll handle shared by `v_virtual_list` and its vertical scrollbar.
    scroll_handle: VirtualListScrollHandle,
    /// `(list_rev, local_date)` for which the cached rows and sizes were built.
    cache_key: Option<(u64, NaiveDate)>,
    /// Precomputed `(account_id, mailbox_id) -> name` lookup map.
    mailbox_names: HashMap<(String, String), String>,
    /// Precomputed row data in list order.
    rows: Vec<PreparedRow>,
    /// Authoritative per-item sizes passed to `v_virtual_list`.
    item_sizes: Rc<Vec<Size<Pixels>>>,
    /// Header title for the current folder or search.
    title: SharedString,
    /// Header count line for the current folder or search.
    counts: SharedString,
    /// Empty-state message when `rows` is empty.
    empty_label: &'static str,
    /// Whether a trailing "Load more" item is appended after `rows`.
    has_more: bool,
    /// Test-only counter of row elements constructed by [`Self::build_row`].
    #[cfg(test)]
    row_build_count: Cell<usize>,
    /// Subscription observing `state`.
    _sub: Subscription,
}

impl MessageListView {
    /// Creates a new [`MessageListView`] observing `state`.
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&state, |_, _, cx| cx.notify());

        Self {
            state,
            scroll_handle: VirtualListScrollHandle::new(),
            cache_key: None,
            mailbox_names: HashMap::new(),
            rows: Vec::new(),
            item_sizes: Rc::new(Vec::new()),
            title: SharedString::from("Posto"),
            counts: SharedString::default(),
            empty_label: "No messages",
            has_more: false,
            #[cfg(test)]
            row_build_count: Cell::new(0),
            _sub: sub,
        }
    }

    /// Returns the number of row elements constructed since the last reset.
    #[cfg(test)]
    pub fn row_build_count(&self) -> usize {
        self.row_build_count.get()
    }

    /// Resets the row-element construction counter to zero.
    #[cfg(test)]
    pub fn reset_row_build_count(&self) {
        self.row_build_count.set(0);
    }

    /// Returns the virtual-list scroll handle for test navigation.
    #[cfg(test)]
    pub fn scroll_handle(&self) -> &VirtualListScrollHandle {
        &self.scroll_handle
    }

    /// Rebuilds the cached mailbox name map, header strings, prepared rows, and
    /// `item_sizes` from `AppState`.
    fn rebuild_cache(&mut self, list_rev: u64, today: NaiveDate, cx: &App) {
        let s = self.state.read(cx);
        let now = chrono::Utc::now();
        let current = &s.selected_mailbox;
        let searching = !s.search_query.trim().is_empty();
        let enabled = enabled_ids(&s.backend.cfg);

        self.mailbox_names.clear();
        self.mailbox_names.reserve(s.mailboxes.len());

        for m in &s.mailboxes {
            self.mailbox_names
                .insert((m.account_id.clone(), m.id.clone()), m.name.clone());
        }

        let mailbox = match current {
            Some(Folder::Mailbox { account_id, id }) => s
                .mailboxes
                .iter()
                .find(|m| m.account_id == *account_id && m.id == *id),
            _ => None,
        };
        let group = match current {
            Some(Folder::Merged { key }) => mailbox_groups(&s.mailboxes, &enabled)
                .into_iter()
                .find(|g| g.key == *key),
            _ => None,
        };
        let group_members: HashSet<(&str, &str)> = group
            .as_ref()
            .map(|g| {
                g.members
                    .iter()
                    .map(|(a, id)| (a.as_str(), id.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        let account_names: HashMap<&str, &str> = s
            .backend
            .cfg
            .accounts_enabled()
            .map(|a| (a.id.as_str(), a.display_name()))
            .collect();
        // Rows of several accounts say which account they belong to.
        let tag_accounts = account_names.len() > 1
            && (group.is_some() || searching || *current == Some(Folder::Triage));
        // Sent and drafts are about who the mail went to.
        let folder_role = mailbox
            .and_then(|m| m.role.as_deref())
            .or(group.as_ref().and_then(|g| g.role.as_deref()));
        let show_recipient = matches!(folder_role, Some("sent" | "drafts"));

        let (title, counts) = match (mailbox, searching) {
            (_, true) => ("Search".to_string(), format!("{} results", s.emails.len())),
            (None, _) => match current {
                Some(Folder::Triage) => {
                    ("Triage".to_string(), format!("{} to deal with", s.triage))
                }
                Some(Folder::Unsure) => (
                    "Unsure".to_string(),
                    format!("{} messages to review", s.emails.len()),
                ),
                _ => match &group {
                    Some(g) => (
                        g.name.clone(),
                        format!("{} messages, {} unread", g.total, g.unread),
                    ),
                    None => ("Posto".to_string(), String::new()),
                },
            },
            (Some(m), _) => (
                m.name.clone(),
                format!("{} messages, {} unread", m.total, m.unread),
            ),
        };

        self.title = SharedString::from(title);
        self.counts = SharedString::from(counts);
        self.empty_label = if *current == Some(Folder::Triage) && !searching {
            "Nothing owed"
        } else {
            "No messages"
        };
        self.has_more = s.has_more;

        let mailbox_names_ref: HashMap<(&str, &str), &str> = self
            .mailbox_names
            .iter()
            .map(|((a, id), name)| ((a.as_str(), id.as_str()), name.as_str()))
            .collect();

        let mut rows = Vec::with_capacity(s.emails.len());
        let mut sizes = Vec::with_capacity(s.emails.len() + usize::from(self.has_more));

        for e in &s.emails {
            let key = row_key(e);
            let people = if show_recipient { &e.to } else { &e.from };
            let person = people.first();
            let name = person.map(format::who).unwrap_or("(unknown)");
            let seed = person.map_or(name, |a| a.email.as_str());
            let hue = format::avatar_hue(seed);
            let account_chip = tag_accounts
                .then(|| account_names.get(e.account_id.as_str()).copied())
                .flatten()
                .map(|acc_name| (SharedString::from(acc_name), format::avatar_hue(acc_name)));
            let chips: Vec<(SharedString, u16)> = account_chip
                .into_iter()
                .chain(e.mailbox_ids.iter().filter_map(|id| {
                    let hide = match current {
                        Some(Folder::Mailbox {
                            account_id,
                            id: cur_id,
                        }) => e.account_id == *account_id && id == cur_id,
                        Some(Folder::Merged { .. }) => {
                            group_members.contains(&(e.account_id.as_str(), id.as_str()))
                        }
                        Some(Folder::Unsure | Folder::Triage) | None => false,
                    };

                    if hide {
                        return None;
                    }

                    let m_name = mailbox_names_ref
                        .get(&(e.account_id.as_str(), id.as_str()))
                        .copied()?;

                    Some((SharedString::from(m_name), format::avatar_hue(m_name)))
                }))
                .collect();
            // The tray's mailbox name, unless a mailbox chip or the open folder says it.
            let (tray_chip, unsure_chip) = match s.classified.get(&key) {
                Some((tray, unsure)) => {
                    let tray_name = Tray::parse_in(&s.backend.cfg.classify, tray)
                        .ok()
                        .map(|t| tray_label(&s.backend.cfg, &t));
                    let shown = tray_name
                        .filter(|n| {
                            !chips
                                .iter()
                                .any(|(c, _)| c.as_ref().eq_ignore_ascii_case(n))
                                && mailbox.is_none_or(|m| !m.name.eq_ignore_ascii_case(n))
                                && group.as_ref().is_none_or(|g| {
                                    // Grouping trims and lower-cases names; so does this.
                                    g.key != format!("name:{}", n.trim().to_lowercase())
                                        && !g.name.eq_ignore_ascii_case(n)
                                })
                        })
                        .map(SharedString::from);

                    (shown, *unsure)
                }
                None => (None, false),
            };
            let has_preview = !e.preview.is_empty();
            let has_chips = !chips.is_empty() || tray_chip.is_some() || unsure_chip;
            let row_height = ROW_BASE_HEIGHT
                + if has_preview { ROW_PREVIEW_HEIGHT } else { 0.0 }
                + if has_chips { ROW_CHIPS_HEIGHT } else { 0.0 }
                + ROW_GUTTER;
            let group_name = SharedString::from(format!("row-hover-{key}"));
            let date_text = SharedString::from(format::short_date(&e.received_at, now));
            let initials = SharedString::from(format::initials(name));

            sizes.push(size(px(0.0), px(row_height)));
            rows.push(PreparedRow {
                key: SharedString::from(key),
                group_name,
                name: SharedString::from(name),
                initials,
                hue,
                subject: SharedString::from(e.subject.clone()),
                preview: SharedString::from(e.preview.clone()),
                date_text,
                is_unread: e.is_unread(),
                is_flagged: e.is_flagged(),
                has_attachment: e.has_attachment,
                chips,
                tray_chip,
                unsure_chip,
                row_height,
            });
        }

        if self.has_more {
            sizes.push(size(px(0.0), px(LOAD_MORE_HEIGHT)));
        }

        self.rows = rows;
        self.item_sizes = Rc::new(sizes);
        self.cache_key = Some((list_rev, today));
    }

    /// Renders only the visible index `range` requested by `v_virtual_list`.
    fn render_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let selection = self.state.read(cx).selection.clone();

        range
            .filter_map(|ix| {
                if let Some(row) = self.rows.get(ix) {
                    Some(self.build_row(row, &selection, cx))
                } else if self.has_more && ix == self.rows.len() {
                    Some(self.build_load_more(cx))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Builds one email row element inside its fixed-height gutter wrapper.
    fn build_row(&self, row: &PreparedRow, selection: &Selection, cx: &App) -> AnyElement {
        #[cfg(test)]
        self.row_build_count.set(self.row_build_count.get() + 1);

        let key = row.key.as_ref();
        let is_selected = selection.is_selected(key);
        let is_focused = selection.focus.as_deref() == Some(key);
        let key_shared = row.key.clone();
        let group_name = row.group_name.clone();
        let row_id = row.key.clone();
        let menu_id = row.key.clone();
        let archive_id = row.key.clone();
        let delete_id = row.key.clone();
        let state = self.state.clone();

        let top_line = h_flex()
            .relative()
            .items_center()
            .line_height(px(18.0))
            .gap(px(6.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .when(row.is_unread, |this| this.font_bold())
                    .child(text::text(row.name.clone())),
            )
            .when(row.is_unread, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-unread"), key_shared.clone()))
                        .aria_label("Unread")
                        .tooltip(|window, cx| Tooltip::new("Unread").build(window, cx))
                        .flex_none()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(cx.theme().primary),
                )
            })
            .when(row.is_flagged, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-flag"), key_shared.clone()))
                        .aria_label("Flagged")
                        .tooltip(|window, cx| Tooltip::new("Flagged").build(window, cx))
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::Flag)
                                .size(px(12.0))
                                .text_color(cx.theme().primary),
                        ),
                )
            })
            .when(row.has_attachment, |this| {
                this.child(
                    div()
                        .id((ElementId::from("row-attachment"), key_shared.clone()))
                        .aria_label("Has attachment")
                        .tooltip(|window, cx| Tooltip::new("Has attachment").build(window, cx))
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::Paperclip)
                                .size(px(12.0))
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
            })
            .child(
                div()
                    .flex_none()
                    .min_w(px(42.0))
                    .text_right()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .group_hover(group_name.clone(), |style| style.invisible())
                    .child(text::text(row.date_text.clone())),
            )
            .child(
                h_flex()
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom_0()
                    .items_center()
                    .gap(px(2.0))
                    .invisible()
                    .group_hover(group_name.clone(), |style| style.visible())
                    .child(
                        Button::new((ElementId::from("row-archive"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Archive).size(px(14.0)))
                            .accessibility_label("Archive")
                            .tooltip("Archive")
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.click_email(archive_id.as_ref(), Click::Plain, cx);
                                        s.dispatch(Action::Archive, false, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new((ElementId::from("row-delete"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Trash).size(px(14.0)))
                            .accessibility_label("Delete")
                            .tooltip("Delete")
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.click_email(delete_id.as_ref(), Click::Plain, cx);
                                        s.dispatch(Action::Delete, false, cx);
                                    });
                                }
                            }),
                    ),
            );

        let has_chips = !row.chips.is_empty() || row.tray_chip.is_some() || row.unsure_chip;
        let row_el = h_flex()
            .id((ElementId::from("row"), key_shared.clone()))
            .test_support()
            .group(group_name)
            .w_full()
            .items_start()
            .gap(px(10.0))
            .py(px(8.0))
            .px(px(10.0))
            .rounded(px(RADIUS_MD))
            .border_2()
            .border_color(if is_focused {
                cx.theme().primary
            } else {
                cx.theme().transparent
            })
            .cursor_pointer()
            .when(is_selected, |this| this.bg(cx.theme().list_active))
            .when(!is_selected, |this| {
                this.hover(|style| style.bg(cx.theme().list_hover))
            })
            .on_click({
                let state = state.clone();
                move |ev, _, cx| {
                    let m = ev.modifiers();
                    let kind = if m.platform || m.control {
                        Click::Toggle
                    } else if m.shift {
                        Click::Range
                    } else {
                        Click::Plain
                    };

                    state.update(cx, |s, cx| s.click_email(row_id.as_ref(), kind, cx));
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let state = state.clone();
                move |ev, _, cx| {
                    cx.stop_propagation();
                    state.update(cx, |s, cx| {
                        s.open_message_menu(
                            menu_id.as_ref(),
                            f64::from(ev.position.x.as_f32()),
                            f64::from(ev.position.y.as_f32()),
                            cx,
                        );
                    });
                }
            })
            .child(
                div()
                    .flex_none()
                    .size(px(36.0))
                    .rounded_full()
                    .bg(hue_color(row.hue))
                    .text_color(on_hue_color(row.hue))
                    .text_xs()
                    .font_semibold()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(text::text(row.initials.clone())),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(top_line)
                    .child(
                        div()
                            .line_height(px(18.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(row.is_unread, |this| this.font_bold())
                            .child(text::text(row.subject.clone())),
                    )
                    .when(!row.preview.is_empty(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .line_height(px(16.0))
                                .text_color(cx.theme().muted_foreground)
                                .overflow_hidden()
                                .max_h(px(32.0))
                                .child(text::text(row.preview.clone())),
                        )
                    })
                    .when(has_chips, |this| {
                        this.child(
                            h_flex()
                                .overflow_hidden()
                                .h(px(20.0))
                                .items_center()
                                .gap(px(4.0))
                                .mt(px(4.0))
                                .children(row.chips.iter().map(|(chip, chip_hue)| {
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_size(px(11.0))
                                        .px(px(7.0))
                                        .rounded(px(10.0))
                                        .bg(hue_color(*chip_hue).opacity(0.2))
                                        .text_color(cx.theme().foreground)
                                        .child(text::text(chip.clone()))
                                }))
                                .when_some(row.tray_chip.clone(), |this, tray_name| {
                                    this.child(
                                        div()
                                            .id((ElementId::from("row-tray"), key_shared.clone()))
                                            .aria_description("Classified as")
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Classified as").build(window, cx)
                                            })
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_size(px(11.0))
                                            .px(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(cx.theme().secondary)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(tray_name)),
                                    )
                                })
                                .when(row.unsure_chip, |this| {
                                    this.child(
                                        div()
                                            .id((ElementId::from("row-unsure"), key_shared.clone()))
                                            .aria_description("Jev was not sure; review it")
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Jev was not sure; review it")
                                                    .build(window, cx)
                                            })
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_size(px(11.0))
                                            .px(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(cx.theme().primary)
                                            .text_color(cx.theme().primary_foreground)
                                            .child(text::text("Unsure")),
                                    )
                                }),
                        )
                    }),
            );

        div()
            .w_full()
            .h(px(row.row_height))
            .pb(px(ROW_GUTTER))
            .overflow_hidden()
            .child(row_el)
            .into_any_element()
    }

    /// Builds the trailing "Load more" button row when another page may exist.
    fn build_load_more(&self, _cx: &App) -> AnyElement {
        let state = self.state.clone();

        div()
            .w_full()
            .h(px(LOAD_MORE_HEIGHT))
            .overflow_hidden()
            .child(
                h_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(text::labelled(
                        Button::new("load-more")
                            .small()
                            .label("Load more")
                            .on_click(move |_, _, cx| {
                                state.update(cx, |s, cx| s.load_more(cx));
                            }),
                        "Load more",
                    )),
            )
            .into_any_element()
    }
}

impl Render for MessageListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let today = chrono::Local::now().date_naive();
        let (list_rev, picked, sidebar_open, unread_only) = {
            let s = self.state.read(cx);

            (s.list_rev, s.selection.len(), s.sidebar_open, s.unread_only)
        };

        if self.cache_key != Some((list_rev, today)) {
            self.rebuild_cache(list_rev, today, cx);
        }

        let scroll_request = self.state.update(cx, |s, _| s.scroll_request.take());

        if let Some(target_key) = scroll_request
            && let Some(ix) = self.rows.iter().position(|r| r.key.as_ref() == target_key)
        {
            self.scroll_handle
                .scroll_to_item(ix, ScrollStrategy::Nearest);
        }

        let head = h_flex()
            .flex_none()
            .h(px(HEAD))
            .pr(px(12.0))
            .pl(px(if sidebar_open { 12.0 } else { 8.0 }))
            .gap(px(10.0))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(!sidebar_open, |this| {
                this.child(sidebar::sidebar_open_button(self.state.clone()))
            })
            .child(
                v_flex()
                    .min_w_0()
                    .flex_1()
                    .child(div().font_semibold().child(text::text(self.title.clone())))
                    .child(
                        h_flex()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(text::text(self.counts.clone()))
                            .when(picked > 1, |this| {
                                this.child(
                                    div()
                                        .font_semibold()
                                        .text_color(cx.theme().primary)
                                        .child(text::text(format!(" · {picked} selected"))),
                                )
                            }),
                    ),
            )
            .child(text::labelled(
                Button::new("filter-unread")
                    .ghost()
                    .xsmall()
                    .selected(unread_only)
                    .label("Unread")
                    .tooltip("Show unread messages only")
                    .when(unread_only, |btn| {
                        btn.text_color(cx.theme().primary).font_semibold()
                    })
                    .on_click({
                        let state = self.state.clone();
                        move |_, _, cx| {
                            state.update(cx, |s, cx| s.toggle_unread_only(cx));
                        }
                    }),
                "Unread",
            ));

        let body = if self.rows.is_empty() {
            v_flex()
                .id("rows")
                .size_full()
                .p(px(6.0))
                .child(
                    div()
                        .p(px(24.0))
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(text::text(self.empty_label)),
                )
                .into_any_element()
        } else {
            let scroll_handle = self.scroll_handle.clone();

            v_virtual_list(
                cx.entity(),
                "rows",
                self.item_sizes.clone(),
                move |this, range, _, cx| this.render_range(range, cx),
            )
            .p(px(6.0))
            .track_scroll(&scroll_handle)
            .into_any_element()
        };

        v_flex()
            .id("message-list")
            .test_support()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(head)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    .vertical_scrollbar(&self.scroll_handle),
            )
    }
}
