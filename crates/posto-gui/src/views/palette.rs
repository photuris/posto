//! Keyboard-first Command Palette modal overlay (`Ctrl+K`).

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable as _, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, div, px,
};
use posto_core::config::Config;
use posto_core::shortcuts::{Action, Keymap};
use posto_core::store::{Mailbox, MailboxGroup, mailbox_groups};

use crate::app::{AppState, enabled_ids};
use crate::keymap;
use crate::state::Folder;
use crate::views::input::{Ownership, observe_value};
use crate::views::pickers::{PickerConfirm, PickerDown, PickerUp};
use crate::views::{PALETTE_WIDTH, RADIUS_LG, RADIUS_SM, categorical_color, role_color, text};

/// What selecting a [`PaletteItem`] performs.
#[derive(Clone, Debug, PartialEq)]
pub enum PaletteAction {
    /// Runs a core shortcut [`Action`] through [`AppState::dispatch`].
    Core(Action),
    /// Toggles the unread-only message list filter.
    ToggleUnread,
    /// Toggles the flagged-only message list filter.
    ToggleFlagged,
    /// Toggles serif reader mode.
    ToggleReaderMode,
    /// Opens Settings in the main pane.
    OpenSettings,
    /// Navigates to `Folder`.
    GoTo(Folder),
}

/// One searchable command or folder entry in the Command Palette.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteItem {
    /// Stable unique element key for this row.
    pub key: String,
    /// Visible row label.
    pub label: String,
    /// Optional right-aligned shortcut chord hint.
    pub chord: Option<String>,
    /// Action executed when this row is picked.
    pub action: PaletteAction,
}

/// Builds and filters the Command Palette entries for the given application
/// state snapshot.
///
/// `show_unsure` is computed by the caller as `classifying || unsure_count > 0`
/// to match [`crate::views::sidebar::SidebarView`].
pub fn palette_items(
    query: &str,
    keymap: &Keymap,
    cfg: &Config,
    mailboxes: &[Mailbox],
    has_selection: bool,
    show_unsure: bool,
) -> Vec<PaletteItem> {
    let enabled = enabled_ids(cfg);
    let groups = if enabled.len() > 1 {
        mailbox_groups(mailboxes, &enabled)
    } else {
        Vec::new()
    };

    palette_items_with_groups(
        query,
        keymap,
        cfg,
        mailboxes,
        &groups,
        has_selection,
        show_unsure,
    )
}

/// Builds and filters the Command Palette entries using precomputed `groups`.
fn palette_items_with_groups(
    query: &str,
    keymap: &Keymap,
    cfg: &Config,
    mailboxes: &[Mailbox],
    groups: &[MailboxGroup],
    has_selection: bool,
    show_unsure: bool,
) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    let core_item = |key: &str, label: &str, action: Action| PaletteItem {
        key: key.to_string(),
        label: label.to_string(),
        chord: keymap.chord_for(action).map(|c| keymap::chord_text(&c)),
        action: PaletteAction::Core(action),
    };

    // Always-available actions.
    items.push(core_item("act:compose", "Compose", Action::Compose));
    items.push(core_item("act:search", "Search", Action::Search));
    items.push(core_item("act:sync", "Sync", Action::Sync));
    items.push(PaletteItem {
        key: "act:toggle-unread".into(),
        label: "Toggle unread filter".into(),
        chord: None,
        action: PaletteAction::ToggleUnread,
    });
    items.push(PaletteItem {
        key: "act:toggle-reader-mode".into(),
        label: "Toggle reader mode".into(),
        chord: None,
        action: PaletteAction::ToggleReaderMode,
    });
    items.push(core_item(
        "act:toggle-sidebar",
        "Toggle sidebar",
        Action::ToggleSidebar,
    ));
    items.push(PaletteItem {
        key: "act:open-settings".into(),
        label: "Open Settings".into(),
        chord: None,
        action: PaletteAction::OpenSettings,
    });

    // Selection-dependent actions.
    if has_selection {
        items.push(core_item("act:reply", "Reply", Action::Reply));
        items.push(core_item("act:reply-all", "Reply all", Action::ReplyAll));
        items.push(core_item("act:archive", "Archive", Action::Archive));
        items.push(core_item("act:delete", "Delete", Action::Delete));
        items.push(core_item("act:junk", "Junk", Action::Junk));
        items.push(core_item("act:move", "Move…", Action::Move));
        items.push(core_item("act:label", "Labels…", Action::Label));
        items.push(core_item("act:classify", "Classify as…", Action::Classify));
        items.push(core_item(
            "act:toggle-read",
            "Toggle read",
            Action::ToggleRead,
        ));
        items.push(core_item(
            "act:toggle-flag",
            "Toggle flag",
            Action::ToggleFlag,
        ));
    }

    items.push(PaletteItem {
        key: "act:toggle-flagged".into(),
        label: "Toggle flagged filter".into(),
        chord: None,
        action: PaletteAction::ToggleFlagged,
    });

    // Folder destinations, matching SidebarView cardinality rules.
    items.push(PaletteItem {
        key: "goto:triage".into(),
        label: "Go to: Triage".into(),
        chord: None,
        action: PaletteAction::GoTo(Folder::Triage),
    });

    if show_unsure {
        items.push(PaletteItem {
            key: "goto:unsure".into(),
            label: "Go to: Unsure".into(),
            chord: None,
            action: PaletteAction::GoTo(Folder::Unsure),
        });
    }

    let enabled = enabled_ids(cfg);

    match enabled.as_slice() {
        [] => {}
        [only] => {
            let mut own: Vec<&Mailbox> =
                mailboxes.iter().filter(|m| m.account_id == *only).collect();

            own.sort_by_key(|m| m.role.is_none());

            for m in own {
                items.push(PaletteItem {
                    key: format!("goto:mb:{}/{}", m.account_id, m.id),
                    label: format!("Go to: {}", m.name),
                    chord: None,
                    action: PaletteAction::GoTo(Folder::Mailbox {
                        account_id: m.account_id.clone(),
                        id: m.id.clone(),
                    }),
                });
            }
        }
        _ => {
            for g in groups {
                items.push(PaletteItem {
                    key: format!("goto:group:{}", g.key),
                    label: format!("Go to: {}", g.name),
                    chord: None,
                    action: PaletteAction::GoTo(Folder::Merged { key: g.key.clone() }),
                });
            }
        }
    }

    let tokens: Vec<String> = query
        .trim()
        .to_lowercase()
        .split_ascii_whitespace()
        .map(String::from)
        .collect();

    if !tokens.is_empty() {
        items.retain(|item| {
            let hay = item.label.to_lowercase();

            tokens.iter().all(|tok| hay.contains(tok.as_str()))
        });
    }

    items
}

/// True when `item` belongs to the `GO TO` navigation section.
fn is_goto_item(item: &PaletteItem) -> bool {
    matches!(item.action, PaletteAction::GoTo(_))
}

/// Maps a logical `item_index` into its direct child index inside
/// `palette-rows`, accounting for the section eyebrows (`ACTIONS`, `GO TO`)
/// rendered above it.
///
/// Edge cases:
/// - Empty `items`: returns `0`.
/// - Single-section list: `item_index = 0` returns `1` (eyebrow at 0, row at 1).
/// - Mixed Actions (`N`) then Go-To (`M`): `item_index = N` returns `N + 2`;
///   out-of-bounds `item_index >= items.len()` saturates to the last valid item.
pub(crate) fn palette_child_index(items: &[PaletteItem], item_index: usize) -> usize {
    if items.is_empty() {
        return 0;
    }

    let target = item_index.min(items.len() - 1);
    let mut child_idx = 0usize;
    let mut prev_is_goto: Option<bool> = None;

    for (i, item) in items.iter().enumerate() {
        let is_goto = is_goto_item(item);

        if prev_is_goto != Some(is_goto) {
            child_idx += 1;
            prev_is_goto = Some(is_goto);
        }

        if i == target {
            return child_idx;
        }

        child_idx += 1;
    }

    child_idx
}

/// Leading semantic icon and color for one [`PaletteItem`].
fn palette_icon(item: &PaletteItem, mailboxes: &[Mailbox], cx: &App) -> (IconName, Hsla) {
    let theme = cx.theme();

    match &item.action {
        PaletteAction::Core(action) => match action {
            Action::Compose => (IconName::SquarePen, theme.primary),
            Action::Search => (IconName::Search, theme.muted_foreground),
            Action::Sync => (IconName::RefreshCw, theme.muted_foreground),
            Action::ToggleSidebar => (IconName::PanelLeft, theme.muted_foreground),
            Action::Reply => (IconName::Reply, theme.muted_foreground),
            Action::ReplyAll => (IconName::ReplyAll, theme.muted_foreground),
            Action::Archive => (IconName::Archive, theme.green),
            Action::Delete | Action::DeleteConfirmed => (IconName::Trash, theme.danger),
            Action::Junk => (IconName::Ban, theme.warning),
            Action::Move => (IconName::FolderInput, theme.muted_foreground),
            Action::Label => (IconName::Tag, theme.muted_foreground),
            Action::Classify => (IconName::Sparkles, theme.primary),
            Action::ToggleRead => (IconName::MailOpen, theme.muted_foreground),
            Action::ToggleFlag => (IconName::Flag, theme.warning),
            _ => (IconName::Command, theme.muted_foreground),
        },
        PaletteAction::ToggleUnread => (IconName::Mail, theme.primary),
        PaletteAction::ToggleFlagged => (IconName::Flag, theme.warning),
        PaletteAction::ToggleReaderMode => (IconName::BookOpen, theme.muted_foreground),
        PaletteAction::OpenSettings => (IconName::Settings, theme.muted_foreground),
        PaletteAction::GoTo(folder) => match folder {
            Folder::Triage => (IconName::SquareCheck, theme.primary),
            Folder::Unsure => (IconName::Flag, theme.warning),
            Folder::Merged { key } => {
                if let Some(role) = key.strip_prefix("role:") {
                    let icon = match role {
                        "inbox" => IconName::Inbox,
                        "drafts" => IconName::SquarePen,
                        "sent" => IconName::Send,
                        "archive" => IconName::Archive,
                        "junk" => IconName::Ban,
                        "trash" => IconName::Trash,
                        _ => IconName::Folder,
                    };

                    (icon, role_color(Some(role), theme))
                } else {
                    let name = key.strip_prefix("name:").unwrap_or(&item.label);

                    (IconName::Folder, categorical_color(name, theme))
                }
            }
            Folder::Mailbox { account_id, id } => {
                let role = mailboxes
                    .iter()
                    .find(|m| m.account_id == *account_id && m.id == *id)
                    .and_then(|m| m.role.as_deref());

                match role {
                    Some(r) => {
                        let icon = match r {
                            "inbox" => IconName::Inbox,
                            "drafts" => IconName::SquarePen,
                            "sent" => IconName::Send,
                            "archive" => IconName::Archive,
                            "junk" => IconName::Ban,
                            "trash" => IconName::Trash,
                            _ => IconName::Folder,
                        };

                        (icon, role_color(Some(r), theme))
                    }
                    None => {
                        let name = item.label.strip_prefix("Go to: ").unwrap_or(&item.label);

                        (IconName::Folder, categorical_color(name, theme))
                    }
                }
            }
        },
    }
}

/// Renders an uppercase 11px section eyebrow inside `palette-rows`.
fn render_section_eyebrow(title: &'static str, first: bool, cx: &App) -> gpui_kit::AnyElement {
    div()
        .when(!first, |this| this.pt(px(8.0)))
        .when(first, |this| this.pt(px(2.0)))
        .px(px(10.0))
        .pb(px(2.0))
        .text_size(px(11.0))
        .font_medium()
        .text_color(cx.theme().muted_foreground)
        .child(text::text(title))
        .into_any_element()
}

/// Modal Command Palette view entity created once per opening and guarded by
/// its opening counter, topmost layer status, and focus ownership.
pub struct CommandPalette {
    /// Central application state.
    state: Entity<AppState>,
    /// Opening generation captured from [`AppState::palette_openings`].
    opening: u64,
    /// Single-line filter input entity.
    filter: Entity<InputState>,
    /// Focus handle for the palette card and its focus trap.
    card_focus: FocusHandle,
    /// Current filter text.
    query: String,
    /// Highlighted row index within the filtered rows.
    index: usize,
    /// Scroll state for keeping the active row visible inside `palette-rows`.
    scroll: ScrollHandle,
    /// Subscriptions on `state` and `filter`.
    _subs: Vec<Subscription>,
}

impl CommandPalette {
    /// Creates a new [`CommandPalette`] for the current [`AppState::palette_openings`]
    /// and focuses its filter input.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let opening = state.read(cx).palette_openings;
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or folder…"));
        let card_focus = cx.focus_handle();
        let scroll = ScrollHandle::new();
        let (_sync, mut subs) = observe_value(
            &filter,
            window,
            cx,
            |this: &mut Self, cx| {
                if this.is_topmost_opening(cx) {
                    Ownership::Current
                } else {
                    Ownership::Stale
                }
            },
            |this: &mut Self, value, window, cx| {
                if !this.is_current_owner(window, cx) {
                    return;
                }

                this.query = value;
                this.index = 0;
                this.scroll.scroll_to_item(0);
                cx.notify();
            },
        );

        subs.push(cx.subscribe_in(
            &filter,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        ..
                    }
                ) && this.is_current_owner(window, cx)
                {
                    this.pick_active(cx);
                }
            },
        ));
        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));

        filter.update(cx, |input, cx| input.focus(window, cx));

        Self {
            state,
            opening,
            filter,
            card_focus,
            query: String::new(),
            index: 0,
            scroll,
            _subs: subs,
        }
    }

    /// Returns the focus handle for the palette card container.
    pub fn card_focus_handle(&self) -> &FocusHandle {
        &self.card_focus
    }

    /// Returns the focus handle for the palette's filter input.
    pub fn filter_focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.read(cx).focus_handle(cx)
    }

    /// Returns the filter [`InputState`] entity for single-update race tests.
    #[cfg(test)]
    pub fn filter_input(&self) -> Entity<InputState> {
        self.filter.clone()
    }

    /// Returns the currently applied filter query string for tests.
    #[cfg(test)]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// True when this opening is still active (`show_palette` and matching
    /// `palette_openings`) AND no competing layer sits above it.
    fn is_topmost_opening(&self, cx: &App) -> bool {
        let s = self.state.read(cx);

        s.show_palette
            && s.palette_openings == self.opening
            && s.confirm.is_none()
            && s.menu.is_none()
            && s.composer.is_none()
            && !s.show_settings
            && !s.show_move_picker
            && !s.show_label_picker
            && !s.show_classify_picker
    }

    /// True when this opening is topmost AND keyboard focus currently resides
    /// inside this palette (its focus trap or filter input).
    fn is_current_owner(&self, window: &Window, cx: &App) -> bool {
        self.is_topmost_opening(cx)
            && (self.card_focus.contains_focused(window, cx)
                || self.filter.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Computes the currently visible items matching `self.query`.
    fn rows(&self, cx: &App) -> Vec<PaletteItem> {
        let s = self.state.read(cx);
        let has_selection = !s.selection.is_empty();
        let classifying = s
            .backend
            .cfg
            .accounts_enabled()
            .any(|a| s.backend.cfg.classify_enabled_for(a));
        let unsure_count: usize = s.unsure.values().sum();
        let show_unsure = classifying || unsure_count > 0;

        palette_items_with_groups(
            &self.query,
            &s.keymap,
            &s.backend.cfg,
            &s.mailboxes,
            s.mailbox_groups(),
            has_selection,
            show_unsure,
        )
    }

    /// Moves the active row highlight up or down within bounds using saturating
    /// arithmetic (safe when zero rows match).
    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        let len = rows.len();
        let last = len.saturating_sub(1);
        let active = self.index.min(last);

        self.index = if delta < 0 {
            active.saturating_sub(delta.unsigned_abs())
        } else {
            active.saturating_add(delta as usize).min(last)
        };

        if len > 0 {
            self.scroll
                .scroll_to_item(palette_child_index(&rows, self.index));
        }

        cx.notify();
    }

    /// Executes the currently highlighted item, or does nothing when 0 rows match.
    fn pick_active(&self, cx: &mut Context<Self>) {
        let rows = self.rows(cx);

        if rows.is_empty() {
            return;
        }

        let active = self.index.min(rows.len() - 1);

        if let Some(item) = rows.get(active) {
            self.execute(item.action.clone(), cx);
        }
    }

    /// Closes the palette and executes `action`, preserving focus for actions
    /// that open their own layer or focus target.
    fn execute(&self, action: PaletteAction, cx: &mut Context<Self>) {
        let keeps_target_focus = matches!(
            action,
            PaletteAction::OpenSettings
                | PaletteAction::Core(
                    Action::Search
                        | Action::Compose
                        | Action::Move
                        | Action::Label
                        | Action::Classify
                )
        );

        self.state.update(cx, |s, cx| {
            s.show_palette = false;

            if !keeps_target_focus {
                s.focus_root(cx);
            }

            match action {
                PaletteAction::Core(core_action) => s.dispatch(core_action, false, cx),
                PaletteAction::ToggleUnread => s.toggle_unread_only(cx),
                PaletteAction::ToggleFlagged => s.toggle_flagged_only(cx),
                PaletteAction::ToggleReaderMode => {
                    s.reader_mode = !s.reader_mode;
                    cx.notify();
                }
                PaletteAction::OpenSettings => s.open_settings(cx),
                PaletteAction::GoTo(folder) => s.select_mailbox(folder, cx),
            }
        });
    }

    /// Closes the palette and returns keyboard focus to the root shell.
    fn close(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.show_palette = false;
            s.focus_root(cx);
        });
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let empty = rows.is_empty();
        let last = rows.len().saturating_sub(1);
        let active = self.index.min(last);
        let (mailboxes, close_chord) = {
            let s = self.state.read(cx);
            let close = s
                .keymap
                .chord_for(Action::Escape)
                .map(|c| keymap::chord_text(&c));

            (s.mailboxes.clone(), close)
        };
        let theme = cx.theme();

        let mut list_children: Vec<gpui_kit::AnyElement> = Vec::with_capacity(rows.len() + 2);
        let mut prev_is_goto: Option<bool> = None;

        for (i, item) in rows.into_iter().enumerate() {
            let is_goto = is_goto_item(&item);

            if prev_is_goto != Some(is_goto) {
                let heading = if is_goto { "GO TO" } else { "ACTIONS" };

                list_children.push(render_section_eyebrow(heading, prev_is_goto.is_none(), cx));
                prev_is_goto = Some(is_goto);
            }

            let (icon_name, icon_color) = palette_icon(&item, &mailboxes, cx);
            let key_shared = SharedString::from(item.key);
            let action_for_click = item.action;
            let is_active = i == active;

            list_children.push(
                h_flex()
                    .id((ElementId::from("palette-row"), key_shared))
                    .test_support()
                    .relative()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .py(px(6.0))
                    .pl(px(12.0))
                    .pr(px(10.0))
                    .rounded(px(RADIUS_SM))
                    .cursor_pointer()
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();

                        if this.is_topmost_opening(cx) {
                            this.execute(action_for_click.clone(), cx);
                        }
                    }))
                    .child(Icon::new(icon_name).size_4().text_color(icon_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(text::text(item.label)),
                    )
                    .when_some(item.chord, |this, hint| {
                        this.child(
                            div()
                                .flex_none()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(theme.secondary)
                                .border_1()
                                .border_color(theme.border)
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(text::text(hint)),
                        )
                    })
                    .into_any_element(),
            );
        }

        let footer = h_flex()
            .id("palette-footer")
            .test_support()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .pt(px(8.0))
            .px(px(4.0))
            .border_t_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(text::text("↑↓ navigate · ↵ select"))
            .when_some(close_chord, |this, chord| {
                this.child(text::text("·"))
                    .child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(text::text(chord)),
                    )
                    .child(text::text("close"))
            });

        let card = v_flex()
            .id("palette")
            .test_support()
            .key_context("Modal Picker Palette")
            .w(px(PALETTE_WIDTH))
            .max_h(px(480.0))
            .p(px(12.0))
            .gap(px(8.0))
            .rounded(px(RADIUS_LG))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &PickerUp, window, cx| {
                if this.is_current_owner(window, cx) {
                    this.step(-1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerDown, window, cx| {
                if this.is_current_owner(window, cx) {
                    this.step(1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerConfirm, window, cx| {
                if this.is_current_owner(window, cx) {
                    this.pick_active(cx);
                }
            }))
            .child(
                Input::new(&self.filter)
                    .id("palette-filter")
                    .aria_label("Command palette")
                    .small(),
            )
            .child(
                v_flex()
                    .id("palette-rows")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .gap(px(2.0))
                    .when(empty, |this| {
                        this.child(
                            div()
                                .py(px(8.0))
                                .px(px(10.0))
                                .text_color(theme.muted_foreground)
                                .child(text::text("No matching commands")),
                        )
                    })
                    .when(!empty, |this| this.children(list_children)),
            )
            .child(footer)
            .focus_trap("palette", &self.card_focus);

        div()
            .id("palette-scrim")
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

                if this.is_topmost_opening(cx) {
                    this.close(cx);
                }
            }))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use posto_core::config::Account;

    use super::*;

    fn mb(account: &str, id: &str, name: &str, role: Option<&str>) -> Mailbox {
        Mailbox {
            account_id: account.into(),
            id: id.into(),
            name: name.into(),
            role: role.map(String::from),
            parent_id: None,
            sort_order: 0,
            total: 0,
            unread: 0,
        }
    }

    #[test]
    fn palette_items_handles_cardinalities_tokens_selection_and_unsure() {
        let keymap = Keymap::defaults();
        let boxes = vec![
            mb("a", "a-rec", "Receipts", None),
            mb("a", "a-in", "Inbox", Some("inbox")),
            mb("a", "a-arch", "Archive", Some("archive")),
            mb("b", "b-in", "Inbox", Some("inbox")),
            mb("b", "b-rec", "Receipts", None),
            mb("off", "off-secret", "DisabledBox", None),
        ];

        // 0 enabled accounts: no mailbox rows, Triage always present, Unsure gated by show_unsure.
        let mut cfg0 = Config::default();
        cfg0.accounts[0].id = "off".into();
        cfg0.accounts[0].enabled = false;
        cfg0.classify.enabled = false;

        let items0 = palette_items("", &keymap, &cfg0, &boxes, false, false);
        let gotos0: Vec<&Folder> = items0
            .iter()
            .filter_map(|i| match &i.action {
                PaletteAction::GoTo(f) => Some(f),
                _ => None,
            })
            .collect();
        assert_eq!(gotos0, vec![&Folder::Triage]);

        let items0_unsure = palette_items("", &keymap, &cfg0, &boxes, false, true);
        assert!(
            items0_unsure
                .iter()
                .any(|i| i.action == PaletteAction::GoTo(Folder::Unsure)),
            "show_unsure=true must include Go to: Unsure even when classify.enabled is false"
        );

        // 1 enabled account (+ 1 disabled): role-first single-account mailboxes; disabled excluded.
        let mut cfg1 = Config::default();
        cfg1.accounts[0].id = "a".into();
        cfg1.accounts[0].enabled = true;
        cfg1.classify.enabled = false;
        let mut disabled = Account::new("off", "off@example.com");
        disabled.enabled = false;
        cfg1.add_account(disabled).unwrap();

        let no_sel = palette_items("", &keymap, &cfg1, &boxes, false, false);
        let gotos1: Vec<(&str, &Folder)> = no_sel
            .iter()
            .filter_map(|i| match &i.action {
                PaletteAction::GoTo(f) => Some((i.label.as_str(), f)),
                _ => None,
            })
            .collect();
        assert_eq!(
            gotos1,
            vec![
                ("Go to: Triage", &Folder::Triage),
                (
                    "Go to: Inbox",
                    &Folder::Mailbox {
                        account_id: "a".into(),
                        id: "a-in".into()
                    }
                ),
                (
                    "Go to: Archive",
                    &Folder::Mailbox {
                        account_id: "a".into(),
                        id: "a-arch".into()
                    }
                ),
                (
                    "Go to: Receipts",
                    &Folder::Mailbox {
                        account_id: "a".into(),
                        id: "a-rec".into()
                    }
                ),
            ]
        );
        assert!(
            !no_sel.iter().any(|i| i.label.contains("DisabledBox")),
            "disabled account mailbox must not appear"
        );
        assert!(
            !no_sel
                .iter()
                .any(|i| i.action == PaletteAction::GoTo(Folder::Unsure)),
            "show_unsure=false must omit Go to: Unsure"
        );
        // Selection-dependent Archive action absent when has_selection=false,
        // while Go to: Archive folder remains present!
        assert!(
            !no_sel
                .iter()
                .any(|i| i.action == PaletteAction::Core(Action::Archive)),
            "Archive action must be hidden when has_selection=false"
        );
        assert!(
            no_sel.iter().any(|i| {
                i.action
                    == PaletteAction::GoTo(Folder::Mailbox {
                        account_id: "a".into(),
                        id: "a-arch".into(),
                    })
            }),
            "Go to: Archive folder must remain present when has_selection=false"
        );

        let with_sel = palette_items("", &keymap, &cfg1, &boxes, true, false);
        assert!(
            with_sel
                .iter()
                .any(|i| i.action == PaletteAction::Core(Action::Archive)),
            "Archive action must be present when has_selection=true"
        );
        assert!(
            with_sel
                .iter()
                .any(|i| i.action == PaletteAction::Core(Action::Reply)),
            "Reply action must be present when has_selection=true"
        );

        // 2 enabled accounts (+ 1 disabled): merged groups, same-named members merged once, disabled excluded.
        let mut cfg2 = cfg1.clone();
        cfg2.add_account(Account::new("b", "b@example.com"))
            .unwrap();

        let items2 = palette_items("", &keymap, &cfg2, &boxes, false, true);
        let receipts: Vec<_> = items2
            .iter()
            .filter(|i| i.label == "Go to: Receipts")
            .collect();
        assert_eq!(receipts.len(), 1, "Receipts must be merged once across a+b");
        assert_eq!(
            receipts[0].action,
            PaletteAction::GoTo(Folder::Merged {
                key: "name:receipts".into()
            })
        );
        let inboxes: Vec<_> = items2
            .iter()
            .filter(|i| i.label == "Go to: Inbox")
            .collect();
        assert_eq!(inboxes.len(), 1);
        assert_eq!(
            inboxes[0].action,
            PaletteAction::GoTo(Folder::Merged {
                key: "role:inbox".into()
            })
        );
        assert!(!items2.iter().any(|i| i.label.contains("DisabledBox")));

        // Whitespace-only query returns the same full list as empty query.
        let ws = palette_items("   ", &keymap, &cfg2, &boxes, false, true);
        assert_eq!(ws, items2);

        // Multi-token filtering ("go rec") matches "Go to: Receipts".
        let filtered = palette_items("go rec", &keymap, &cfg2, &boxes, true, true);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].label, "Go to: Receipts");

        // Non-matching query returns empty vec.
        assert!(palette_items("zzzz", &keymap, &cfg2, &boxes, true, true).is_empty());

        // ToggleFlagged is always present and searchable via "flag".
        assert!(
            no_sel.iter().any(|i| {
                i.key == "act:toggle-flagged"
                    && i.label == "Toggle flagged filter"
                    && i.action == PaletteAction::ToggleFlagged
            }),
            "ToggleFlagged must be present in palette_items even without selection"
        );
        let flag_matches = palette_items("flag", &keymap, &cfg1, &boxes, false, false);
        assert!(
            flag_matches
                .iter()
                .any(|i| i.action == PaletteAction::ToggleFlagged),
            "ToggleFlagged must be searchable via 'flag'"
        );
    }

    #[test]
    fn palette_child_index_accounts_for_section_headers() {
        let act = |i: usize| PaletteItem {
            key: format!("act:{i}"),
            label: format!("Action {i}"),
            chord: None,
            action: PaletteAction::Core(Action::Sync),
        };
        let goto = |i: usize| PaletteItem {
            key: format!("goto:{i}"),
            label: format!("Go to: Folder {i}"),
            chord: None,
            action: PaletteAction::GoTo(Folder::Triage),
        };

        // 1. Empty slice always maps to 0.
        assert_eq!(palette_child_index(&[], 0), 0);
        assert_eq!(palette_child_index(&[], 4), 0);

        // 2. Single-section list (all actions): 1 eyebrow at child 0.
        let actions_only: Vec<PaletteItem> = (0..16).map(act).collect();
        assert_eq!(palette_child_index(&actions_only, 0), 1);
        assert_eq!(palette_child_index(&actions_only, 14), 15);
        assert_eq!(palette_child_index(&actions_only, 15), 16);
        assert_eq!(palette_child_index(&actions_only, 99), 16);

        // Single-section list (all go-to): 1 eyebrow at child 0.
        let goto_only: Vec<PaletteItem> = (0..3).map(goto).collect();
        assert_eq!(palette_child_index(&goto_only, 0), 1);
        assert_eq!(palette_child_index(&goto_only, 2), 3);
        assert_eq!(palette_child_index(&goto_only, 10), 3);

        // 3. Mixed Actions (N = 15) then Go-To (M = 4):
        //    - index 0 -> 1 (ACTIONS eyebrow above it)
        //    - index N - 1 (14) -> 15 (still in ACTIONS section)
        //    - index N (15) -> 17 (ACTIONS eyebrow + 15 actions + GO TO eyebrow)
        //    - out-of-bounds saturates to last valid item's child index (15 + 4 + 1 = 20).
        let n = 15usize;
        let m = 4usize;
        let mixed: Vec<PaletteItem> = (0..n).map(act).chain((0..m).map(goto)).collect();

        assert_eq!(palette_child_index(&mixed, 0), 1);
        assert_eq!(palette_child_index(&mixed, n - 1), n);
        assert_eq!(palette_child_index(&mixed, n), n + 2);
        assert_eq!(palette_child_index(&mixed, n + m - 1), n + m + 1);
        assert_eq!(palette_child_index(&mixed, n + m + 5), n + m + 1);
    }
}
