//! Middle pane: virtualised list with one row per email (avatar, sender, date,
//! subject, preview, status marks, and mailbox/classification chips).

#[cfg(test)]
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use chrono::NaiveDate;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, Theme as KitTheme,
    VirtualListScrollHandle, h_flex, v_flex, v_virtual_list,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Render, Role, ScrollStrategy,
    SharedString, Size, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window, div, px, relative, size,
};
use posto_core::classify::Tray;
use posto_core::shortcuts::Action;

use crate::app::{AppState, ListFilter, tray_label};
use crate::format;
use crate::keymap;
use crate::selection::{Click, Selection};
use crate::state::{Folder, row_key};
use crate::theme::{ensure_contrast_on, list_sheet_surface, mix_hsla, reader_sheet_surface};
use crate::views::{
    CONTROL, RADIUS_MD, RADIUS_SM, SHEET_RADIUS, SHEET_TOGGLE_INSET, account_color, avatar_colors,
    categorical_color, sheet_border_color, sidebar, soft_chip_colors, text, tray_color,
};

/// Stepped-down subject ink for read rows, clamped to at least 4.5:1 WCAG AA
/// contrast against the normal, hover, and active row surfaces.
pub(crate) fn read_subject_color(theme: &KitTheme) -> Hsla {
    let bg = list_sheet_surface(theme);
    let hover = mix_hsla(theme.list_hover, f64::from(theme.list_hover.a), bg);
    let active = mix_hsla(theme.list_active, f64::from(theme.list_active.a), bg);

    ensure_contrast_on(
        mix_hsla(theme.foreground, 0.78, bg),
        &[bg, hover, active],
        4.5,
    )
}

/// Height of a chronological date section eyebrow in the virtualised list (px).
const DATE_HEADER_HEIGHT: f32 = 28.0;
/// Base height of a row with sender + subject only (px), excluding the vertical gutter.
const ROW_BASE_HEIGHT: f32 = 54.0;
/// Preview line height. Search keeps two lines for the excerpt.
const PREVIEW_LINE: f32 = 16.0;
/// Left inset shared by message text and its divider.
const TEXT_INSET: f32 = 12.0 + 28.0 + 10.0;
/// Additional height allocated when a row has any mailbox/account/tray/unsure chips (px).
const ROW_CHIPS_HEIGHT: f32 = 24.0;
/// Bottom gutter included inside every row wrapper so item heights are exact (px).
const ROW_GUTTER: f32 = 2.0;
/// Height of the trailing "Load more" item when `has_more` is true (px).
const LOAD_MORE_HEIGHT: f32 = 44.0;

/// One account or mailbox chip rendered on a message row.
struct PreparedChip {
    /// Display label painted inside the chip.
    label: SharedString,
    /// Stable seed passed to [`categorical_color`] (`account_id` for account chips, name for labels).
    color_seed: SharedString,
    /// True when this chip identifies the message's account (shows a leading color dot).
    is_account: bool,
}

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
    /// Stable seed for theme-harmonized [`avatar_colors`].
    avatar_seed: SharedString,
    /// Subject line text.
    subject: SharedString,
    /// Preview snippet (empty when none).
    preview: SharedString,
    /// Reserved preview height, excluding the gap above it.
    preview_height: f32,
    /// Formatted short date string.
    date_text: SharedString,
    /// Whether the email is unread.
    is_unread: bool,
    /// Whether the email is flagged.
    is_flagged: bool,
    /// Whether the email has attachments.
    has_attachment: bool,
    /// Account + mailbox label chips.
    chips: Vec<PreparedChip>,
    /// Effective classifier tray key (passed to [`tray_color`], preserved across renames).
    tray_key: Option<String>,
    /// Unapplied classifier tray display label, if shown.
    tray_label: Option<SharedString>,
    /// Whether to show the `Unsure` classifier chip.
    unsure_chip: bool,
    /// Total height supplied to `v_virtual_list` (including [`ROW_GUTTER`]).
    row_height: f32,
}

/// One virtualised item in [`MessageListView`]: either a chronological date
/// section eyebrow or a precomputed email row.
#[allow(clippy::large_enum_variant)]
enum PreparedItem {
    /// Chronological date section eyebrow (`TODAY`, `YESTERDAY`, `THIS WEEK`, `OLDER`).
    DateHeader {
        /// Stable element id key (`"Today"`, `"Yesterday"`, `"This week"`, `"Older"`).
        key: SharedString,
        /// Uppercase display label.
        label: SharedString,
        /// Number of contiguous rows in this bucket.
        count: usize,
    },
    /// Email row entry.
    Row(PreparedRow),
}

/// Virtualised message-list pane entity owned by [`crate::app::Shell`].
pub struct MessageListView {
    /// Central application state.
    state: Entity<AppState>,
    /// List navigation belongs to the shell while no other control has focus.
    shell_focus: FocusHandle,
    /// Scroll handle shared by `v_virtual_list` and its vertical scrollbar.
    scroll_handle: VirtualListScrollHandle,
    /// Focus handles for the three segmented filter controls (`All`, `Unread`, `Flagged`).
    filter_focus: [FocusHandle; 3],
    /// `(list_rev, local_date)` for which the cached items and sizes were built.
    cache_key: Option<(u64, NaiveDate)>,
    /// Precomputed `(account_id, mailbox_id) -> name` lookup map.
    mailbox_names: HashMap<(String, String), String>,
    /// Precomputed date headers and email rows in virtualised list order.
    items: Vec<PreparedItem>,
    /// Authoritative per-item sizes passed to `v_virtual_list`.
    item_sizes: Rc<Vec<Size<Pixels>>>,
    /// Header title for the current folder or search.
    title: SharedString,
    /// Header count line for the current folder or search.
    counts: Vec<SharedString>,
    /// Empty-state message when `items` is empty.
    empty_label: &'static str,
    /// Whether a trailing "Load more" item is appended after `items`.
    has_more: bool,
    /// Test-only counter of row elements constructed by [`Self::build_row`].
    #[cfg(test)]
    row_build_count: Cell<usize>,
    /// Subscription observing `state`.
    _sub: Subscription,
}

impl MessageListView {
    /// Creates a new [`MessageListView`] observing `state`.
    pub fn new(state: Entity<AppState>, shell_focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&state, |_, _, cx| cx.notify());

        Self {
            state,
            shell_focus,
            scroll_handle: VirtualListScrollHandle::new(),
            filter_focus: [cx.focus_handle(), cx.focus_handle(), cx.focus_handle()],
            cache_key: None,
            mailbox_names: HashMap::new(),
            items: Vec::new(),
            item_sizes: Rc::new(Vec::new()),
            title: SharedString::from("Posto"),
            counts: Vec::new(),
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

    /// Returns the index of the email row with `key` inside `self.items`,
    /// accounting for any preceding [`PreparedItem::DateHeader`] entries.
    fn item_index_for_key(&self, key: &str) -> Option<usize> {
        self.items
            .iter()
            .position(|item| matches!(item, PreparedItem::Row(r) if r.key.as_ref() == key))
    }

    /// Returns the exact virtual item index for row `key` inside `self.items`.
    #[cfg(test)]
    pub fn prepared_item_index(&self, key: &str) -> Option<usize> {
        self.item_index_for_key(key)
    }

    /// Rebuilds the cached mailbox name map, header strings, prepared items, and
    /// `item_sizes` from `AppState`.
    fn rebuild_cache(&mut self, list_rev: u64, today: NaiveDate, cx: &App) {
        let s = self.state.read(cx);
        let now = chrono::Utc::now();
        let current = &s.selected_mailbox;
        let searching = !s.search_query.trim().is_empty();
        let account_scope = s.account_scope.as_deref();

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
            Some(Folder::Merged { key }) => s.mailbox_groups().iter().find(|g| g.key == *key),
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
        // Rows spanning multiple accounts show quiet attribution only when unscoped.
        let tag_accounts = account_names.len() > 1
            && account_scope.is_none()
            && (group.is_some()
                || searching
                || *current == Some(Folder::Triage)
                || *current == Some(Folder::Unsure));
        // Sent and drafts are about who the mail went to.
        let folder_role = mailbox
            .and_then(|m| m.role.as_deref())
            .or(group.as_ref().and_then(|g| g.role.as_deref()));
        let show_recipient = matches!(folder_role, Some("sent" | "drafts"));

        let mailbox_counts = |total: i64, unread: i64| {
            let noun = if total == 1 { "message" } else { "messages" };

            vec![
                format!("{total} {noun}").into(),
                format!("{unread} unread").into(),
            ]
        };
        let (title, counts) = if searching {
            let n = s.emails.len();
            let noun = if n == 1 { "result" } else { "results" };
            let subtitle = match account_scope {
                Some(acc_id) => {
                    let acc_name = account_names.get(acc_id).copied().unwrap_or(acc_id);
                    format!("{n} {noun} in {acc_name}")
                }
                None => format!("{n} {noun}"),
            };
            ("Search".to_string(), vec![subtitle.into()])
        } else {
            match current {
                Some(Folder::Triage) => (
                    "Triage".to_string(),
                    vec![format!("{} to deal with", s.triage_count_for_scope()).into()],
                ),
                Some(Folder::Unsure) => {
                    let n = s.unsure_count_for_scope();
                    let noun = if n == 1 { "message" } else { "messages" };

                    (
                        "Unsure".to_string(),
                        vec![format!("{n} {noun} to review").into()],
                    )
                }
                Some(Folder::Merged { key }) => match &group {
                    Some(g) => match account_scope {
                        None => {
                            let title = if key == "role:inbox" {
                                "All inboxes".to_string()
                            } else {
                                g.name.clone()
                            };
                            (title, mailbox_counts(g.total, g.unread))
                        }
                        Some(acc_id) => {
                            let (total, unread) = g
                                .members
                                .iter()
                                .filter(|(acc, _)| acc == acc_id)
                                .filter_map(|(acc, id)| {
                                    s.mailboxes
                                        .iter()
                                        .find(|m| m.account_id == *acc && m.id == *id)
                                })
                                .fold((0i64, 0i64), |(tot, unr), m| {
                                    (tot + m.total, unr + m.unread)
                                });
                            (g.name.clone(), mailbox_counts(total, unread))
                        }
                    },
                    None => ("Posto".to_string(), Vec::new()),
                },
                Some(Folder::Mailbox { .. }) => match mailbox {
                    Some(m) => (m.name.clone(), mailbox_counts(m.total, m.unread)),
                    None => ("Posto".to_string(), Vec::new()),
                },
                None => ("Posto".to_string(), Vec::new()),
            }
        };

        self.title = SharedString::from(title);
        self.counts = counts;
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

        let prepare_row = |e: &posto_core::store::EmailSummary| -> PreparedRow {
            let key = row_key(e);
            let people = if show_recipient { &e.to } else { &e.from };
            let person = people.first();
            let name = person.map(format::who).unwrap_or("(unknown)");
            let seed = person.map_or(name, |a| a.email.as_str());
            let account_chip = tag_accounts
                .then(|| account_names.get(e.account_id.as_str()).copied())
                .flatten()
                .map(|acc_name| PreparedChip {
                    label: SharedString::from(acc_name),
                    color_seed: SharedString::from(e.account_id.clone()),
                    is_account: true,
                });
            let chips: Vec<PreparedChip> = account_chip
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

                    Some(PreparedChip {
                        label: SharedString::from(m_name),
                        color_seed: SharedString::from(m_name),
                        is_account: false,
                    })
                }))
                .collect();
            // The tray's mailbox name, unless a mailbox chip or the open folder says it.
            let (tray_key, tray_label_opt, unsure_chip) = match s.classified.get(&key) {
                Some((tray, unsure)) => {
                    let tray_name = Tray::parse_in(&s.backend.cfg.classify, tray)
                        .ok()
                        .map(|t| tray_label(&s.backend.cfg, &t));
                    let shown = tray_name
                        .filter(|n| {
                            !chips
                                .iter()
                                .any(|c| !c.is_account && c.label.as_ref().eq_ignore_ascii_case(n))
                                && mailbox.is_none_or(|m| !m.name.eq_ignore_ascii_case(n))
                                && group.as_ref().is_none_or(|g| {
                                    // Grouping trims and lower-cases names; so does this.
                                    g.key != format!("name:{}", n.trim().to_lowercase())
                                        && !g.name.eq_ignore_ascii_case(n)
                                })
                        })
                        .map(SharedString::from);
                    let effective_key = shown.as_ref().map(|_| tray.clone());

                    (effective_key, shown, *unsure)
                }
                None => (None, None, false),
            };
            let preview_height = if e.preview.is_empty() {
                0.0
            } else if searching {
                2.0 * PREVIEW_LINE
            } else {
                PREVIEW_LINE
            };
            let has_chips = !chips.is_empty() || tray_label_opt.is_some() || unsure_chip;
            let row_height = ROW_BASE_HEIGHT
                + if preview_height > 0.0 {
                    preview_height + 2.0
                } else {
                    0.0
                }
                + if has_chips { ROW_CHIPS_HEIGHT } else { 0.0 }
                + ROW_GUTTER;
            let group_name = SharedString::from(format!("row-hover-{key}"));
            let date_text = SharedString::from(format::short_date(&e.received_at, now));
            let initials = SharedString::from(format::initials(name));

            PreparedRow {
                key: SharedString::from(key),
                group_name,
                name: SharedString::from(name),
                initials,
                avatar_seed: SharedString::from(seed),
                subject: SharedString::from(e.subject.clone()),
                preview: SharedString::from(e.preview.clone()),
                preview_height,
                date_text,
                is_unread: e.is_unread(),
                is_flagged: e.is_flagged(),
                has_attachment: e.has_attachment,
                chips,
                tray_key,
                tray_label: tray_label_opt,
                unsure_chip,
                row_height,
            }
        };

        // Search is always newest-first even when `selected_mailbox == Some(Folder::Triage)`,
        // so only non-search Triage (oldest-first) omits chronological date headers.
        let show_date_headers = searching || *current != Some(Folder::Triage);
        let extra_headers = if show_date_headers { 4 } else { 0 };
        let mut items = Vec::with_capacity(s.emails.len() + extra_headers);
        let mut sizes =
            Vec::with_capacity(s.emails.len() + extra_headers + usize::from(self.has_more));

        if show_date_headers {
            let mut seen_buckets: HashMap<format::DateBucket, usize> = HashMap::new();
            let mut idx = 0;

            while idx < s.emails.len() {
                let bucket = format::date_bucket(&s.emails[idx].received_at, now);
                let start = idx;

                while idx < s.emails.len()
                    && format::date_bucket(&s.emails[idx].received_at, now) == bucket
                {
                    idx += 1;
                }

                let count = idx - start;
                let occ = seen_buckets.entry(bucket).or_insert(0);
                let header_key = if *occ == 0 {
                    SharedString::from(bucket.label())
                } else {
                    SharedString::from(format!("{}-{}", bucket.label(), *occ))
                };
                *occ += 1;

                sizes.push(size(px(0.0), px(DATE_HEADER_HEIGHT)));
                items.push(PreparedItem::DateHeader {
                    key: header_key,
                    label: SharedString::from(bucket.label().to_uppercase()),
                    count,
                });

                for e in &s.emails[start..idx] {
                    let row = prepare_row(e);
                    sizes.push(size(px(0.0), px(row.row_height)));
                    items.push(PreparedItem::Row(row));
                }
            }
        } else {
            for e in &s.emails {
                let row = prepare_row(e);
                sizes.push(size(px(0.0), px(row.row_height)));
                items.push(PreparedItem::Row(row));
            }
        }

        if self.has_more {
            sizes.push(size(px(0.0), px(LOAD_MORE_HEIGHT)));
        }

        self.items = items;
        self.item_sizes = Rc::new(sizes);
        self.cache_key = Some((list_rev, today));
    }

    /// Renders only the visible index `range` requested by `v_virtual_list`.
    fn render_range(
        &mut self,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let keyboard_focus =
            self.shell_focus.is_focused(window) && window.last_input_was_keyboard();
        let (selection, enabled_account_ids) = {
            let s = self.state.read(cx);
            let enabled: Vec<String> = s
                .backend
                .cfg
                .accounts_enabled()
                .map(|a| a.id.clone())
                .collect();

            (s.selection.clone(), enabled)
        };
        let enabled_refs: Vec<&str> = enabled_account_ids.iter().map(String::as_str).collect();

        range
            .filter_map(|ix| match self.items.get(ix) {
                Some(PreparedItem::DateHeader { key, label, count }) => {
                    Some(self.build_date_header(key, label, *count, cx))
                }
                Some(PreparedItem::Row(row)) => {
                    Some(self.build_row(row, &selection, keyboard_focus, &enabled_refs, cx))
                }
                None if self.has_more && ix == self.items.len() => Some(self.build_load_more(cx)),
                None => None,
            })
            .collect()
    }

    /// Builds one chronological date section eyebrow row (`TODAY`, `YESTERDAY`, …).
    fn build_date_header(
        &self,
        key: &SharedString,
        label: &SharedString,
        count: usize,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let header = mix_hsla(theme.foreground, 0.035, list_sheet_surface(theme));
        let ink = ensure_contrast_on(theme.muted_foreground, &[header], 6.0);

        h_flex()
            .id((ElementId::from("date-header"), key.clone()))
            .test_support()
            .w_full()
            .h(px(DATE_HEADER_HEIGHT))
            .px(px(12.0))
            .bg(header)
            .items_center()
            .justify_between()
            .overflow_hidden()
            .child(
                div()
                    .text_size(px(11.0))
                    .font_semibold()
                    .text_color(ink)
                    .child(text::text(label.clone())),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .font_features(text::tabular_nums())
                    .text_color(ink)
                    .child(text::text(count.to_string())),
            )
            .into_any_element()
    }

    /// Builds one email row element inside its fixed-height gutter wrapper.
    fn build_row(
        &self,
        row: &PreparedRow,
        selection: &Selection,
        keyboard_focus: bool,
        enabled_account_ids: &[&str],
        cx: &App,
    ) -> AnyElement {
        #[cfg(test)]
        self.row_build_count.set(self.row_build_count.get() + 1);

        let theme = cx.theme();
        let key = row.key.as_ref();
        let is_selected = selection.is_selected(key);
        let is_focused = selection.focus.as_deref() == Some(key);

        let key_shared = row.key.clone();
        let group_name = row.group_name.clone();
        let row_id = row.key.clone();
        let menu_id = row.key.clone();
        let read_id = row.key.clone();
        let flag_id = row.key.clone();
        let archive_id = row.key.clone();
        let delete_id = row.key.clone();
        let state = self.state.clone();

        // Solid opaque surface matching the row's active or hover surface so
        // the floating quick-actions pill never lets preview text bleed through.
        let sheet = list_sheet_surface(theme);
        let active_surface = mix_hsla(theme.list_active, f64::from(theme.list_active.a), sheet);
        let active_surface = if active_surface == sheet {
            mix_hsla(theme.primary, 0.14, sheet)
        } else {
            active_surface
        };
        let hover_surface = mix_hsla(theme.list_hover, f64::from(theme.list_hover.a), sheet);
        let unread_surface = mix_hsla(theme.primary, 0.04, sheet);
        let row_surface = if is_focused && is_selected {
            active_surface
        } else if is_selected {
            mix_hsla(active_surface, 0.45, sheet)
        } else if row.is_unread {
            unread_surface
        } else {
            sheet
        };
        let quick_pill_bg = if is_selected {
            row_surface
        } else {
            hover_surface
        };
        let surfaces = [row_surface, quick_pill_bg];
        let metadata = ensure_contrast_on(theme.muted_foreground, &surfaces, 6.0);
        let primary = ensure_contrast_on(theme.foreground, &surfaces, 7.0);
        let subject_color = if row.is_unread {
            primary
        } else {
            read_subject_color(theme)
        };
        let divider_color = mix_hsla(theme.border, 0.45, sheet);
        let avatar = avatar_colors(row.avatar_seed.as_ref(), row_surface, theme);
        let read_icon = if row.is_unread {
            IconName::MailOpen
        } else {
            IconName::Mail
        };
        let read_tip = if row.is_unread {
            "Mark read"
        } else {
            "Mark unread"
        };
        let flag_tip = if row.is_flagged { "Unflag" } else { "Flag" };
        let delete_hover_style = ButtonCustomVariant::new(cx)
            .color(theme.transparent)
            .foreground(theme.muted_foreground)
            .hover(theme.danger.opacity(0.14))
            .active(theme.danger.opacity(0.22));
        let danger_color = theme.danger;

        let top_line = h_flex()
            .relative()
            .items_center()
            .text_size(px(14.0))
            .line_height(px(20.0))
            .gap(px(6.0))
            .child(
                div()
                    .id((ElementId::from("row-sender"), key_shared.clone()))
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(primary)
                    .when(row.is_unread, |this| this.font_semibold())
                    .when(!row.is_unread, |this| this.font_medium())
                    .child(text::text(row.name.clone())),
            )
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
                                .text_color(theme.warning),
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
                                .text_color(theme.muted_foreground),
                        ),
                )
            })
            .child(
                div()
                    .flex_none()
                    .min_w(px(42.0))
                    .text_right()
                    .text_size(px(12.0))
                    .font_features(text::tabular_nums())
                    .text_color(metadata)
                    .group_hover(group_name.clone(), |style| style.invisible())
                    .child(text::text(row.date_text.clone())),
            )
            .child(
                h_flex()
                    .absolute()
                    .right_0()
                    .top(px(-3.0))
                    .items_center()
                    .gap(px(1.0))
                    .px(px(2.0))
                    .py(px(1.0))
                    .rounded(px(RADIUS_SM))
                    .bg(quick_pill_bg)
                    .border_1()
                    .border_color(theme.border)
                    .shadow_sm()
                    .invisible()
                    .group_hover(group_name.clone(), |style| style.visible())
                    .child(
                        Button::new((ElementId::from("row-toggle-read"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .size(px(22.0))
                            .icon(Icon::new(read_icon).size(px(14.0)))
                            .accessibility_label(read_tip)
                            .tooltip(read_tip)
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.quick_action(read_id.as_ref(), Action::ToggleRead, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new((ElementId::from("row-toggle-flag"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .size(px(22.0))
                            .icon(
                                Icon::new(IconName::Flag)
                                    .size(px(14.0))
                                    .when(row.is_flagged, |ic| ic.text_color(theme.warning)),
                            )
                            .accessibility_label(flag_tip)
                            .tooltip(flag_tip)
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.quick_action(flag_id.as_ref(), Action::ToggleFlag, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new((ElementId::from("row-archive"), key_shared.clone()))
                            .ghost()
                            .xsmall()
                            .size(px(22.0))
                            .icon(Icon::new(IconName::Archive).size(px(14.0)))
                            .accessibility_label("Archive")
                            .tooltip("Archive")
                            .on_click({
                                let state = state.clone();
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    state.update(cx, |s, cx| {
                                        s.quick_action(archive_id.as_ref(), Action::Archive, cx);
                                    });
                                }
                            }),
                    )
                    .child({
                        let delete_group = SharedString::from(format!("row-delete-hover-{key}"));

                        div().group(delete_group.clone()).child(
                            Button::new((ElementId::from("row-delete"), key_shared.clone()))
                                .custom(delete_hover_style)
                                .xsmall()
                                .size(px(22.0))
                                .px(px(0.0))
                                .accessibility_label("Delete")
                                .tooltip("Delete")
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .group_hover(delete_group, move |style| {
                                            style.text_color(danger_color)
                                        })
                                        .child(Icon::new(IconName::Trash).size(px(14.0))),
                                )
                                .on_click({
                                    let state = state.clone();
                                    move |_, _, cx| {
                                        cx.stop_propagation();
                                        state.update(cx, |s, cx| {
                                            s.quick_action(delete_id.as_ref(), Action::Delete, cx);
                                        });
                                    }
                                }),
                        )
                    }),
            );

        let has_chips = !row.chips.is_empty() || row.tray_label.is_some() || row.unsure_chip;
        let row_el = h_flex()
            .id((ElementId::from("row"), key_shared.clone()))
            .test_support()
            .role(Role::ListItem)
            .aria_selected(is_selected)
            .relative()
            .flex_1()
            .min_h_0()
            .mb(px(1.0))
            .group(group_name.clone())
            .w_full()
            .items_start()
            .gap(px(10.0))
            .py(px(8.0))
            .pl(px(12.0))
            .pr(px(10.0))
            .rounded(px(RADIUS_MD))
            .cursor_pointer()
            .when(is_selected, |this| this.bg(row_surface))
            .when(!is_selected, |this| {
                this.when(row.is_unread, |t| t.bg(unread_surface))
                    .hover(|style| style.bg(hover_surface))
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
                    .relative()
                    .flex_none()
                    .mt(px(2.0))
                    .size(px(28.0))
                    .child(
                        div()
                            .id((ElementId::from("row-avatar"), key_shared.clone()))
                            .test_support()
                            .size(px(28.0))
                            .rounded_full()
                            .bg(avatar.bg)
                            .when(
                                is_focused
                                    && (keyboard_focus || !is_selected || selection.len() > 1),
                                |this| this.border_2().border_color(theme.ring),
                            )
                            .text_color(avatar.fg)
                            .text_size(px(11.0))
                            .font_semibold()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(text::text(row.initials.clone())),
                    )
                    .when(row.is_unread, |this| {
                        this.child(
                            div()
                                .id((ElementId::from("row-unread"), key_shared.clone()))
                                .test_support()
                                .aria_label("Unread")
                                .tooltip(|window, cx| Tooltip::new("Unread").build(window, cx))
                                .absolute()
                                .top(px(-1.0))
                                .left(px(-2.0))
                                .size(px(8.0))
                                .rounded_full()
                                .bg(theme.primary)
                                .border_2()
                                .border_color(row_surface)
                                .when(!is_selected, |dot| {
                                    dot.group_hover(group_name.clone(), move |s| {
                                        s.border_color(hover_surface)
                                    })
                                }),
                        )
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(top_line)
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(16.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(subject_color)
                            .when(row.is_unread, |this| this.font_medium())
                            .child(text::text(row.subject.clone())),
                    )
                    .when(row.preview_height > 0.0, |this| {
                        this.child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(PREVIEW_LINE))
                                .text_color(metadata)
                                .overflow_hidden()
                                .max_h(px(row.preview_height))
                                .when(row.preview_height == PREVIEW_LINE, |this| {
                                    this.whitespace_nowrap().text_ellipsis()
                                })
                                .child(text::text(row.preview.clone())),
                        )
                    })
                    .when(has_chips, |this| {
                        this.child(
                            h_flex()
                                .overflow_hidden()
                                .h(px(20.0))
                                .line_height(px(16.0))
                                .items_center()
                                .gap(px(6.0))
                                .mt(px(2.0))
                                .children(row.chips.iter().map(|chip| {
                                    if chip.is_account {
                                        let accent = account_color(
                                            chip.color_seed.as_ref(),
                                            enabled_account_ids,
                                            theme,
                                        );
                                        let chip_colors = soft_chip_colors(accent, row_surface);

                                        h_flex()
                                            .flex_none()
                                            .items_center()
                                            .gap(px(4.0))
                                            .whitespace_nowrap()
                                            .text_size(px(12.0))
                                            .font_medium()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(chip_colors.bg)
                                            .text_color(chip_colors.fg)
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .size(px(5.0))
                                                    .rounded_full()
                                                    .bg(accent),
                                            )
                                            .child(text::text(chip.label.clone()))
                                    } else {
                                        let accent =
                                            categorical_color(chip.color_seed.as_ref(), theme);
                                        let chip_colors = soft_chip_colors(accent, row_surface);

                                        h_flex()
                                            .flex_none()
                                            .items_center()
                                            .gap(px(4.0))
                                            .whitespace_nowrap()
                                            .text_size(px(12.0))
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(chip_colors.bg)
                                            .text_color(chip_colors.fg)
                                            .child(text::text(chip.label.clone()))
                                    }
                                }))
                                .when_some(row.tray_label.clone(), |this, tray_name| {
                                    let accent = row.tray_key.as_deref().map_or_else(
                                        || theme.muted_foreground,
                                        |k| tray_color(k, theme),
                                    );
                                    let chip_colors = soft_chip_colors(accent, row_surface);

                                    this.child(
                                        div()
                                            .id((ElementId::from("row-tray"), key_shared.clone()))
                                            .aria_description("Classified as")
                                            .tooltip(|window, cx| {
                                                Tooltip::new("Classified as").build(window, cx)
                                            })
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_size(px(12.0))
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(chip_colors.bg)
                                            .text_color(chip_colors.fg)
                                            .child(text::text(tray_name)),
                                    )
                                })
                                .when(row.unsure_chip, |this| {
                                    let chip_colors =
                                        soft_chip_colors(tray_color("unsure", theme), row_surface);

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
                                            .text_size(px(12.0))
                                            .font_medium()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(5.0))
                                            .bg(chip_colors.bg)
                                            .text_color(chip_colors.fg)
                                            .child(text::text("Unsure")),
                                    )
                                }),
                        )
                    }),
            );

        v_flex()
            .w_full()
            .h(px(row.row_height))
            .overflow_hidden()
            .child(row_el)
            .child(
                div()
                    .id((ElementId::from("row-divider"), key_shared.clone()))
                    .test_support()
                    .flex_none()
                    .ml(px(TEXT_INSET))
                    .mr(px(10.0))
                    .h(px(1.0))
                    .bg(divider_color),
            )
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
        let (
            list_rev,
            sidebar_open,
            enabled_account_count,
            list_filter,
            loading,
            is_triage_empty,
            empty_hints,
        ) = {
            let s = self.state.read(cx);
            let searching = !s.search_query.trim().is_empty();
            let is_triage = s.selected_mailbox == Some(Folder::Triage) && !searching;
            let mut hints = Vec::new();
            if let Some(chord) = s.keymap.chord_for(Action::Compose) {
                hints.push((keymap::chord_text(&chord), "Compose"));
            }
            if let Some(chord) = s.keymap.chord_for(Action::Sync) {
                hints.push((keymap::chord_text(&chord), "Sync"));
            }

            (
                s.list_rev,
                s.sidebar_open,
                s.backend.cfg.accounts_enabled().count(),
                s.list_filter,
                s.list_loading && s.emails.is_empty(),
                is_triage,
                hints,
            )
        };
        let has_scope_bar = enabled_account_count > 1;
        let show_local_toggle = !sidebar_open && !has_scope_bar;

        if self.cache_key != Some((list_rev, today)) {
            self.rebuild_cache(list_rev, today, cx);
        }

        let scroll_request = self.state.update(cx, |s, _| s.scroll_request.take());

        if let Some(target_key) = scroll_request
            && let Some(ix) = self.item_index_for_key(&target_key)
        {
            self.scroll_handle
                .scroll_to_item(ix, ScrollStrategy::Nearest);
        }

        let theme = cx.theme();
        let sheet = list_sheet_surface(theme);
        let soft_divider = mix_hsla(theme.border, 0.55, sheet);
        let track_bg = theme.sidebar;
        let active_border = sheet_border_color(theme);

        let head = h_flex()
            .id("list-head")
            .test_support()
            .flex_none()
            .h(px(64.0))
            .items_start()
            .pr(px(12.0))
            .pl(px(if show_local_toggle {
                SHEET_TOGGLE_INSET
            } else {
                12.0
            }))
            .gap(px(8.0))
            .when(show_local_toggle, |this| {
                this.child(
                    div()
                        .mt(px(SHEET_TOGGLE_INSET))
                        .child(sidebar::sidebar_toggle(self.state.clone(), cx)),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .py(px(12.0))
                    .gap(px(4.0))
                    .child(
                        div()
                            .id("list-title")
                            .test_support()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(16.0))
                            .line_height(px(20.0))
                            .font_semibold()
                            .text_color(theme.foreground)
                            .tooltip({
                                let title = self.title.clone();
                                move |window, cx| Tooltip::new(title.clone()).build(window, cx)
                            })
                            .child(text::text(self.title.clone())),
                    )
                    .when(!loading, |this| {
                        this.child(
                            h_flex()
                                .id("list-counts")
                                .test_support()
                                .h(px(16.0))
                                .gap(px(12.0))
                                .line_height(px(16.0))
                                .text_size(px(12.0))
                                .font_features(text::tabular_nums())
                                .text_color(ensure_contrast_on(
                                    theme.muted_foreground,
                                    &[sheet],
                                    6.0,
                                ))
                                .children(self.counts.iter().cloned().map(|count| {
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(text::text(count))
                                })),
                        )
                    }),
            );

        let filter_segment = |id: &'static str,
                              label: &'static str,
                              target: ListFilter,
                              focus_handle: FocusHandle| {
            let is_active = list_filter == target;
            let state = self.state.clone();
            let active_bg = reader_sheet_surface(theme);
            let fg = theme.foreground;
            let muted_fg = theme.muted_foreground;
            let transparent = theme.transparent;
            let ring = theme.ring;

            h_flex()
                .id(id)
                .test_support()
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(is_active)
                .track_focus(&focus_handle.tab_index(0).tab_stop(true))
                .flex_1()
                .min_w_0()
                .h(px(CONTROL))
                .px(px(6.0))
                .items_center()
                .justify_center()
                .rounded(px(RADIUS_SM))
                .text_size(px(12.0))
                .cursor_pointer()
                .when(is_active, |seg| {
                    seg.bg(active_bg)
                        .font_semibold()
                        .border_1()
                        .border_color(active_border)
                        .text_color(fg)
                })
                .when(!is_active, |seg| {
                    seg.bg(transparent)
                        .border_1()
                        .border_color(transparent)
                        .text_color(muted_fg)
                        .hover(|s| s.bg(theme.list_hover))
                })
                .focus_visible(move |s| s.border_color(ring))
                .on_any_mouse_down(|event, window, _| {
                    if event.button == MouseButton::Left {
                        window.prevent_default();
                    }
                })
                .on_click(move |_, _, cx| {
                    state.update(cx, |s, cx| s.set_list_filter(target, cx));
                })
                .child(text::text(label))
        };

        let filter_bar = div()
            .flex_none()
            .px(px(12.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(soft_divider)
            .child(
                h_flex()
                    .id("filter-bar")
                    .test_support()
                    .w_full()
                    .bg(track_bg)
                    .rounded(px(RADIUS_MD))
                    .p(px(2.0))
                    .gap(px(2.0))
                    .child(filter_segment(
                        "filter-all",
                        "All",
                        ListFilter::All,
                        self.filter_focus[0].clone(),
                    ))
                    .child(filter_segment(
                        "filter-unread",
                        "Unread",
                        ListFilter::Unread,
                        self.filter_focus[1].clone(),
                    ))
                    .child(filter_segment(
                        "filter-flagged",
                        "Flagged",
                        ListFilter::Flagged,
                        self.filter_focus[2].clone(),
                    )),
            );

        let body = if loading {
            v_flex()
                .id("list-loading")
                .test_support()
                .aria_label("Loading messages")
                .p(px(6.0))
                .children((0..4).map(|_| {
                    h_flex()
                        .h(px(ROW_BASE_HEIGHT + PREVIEW_LINE + 2.0 + ROW_GUTTER))
                        .items_start()
                        .gap(px(10.0))
                        .px(px(12.0))
                        .pt(px(10.0))
                        .child(Skeleton::new().size(px(28.0)).rounded_full())
                        .child(
                            v_flex()
                                .flex_1()
                                .gap(px(8.0))
                                .child(Skeleton::new().w(relative(0.55)).h(px(12.0)))
                                .child(Skeleton::new().secondary().w_full().h(px(10.0)))
                                .child(Skeleton::new().secondary().w(relative(0.8)).h(px(10.0))),
                        )
                }))
                .into_any_element()
        } else if self.items.is_empty() {
            let theme = cx.theme();
            let (empty_icon, icon_color) = if is_triage_empty {
                (IconName::CircleCheck, theme.success)
            } else {
                (IconName::Inbox, theme.muted_foreground)
            };

            v_flex()
                .id("rows")
                .size_full()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .gap(px(12.0))
                .child(Icon::new(empty_icon).size(px(32.0)).text_color(icon_color))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(text::text(self.empty_label)),
                )
                .when(!empty_hints.is_empty(), |this| {
                    this.child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(12.0))
                            .mt(px(4.0))
                            .children(empty_hints.into_iter().map(|(chord, label)| {
                                h_flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(12.0))
                                    .text_color(theme.muted_foreground)
                                    .child(text::keycap(chord, cx))
                                    .child(text::text(label))
                            })),
                    )
                })
                .into_any_element()
        } else {
            let scroll_handle = self.scroll_handle.clone();

            v_virtual_list(
                cx.entity(),
                "rows",
                self.item_sizes.clone(),
                move |this, range, window, cx| this.render_range(range, window, cx),
            )
            .p(px(6.0))
            .track_scroll(&scroll_handle)
            .into_any_element()
        };

        v_flex()
            .id("message-list-sheet")
            .test_support()
            .size_full()
            .overflow_hidden()
            .rounded(px(SHEET_RADIUS))
            .bg(sheet)
            .border_1()
            .border_color(sheet_border_color(cx.theme()))
            .text_color(cx.theme().foreground)
            .child(head)
            .child(filter_bar)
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui_kit::{TestAppContext, WindowAppearance};
    use posto_core::theme::Theme;

    use super::*;
    use crate::theme::{apply, contrast_ratio};

    #[gpui_kit::test]
    fn read_subject_color_meets_wcag_aa_on_light_and_dark_surfaces(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let full_light = Theme {
            mode: "light".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#e6e9ef".to_string()),
                ("background".to_string(), "#eff1f5".to_string()),
                ("lighter_background".to_string(), "#ffffff".to_string()),
                ("foreground".to_string(), "#4c4f69".to_string()),
                ("muted".to_string(), "#7c7f93".to_string()),
                ("accent".to_string(), "#fe640b".to_string()),
                ("red".to_string(), "#d20f39".to_string()),
                ("green".to_string(), "#40a02b".to_string()),
                ("blue".to_string(), "#1e66f5".to_string()),
                ("yellow".to_string(), "#df8e1d".to_string()),
                ("magenta".to_string(), "#8839ef".to_string()),
                ("cyan".to_string(), "#04a5e5".to_string()),
            ]),
        };

        let low_contrast = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("background".to_string(), "#222222".to_string()),
                ("dark_background".to_string(), "#222222".to_string()),
                ("lighter_background".to_string(), "#222222".to_string()),
                ("foreground".to_string(), "#606060".to_string()),
            ]),
        };
        for (label, theme_opt, appearance) in [
            ("flat dark", Some(&low_contrast), WindowAppearance::Dark),
            (
                "omarchy full_light",
                Some(&full_light),
                WindowAppearance::Light,
            ),
            ("kit light", None, WindowAppearance::Light),
            ("kit dark", None, WindowAppearance::Dark),
        ] {
            cx.update(|cx| {
                apply(theme_opt, appearance, cx);
                let theme = cx.theme();
                let fg = read_subject_color(theme);
                let bg = list_sheet_surface(theme);
                let reader = reader_sheet_surface(theme);
                assert_ne!(bg, theme.sidebar, "{label}: tray and list");
                assert_ne!(reader, bg, "{label}: list and reader");
                let hover = mix_hsla(theme.list_hover, f64::from(theme.list_hover.a), bg);
                let active = mix_hsla(theme.list_active, f64::from(theme.list_active.a), bg);

                for (surface_name, surface) in
                    [("background", bg), ("list_hover", hover), ("list_active", active)]
                {
                    let ratio = contrast_ratio(fg, surface);
                    assert!(
                        ratio >= 4.5,
                        "{label}: read_subject_color contrast on {surface_name} is {ratio:.2} (< 4.5)"
                    );
                }
            });
        }
    }
}
