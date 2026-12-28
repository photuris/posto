//! Application state entity, GPUI actions, job queue, and the root [`Shell`] view.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Action as GpuiAction, App, AppContext as _, AsyncApp, Context, ElementId, Entity, FocusHandle,
    Global, InteractiveElement as _, IntoElement, KeyBinding, KeyBindingContextPredicate,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, TestSupportExt as _, WeakEntity, Window, div, px,
};
use posto_core::classify::{self, Classifier, ClassifyReport, JEV_BASE_URL, JevClient, Tray};
use posto_core::config::{Account, Config, Secrets};
use posto_core::provider::{Connection, Identity, MaskedEmail};
use posto_core::shortcuts::{Action, Keymap};
use posto_core::store::{
    Attachment, Classified, EmailBody, EmailFilter, EmailSummary, ListQuery, Mailbox, MailboxGroup,
    MsgRef, Store, mailbox_groups, mailbox_path,
};
use posto_core::theme::{self, Theme};
use posto_core::unsubscribe::{self, Method};
use posto_core::{Error, Result, actions, body, compose, sync};

use crate::bridge::{Gated, Panicked, Tokio};
use crate::format;
use crate::selection::{Click, Selection};
use crate::state::{self, Backend, Folder, group_by_account, row_key};
use crate::views::reader::{RenderCache, RenderCacheKey, resolve_body};

gpui_kit::actions!(
    posto,
    [
        Next,
        Prev,
        Open,
        Back,
        Archive,
        Delete,
        Reply,
        ReplyAll,
        Compose,
        ToggleRead,
        ToggleFlag,
        Move,
        Search,
        Sync,
        Junk,
        Send,
        Escape,
        ExtendNext,
        ExtendPrev,
        SelectAll,
        Classify,
        Label,
        DeleteConfirmed,
        ToggleSidebar,
        CommandPalette,
        OpenSettings,
        Quit,
    ]
);

/// Converts a core shortcut [`Action`] into its boxed GPUI action value.
pub fn gpui_action(action: Action) -> Box<dyn GpuiAction> {
    match action {
        Action::Next => Box::new(Next),
        Action::Prev => Box::new(Prev),
        Action::Open => Box::new(Open),
        Action::Back => Box::new(Back),
        Action::Archive => Box::new(Archive),
        Action::Delete => Box::new(Delete),
        Action::Reply => Box::new(Reply),
        Action::ReplyAll => Box::new(ReplyAll),
        Action::Compose => Box::new(Compose),
        Action::ToggleRead => Box::new(ToggleRead),
        Action::ToggleFlag => Box::new(ToggleFlag),
        Action::Move => Box::new(Move),
        Action::Search => Box::new(Search),
        Action::Sync => Box::new(Sync),
        Action::Junk => Box::new(Junk),
        Action::Send => Box::new(Send),
        Action::Escape => Box::new(Escape),
        Action::ExtendNext => Box::new(ExtendNext),
        Action::ExtendPrev => Box::new(ExtendPrev),
        Action::SelectAll => Box::new(SelectAll),
        Action::Classify => Box::new(Classify),
        Action::Label => Box::new(Label),
        Action::DeleteConfirmed => Box::new(DeleteConfirmed),
        Action::ToggleSidebar => Box::new(ToggleSidebar),
        Action::CommandPalette => Box::new(CommandPalette),
    }
}

/// Loads `keymap` into GPUI [`KeyBinding`]s for the host OS of `cx`.
pub fn keymap_bindings(keymap: &Keymap, cx: &App) -> Vec<KeyBinding> {
    let os = if cx.platform_info().is_mac() {
        crate::keymap::Os::Mac
    } else {
        crate::keymap::Os::Other
    };
    let mut out = Vec::new();

    for planned in crate::keymap::plan(keymap, os) {
        let predicate_src = if planned.action == crate::keymap::PlannedAction::Core(Action::Escape)
        {
            if planned.keystroke == "escape" || planned.keystroke.contains('-') {
                Some(crate::keymap::SPECIAL)
            } else {
                Some(
                    "(Shell && !Input && !Confirm && !ContextMenu) || ((Palette > Input) && !Confirm && !ContextMenu)",
                )
            }
        } else {
            planned.predicate
        };
        let predicate = match predicate_src {
            Some(src) => match KeyBindingContextPredicate::parse(src) {
                Ok(predicate) => Some(Rc::new(predicate)),
                Err(e) => {
                    tracing::error!(
                        predicate = src,
                        error = %e,
                        "invalid key binding context predicate"
                    );
                    continue;
                }
            },
            None => None,
        };

        match KeyBinding::load(
            &planned.keystroke,
            planned.action.boxed(),
            predicate,
            false,
            None,
            cx,
        ) {
            Ok(binding) => out.push(binding),
            Err(e) => {
                tracing::warn!(
                    chord = %planned.keystroke,
                    error = %e,
                    "ignoring unsupported key binding"
                );
            }
        }
    }

    out
}

/// Snapshot of GPUI Kit's default key bindings captured immediately after
/// `gpui_kit::init`, used to re-register the base bindings when user shortcuts
/// are updated.
pub struct KitBindings(pub Vec<KeyBinding>);

impl Global for KitBindings {}

/// Rows fetched per page of a list or search.
pub(crate) const PAGE: u32 = 200;
/// How often the background loop checks whether a sync is due.
const TICK: Duration = Duration::from_secs(15);
/// How long a status toast stays.
const TOAST: Duration = Duration::from_secs(6);
/// Narrowest reader, in pixels, before the sidebar folds away.
const READER_MIN: u32 = 360;
/// The report error of an account that has no credentials.
const NO_TOKEN: &str = "no token";
/// The report line of a run that found another one in progress.
const ALREADY_RUNNING: &str = "classifier already running";

/// A pending yes/no question; accepting runs `on_accept`.
#[derive(Clone, Debug, PartialEq)]
pub struct Confirm {
    /// Dialog heading.
    pub title: String,
    /// Explanatory message.
    pub body: String,
    /// Label of the confirming button.
    pub accept_label: String,
    /// Action executed when confirmed.
    pub on_accept: Accept,
}

impl Confirm {
    /// True when accepting this confirmation performs a destructive action
    /// (emptying a folder, deleting, permanently deleting, or marking as junk).
    pub fn is_destructive(&self) -> bool {
        matches!(
            self.on_accept,
            Accept::Empty(_)
                | Accept::DeleteRefs(_)
                | Accept::Action(Action::Delete | Action::DeleteConfirmed | Action::Junk)
        )
    }
}

/// Semantic outcome tone for the status toast, assigned explicitly from the
/// operation outcome rather than parsed from user-controlled message text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum StatusTone {
    /// Neutral informational status (e.g. `"Syncing…"`, link toast).
    #[default]
    Info,
    /// Operation completed cleanly.
    Success,
    /// Partial completion, offline warning, or already-running notice.
    Warning,
    /// Operation failed or was completely refused.
    Error,
}

/// What accepting a [`Confirm`] does.
#[derive(Clone, Debug, PartialEq)]
pub enum Accept {
    /// Runs a keyboard action.
    Action(Action),
    /// Deletes the given explicit message references without altering selection first.
    DeleteRefs(Vec<MsgRef>),
    /// Permanently deletes everything in a Trash or Spam folder.
    Empty(Folder),
}

/// A right-click menu at a viewport position.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    /// Pointer X coordinate in window pixels.
    pub x: f64,
    /// Pointer Y coordinate in window pixels.
    pub y: f64,
    /// Menu contents.
    pub kind: MenuKind,
}

/// What a right-click menu offers.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuKind {
    /// "Empty …" on a Trash or Spam row: the folder and its display name.
    Empty {
        /// Folder to empty.
        folder: Folder,
        /// Display name of the folder.
        name: String,
    },
    /// Archive and Delete for the selected messages.
    Messages,
}

/// A push with the connection revision it was made under.
#[derive(Clone, Debug)]
pub(crate) struct Queued {
    /// Connection revision captured when the push was queued.
    pub(crate) rev: u64,
    /// Pending server update.
    pub(crate) pending: actions::Pending,
}

/// Server work, done one job at a time in queue order.
pub(crate) enum Job {
    /// Send an optimistic change, then settle it from the server.
    Push(Queued),
    /// Server-first work, made by `in_turn`; it reports its own outcome.
    Run(Pin<Box<dyn Future<Output = ()>>>),
}

/// Snapshot of queue and connection state shared with bridged reconcile tasks.
pub(crate) struct Live {
    /// Current `backend.conn_rev`.
    pub(crate) conn_rev: u64,
    /// Account slug and email ids of each push waiting in `jobs`, in order.
    pub(crate) queued: Vec<(String, Vec<String>)>,
    /// Account slug and email ids of the push currently in flight, if any.
    pub(crate) in_flight: Option<(String, Vec<String>)>,
}

impl Live {
    /// True when `id` of `account` appears in a queued push.
    fn queued(&self, account: &str, id: &str) -> bool {
        self.queued
            .iter()
            .any(|(a, ids)| a == account && ids.iter().any(|i| i == id))
    }

    /// True when `id` of `account` is queued or currently in flight.
    fn owed(&self, account: &str, id: &str) -> bool {
        self.queued(account, id)
            || self
                .in_flight
                .as_ref()
                .is_some_and(|(a, ids)| a == account && ids.iter().any(|i| i == id))
    }
}

/// One line of the multi-account sidebar's group section.
#[derive(Clone, Debug, PartialEq)]
pub enum SidebarRow {
    /// A mailbox group with its summed unread count.
    Group {
        /// Group key.
        key: String,
        /// Group display name.
        name: String,
        /// The group's role, for its icon.
        role: Option<String>,
        /// Unread messages in all members.
        unread: i64,
        /// Whether the members follow.
        expanded: bool,
    },
    /// One member of an expanded group.
    Member {
        /// The folder a click selects.
        folder: Folder,
        /// Account name, plus the mailbox path when the account has several members.
        label: String,
        /// Unread messages in the member.
        unread: i64,
    },
}

/// How many of the selected emails are in a mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelState {
    /// Every selected email.
    All,
    /// Some, not all.
    Some,
    /// None (also when nothing is selected).
    None,
}

/// An account, its first group member and the email ids to act on there.
type Target = (String, String, Vec<String>);

/// Test-only callback passed to [`AppState::save_config`] in place of disk writes.
#[cfg(test)]
pub(crate) type ConfigWriter = std::rc::Rc<dyn Fn(&Config) -> Result<()>>;

/// Message list keyword filter mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ListFilter {
    /// Show all messages in the current folder or search.
    #[default]
    All,
    /// Show only unread messages (`$seen` absent).
    Unread,
    /// Show only flagged messages (`$flagged` present).
    Flagged,
}

impl ListFilter {
    /// Converts this GUI filter mode into the core SQL [`EmailFilter`].
    pub fn to_email_filter(self) -> EmailFilter {
        match self {
            Self::All => EmailFilter::default(),
            Self::Unread => EmailFilter {
                unread_only: true,
                flagged_only: false,
            },
            Self::Flagged => EmailFilter {
                unread_only: false,
                flagged_only: true,
            },
        }
    }
}

/// Identity of the currently displayed or requested message list query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ListQueryIdentity {
    /// Selected folder (or `None` when none is selected).
    pub(crate) folder: Option<Folder>,
    /// Trimmed search query text (empty when viewing a folder).
    pub(crate) query: String,
    /// Active keyword filter (`All`, `Unread`, or `Flagged`).
    pub(crate) list_filter: ListFilter,
    /// Active account scope (`None` for All Accounts).
    pub(crate) account_scope: Option<String>,
}

/// Deterministic hold/release action for test-gated async list loads.
#[cfg(test)]
pub(crate) struct ListLoadGateAction {
    /// Signalled as soon as the background list worker reaches the gate.
    pub(crate) entered: Option<tokio::sync::oneshot::Sender<()>>,
    /// Released by the test; `Some(err)` injects an error instead of returning rows.
    pub(crate) release: tokio::sync::oneshot::Receiver<Option<String>>,
}

/// Test-only hook invoked when an async `reload_list` worker starts.
#[cfg(test)]
pub(crate) type ListLoadGate = Arc<
    dyn Fn(u64, &ListQueryIdentity) -> Option<ListLoadGateAction>
        + std::marker::Send
        + std::marker::Sync,
>;

/// Identifies whether a background body render is a primary `load_body` or a
/// speculative `±1` neighbor warming pass.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BodyLoadKind {
    /// Primary focused message body load.
    Primary {
        /// Request generation captured at `load_body` start.
        req_gen: u64,
        /// Content revision captured at `load_body` start.
        content_rev: u64,
        /// Target message reference.
        msg_ref: MsgRef,
    },
    /// Speculative `±1` neighbor warming pass.
    Warm {
        /// Neighbor message reference.
        msg_ref: MsgRef,
        /// Neighbor content revision captured before warming.
        content_rev: u64,
        /// Reader mode captured before warming.
        reader_mode: bool,
        /// Remote-content permission captured for this neighbor.
        allow_remote: bool,
    },
}

/// Deterministic hold/release action for test-gated background body renders.
#[cfg(test)]
pub(crate) struct BodyLoadGateAction {
    /// Signalled as soon as the background body worker reaches the gate.
    pub(crate) entered: Option<tokio::sync::oneshot::Sender<()>>,
    /// Released by the test; `Some(err)` injects an error for primary loads.
    pub(crate) release: tokio::sync::oneshot::Receiver<Option<String>>,
}

/// Test-only hook invoked for background body loads and `±1` warming passes.
#[cfg(test)]
pub(crate) type BodyLoadGate =
    Arc<dyn Fn(BodyLoadKind) -> Option<BodyLoadGateAction> + std::marker::Send + std::marker::Sync>;

/// What a group action did, summed over the accounts it was sent to.
#[derive(Default)]
struct GroupOutcome {
    /// Emails the core reports as changed.
    applied: usize,
    /// Messages whose account was attempted.
    attempted: usize,
    /// `(account display name, error text)` of each account that failed.
    failures: Vec<(String, String)>,
}

/// The question to ask before emptying `name`, which holds `total` messages.
pub fn empty_prompt(folder: Folder, name: &str, total: i64) -> Confirm {
    Confirm {
        title: format!("Empty {name}?"),
        body: format!(
            "{total} message{} will be deleted permanently. This cannot be undone.",
            if total == 1 { "" } else { "s" }
        ),
        accept_label: format!("Empty {name}"),
        on_accept: Accept::Empty(folder),
    }
}

/// The question to ask before deleting `selected` messages, `destroying` of
/// which are already in Trash and would be deleted permanently. Permanent
/// deletion always asks; moving to Trash asks only for several messages.
pub fn delete_prompt(selected: usize, destroying: usize) -> Option<Confirm> {
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let (title, body, accept_label) = if destroying > 0 {
        let moved = selected - destroying;

        (
            format!("Permanently delete {destroying} message{}?", s(destroying)),
            if moved > 0 {
                format!("{destroying} will be deleted permanently and {moved} moved to Trash.")
            } else {
                "This cannot be undone.".into()
            },
            "Delete permanently",
        )
    } else if selected > 1 {
        (
            format!("Delete {selected} messages?"),
            "They will be moved to Trash.".into(),
            "Delete",
        )
    } else {
        return None;
    };

    Some(Confirm {
        title,
        body,
        accept_label: accept_label.into(),
        on_accept: Accept::Action(Action::DeleteConfirmed),
    })
}

/// Mailbox column width limits, in pixels.
pub fn clamp_sidebar(width: u32) -> u32 {
    width.clamp(180, 480)
}

/// Message-list column width limits, in pixels.
pub fn clamp_list(width: u32) -> u32 {
    width.clamp(240, 800)
}

/// The error of a job that was queued under settings that have since changed.
fn cancelled() -> Error {
    Error::Other("not done: the account settings changed".into())
}

/// The folder to start on: the merged inbox with several accounts, else the
/// first inbox (or first mailbox).
fn default_folder(mailboxes: &[Mailbox], accounts: &[String]) -> Option<Folder> {
    if accounts.len() > 1 {
        return Some(Folder::Merged {
            key: "role:inbox".into(),
        });
    }

    mailboxes
        .iter()
        .find(|m| m.role.as_deref() == Some("inbox"))
        .or(mailboxes.first())
        .map(|m| Folder::Mailbox {
            account_id: m.account_id.clone(),
            id: m.id.clone(),
        })
}

/// True when `folder` still exists among `mailboxes` and precomputed `groups`.
fn folder_exists_in(folder: &Folder, mailboxes: &[Mailbox], groups: &[MailboxGroup]) -> bool {
    match folder {
        Folder::Merged { key } => groups.iter().any(|g| g.key == *key),
        Folder::Mailbox { account_id, id } => mailboxes
            .iter()
            .any(|m| m.account_id == *account_id && m.id == *id),
        Folder::Unsure | Folder::Triage => true,
    }
}

/// True when `folder` still exists among `mailboxes` of the enabled `accounts`.
#[cfg(test)]
fn folder_exists(folder: &Folder, mailboxes: &[Mailbox], accounts: &[String]) -> bool {
    let groups = mailbox_groups(mailboxes, accounts);

    folder_exists_in(folder, mailboxes, &groups)
}

/// The ids of the enabled accounts, in config order.
pub fn enabled_ids(cfg: &Config) -> Vec<String> {
    cfg.accounts_enabled().map(|a| a.id.clone()).collect()
}

/// Total unread count across Inbox-role mailboxes of `enabled_accounts`.
///
/// Negative counts are clamped to 0, disabled or unlisted accounts are ignored,
/// and multiple Inbox-role mailboxes in the same enabled account are summed.
pub fn inbox_unread_count(mailboxes: &[Mailbox], enabled_accounts: &[String]) -> i64 {
    mailboxes
        .iter()
        .filter(|m| m.role.as_deref() == Some("inbox") && enabled_accounts.contains(&m.account_id))
        .map(|m| m.unread.max(0))
        .sum()
}

/// Formats the window title from the enabled accounts' Inbox unread count.
pub fn window_title(inbox_unread: i64) -> String {
    if inbox_unread <= 0 {
        "Posto".to_string()
    } else {
        format!("({inbox_unread}) Posto")
    }
}

/// The rows of the multi-account sidebar: one per group, each followed by its
/// members when `expanded` holds its key. `accounts` are `(id, display name)`.
pub fn sidebar_rows(
    groups: &[MailboxGroup],
    expanded: &BTreeSet<String>,
    accounts: &[(String, String)],
    mailboxes: &[Mailbox],
) -> Vec<SidebarRow> {
    let mut rows = Vec::new();

    for g in groups {
        let open = expanded.contains(&g.key);

        rows.push(SidebarRow::Group {
            key: g.key.clone(),
            name: g.name.clone(),
            role: g.role.clone(),
            unread: g.unread,
            expanded: open,
        });

        if !open {
            continue;
        }

        for (account, id) in &g.members {
            let name = accounts
                .iter()
                .find(|(a, _)| a == account)
                .map_or(account.as_str(), |(_, name)| name.as_str());
            let several = g.members.iter().filter(|(a, _)| a == account).count() > 1;
            let label = match mailbox_path(mailboxes, account, id) {
                Some(path) if several => format!("{name} › {path}"),
                _ => name.to_string(),
            };

            rows.push(SidebarRow::Member {
                folder: Folder::Mailbox {
                    account_id: account.clone(),
                    id: id.clone(),
                },
                label,
                unread: mailboxes
                    .iter()
                    .find(|m| m.account_id == *account && m.id == *id)
                    .map_or(0, |m| m.unread),
            });
        }
    }

    rows
}

/// The listed emails whose row is selected, in list order.
pub fn selected_emails<'a>(
    emails: &'a [EmailSummary],
    selection: &Selection,
) -> Vec<&'a EmailSummary> {
    emails
        .iter()
        .filter(|e| selection.is_selected(&row_key(e)))
        .collect()
}

/// The mailbox ids of `account` among the group `members`.
fn account_members<'a>(
    members: &'a [(String, String)],
    account: &'a str,
) -> impl Iterator<Item = &'a str> {
    members
        .iter()
        .filter(move |(a, _)| a == account)
        .map(|(_, id)| id.as_str())
}

/// True when `email` is in any member of the group in its own account.
fn has_label(email: &EmailSummary, members: &[(String, String)]) -> bool {
    account_members(members, &email.account_id).any(|id| email.mailbox_ids.iter().any(|m| m == id))
}

/// Whether `selected` have the group `members`: all, some or none of them,
/// each message judged by the members of its own account (a message of an
/// account with no member does not have it).
pub fn label_state(selected: &[&EmailSummary], members: &[(String, String)]) -> LabelState {
    let has = selected.iter().filter(|e| has_label(e, members)).count();

    if has == 0 {
        LabelState::None
    } else if has == selected.len() {
        LabelState::All
    } else {
        LabelState::Some
    }
}

/// What toggling the group would do to the messages that can take it (those
/// whose account has a member): `None` when no message can, else `Some(true)`
/// to add it and `Some(false)` to remove it because every such message has it.
pub fn label_intent(selected: &[&EmailSummary], members: &[(String, String)]) -> Option<bool> {
    let mut eligible = selected
        .iter()
        .filter(|e| account_members(members, &e.account_id).next().is_some())
        .peekable();

    eligible.peek()?;

    Some(!eligible.all(|e| has_label(e, members)))
}

/// False when removing every member of the group from its account would leave
/// one of `selected` in no mailbox.
pub fn label_removable(selected: &[&EmailSummary], members: &[(String, String)]) -> bool {
    !selected.iter().any(|e| {
        let own: Vec<&str> = account_members(members, &e.account_id).collect();

        !own.is_empty()
            && !e.mailbox_ids.is_empty()
            && e.mailbox_ids.iter().all(|m| own.contains(&m.as_str()))
    })
}

/// The selected messages split by account: for each account in first-seen
/// order its first member of the group and its email ids, then the ids of the
/// selection's accounts that have no member, in `accounts` order.
pub fn member_targets(
    members: &[(String, String)],
    refs: &[MsgRef],
    accounts: &[String],
) -> (Vec<Target>, Vec<String>) {
    let mut targets = Vec::new();
    let mut without = Vec::new();

    for (account, ids) in group_by_account(refs) {
        let first = account_members(members, &account).next().map(String::from);

        match first {
            Some(first) => targets.push((account, first, ids)),
            None => without.push(account),
        }
    }

    let missing = accounts
        .iter()
        .filter(|a| without.contains(a))
        .cloned()
        .collect();

    (targets, missing)
}

/// The toast after a group action: `verb` ("Moved", "Labelled", …) over how many
/// of `total` selected messages were `applied`; `attempted` counts those whose
/// account had a member of group `name`, `missing` names the accounts without
/// one and `failures` the `(account, error text)` of refused ones.
pub fn action_toast(
    verb: &str,
    applied: usize,
    total: usize,
    attempted: usize,
    missing: &[String],
    failures: &[(String, String)],
    name: &str,
) -> String {
    let s = if total == 1 { "" } else { "s" };

    if applied == total && missing.is_empty() && failures.is_empty() {
        return format!("{verb} {applied} message{s}");
    }

    if attempted == 0 && failures.is_empty() {
        return format!("No \"{name}\" in {}", missing.join(", "));
    }

    let mut toast = format!("{verb} {applied} of {total} message{s}");

    if !missing.is_empty() {
        toast.push_str(&format!("; no \"{name}\" in {}", missing.join(", ")));
    }

    for (account, error) in failures {
        toast.push_str(&format!("; {account}: {error}"));
    }

    toast
}

/// Determines the semantic [`StatusTone`] of a multi-account group action from
/// its structured outcome counts and failure lists (ignoring user-controlled
/// folder or account strings).
pub(crate) fn action_toast_tone(
    applied: usize,
    total: usize,
    missing: &[String],
    failures: &[(String, String)],
) -> StatusTone {
    if applied == total && total > 0 && missing.is_empty() && failures.is_empty() {
        StatusTone::Success
    } else if applied == 0 && !failures.is_empty() {
        StatusTone::Error
    } else if total == 0 && missing.is_empty() && failures.is_empty() {
        StatusTone::Info
    } else {
        StatusTone::Warning
    }
}

/// The mailbox name of `tray` in `cfg`; spam always goes to Junk.
pub fn tray_label(cfg: &Config, tray: &Tray) -> String {
    if *tray == Tray::SPAM {
        return "Junk".to_string();
    }

    cfg.classify
        .trays
        .get(tray.as_str())
        .cloned()
        .unwrap_or_else(|| tray.as_str().to_string())
}

/// The message `draft` replies to: its id in the account it was received by,
/// which is not the sending account for a reply from another identity.
fn replied_to(draft: &compose::Draft) -> Option<MsgRef> {
    let id = draft.reply_to_email_id.as_deref()?;
    let account = draft
        .reply_to_account_id
        .as_deref()
        .unwrap_or(&draft.account_id);

    Some(MsgRef::new(account, id))
}

/// What follows a submitted mail, through `act`: a reply from another account
/// marks the original answered (`compose::send` only does so in its own
/// account), then `archive` archives it. A failed step does not stop the next
/// one. Returns the toast: `Sent`, or the last failure.
async fn finish_send(
    replied_to: Option<MsgRef>,
    cross_account: bool,
    archive: bool,
    act: impl AsyncFn(&MsgRef, actions::Action) -> Result<()>,
) -> String {
    let mut toast = "Sent";
    let Some(r) = replied_to else {
        return toast.into();
    };

    if cross_account && act(&r, actions::Action::MarkAnswered).await.is_err() {
        toast = "Sent, but marking the original answered failed";
    }

    if archive && act(&r, actions::Action::Archive).await.is_err() {
        toast = "Sent, but archiving failed";
    }

    toast.into()
}

/// One line about a sync pass: totals for one account, a per-account list for several.
fn sync_summary(cfg: &Config, reports: &[sync::SyncReport]) -> String {
    let outcome = |r: &sync::SyncReport| match r.error.as_deref() {
        Some(NO_TOKEN) => "not signed in".to_string(),
        Some(e) => format!("failed: {e}"),
        None => format!(
            "{} new, {} updated, {} removed",
            r.emails_added, r.emails_updated, r.emails_removed
        ),
    };

    match reports {
        [only] => match only.error.as_deref() {
            Some(NO_TOKEN) => "Not signed in — open Settings".to_string(),
            Some(e) => format!("Sync failed: {e}"),
            None => format!("Synced: {}", outcome(only)),
        },
        _ => {
            let parts: Vec<String> = reports
                .iter()
                .map(|r| {
                    let name = cfg
                        .account(&r.account_id)
                        .map_or(r.account_id.as_str(), Account::display_name);

                    format!("{name}: {}", outcome(r))
                })
                .collect();

            format!("Synced — {}", parts.join("; "))
        }
    }
}

/// Queries the local store for the active search or folder view.
#[allow(clippy::too_many_arguments)]
fn query_list(
    store: &Store,
    query: &str,
    folder: Option<&Folder>,
    members: &[(String, String)],
    accounts: &[String],
    unsure_mailbox: &str,
    filter: EmailFilter,
    account_scope: Option<&str>,
    limit: u32,
) -> Result<Vec<EmailSummary>> {
    if !query.is_empty() {
        return store.search_filtered(account_scope, query, filter, limit);
    }

    match folder {
        Some(Folder::Merged { .. }) => {
            let scoped_members: Vec<(String, String)>;
            let active_members = match account_scope {
                Some(scope_id) => {
                    scoped_members = members
                        .iter()
                        .filter(|(a, _)| a == scope_id)
                        .cloned()
                        .collect();

                    if scoped_members.is_empty() {
                        return Ok(Vec::new());
                    }

                    &scoped_members
                }
                None => members,
            };

            store.list_emails_in(
                active_members,
                &ListQuery {
                    limit,
                    unread_only: filter.unread_only,
                    flagged_only: filter.flagged_only,
                    ..Default::default()
                },
            )
        }
        Some(Folder::Mailbox { account_id, id }) => store.list_emails(
            Some(account_id),
            &ListQuery {
                mailbox_id: Some(id.clone()),
                limit,
                unread_only: filter.unread_only,
                flagged_only: filter.flagged_only,
                ..Default::default()
            },
        ),
        Some(Folder::Triage) => match account_scope {
            Some(scope_id) => store.list_triage_filtered(&[scope_id.to_string()], filter, limit, 0),
            None => store.list_triage_filtered(accounts, filter, limit, 0),
        },
        Some(Folder::Unsure) => {
            let mut all = Vec::new();
            let scoped_accounts: Vec<String>;
            let active_accounts = match account_scope {
                Some(scope_id) => {
                    scoped_accounts = vec![scope_id.to_string()];
                    &scoped_accounts
                }
                None => accounts,
            };

            for account in active_accounts {
                let ids = store.unsure_email_ids_filtered(account, unsure_mailbox, filter)?;

                all.extend(
                    store.list_emails_by_ids(account, &ids[..ids.len().min(limit as usize)])?,
                );
            }

            all.sort_by(|a, b| {
                b.received_at
                    .cmp(&a.received_at)
                    .then_with(|| a.account_id.cmp(&b.account_id))
                    .then_with(|| a.id.cmp(&b.id))
            });
            all.truncate(limit as usize);

            Ok(all)
        }
        None => store.list_emails(
            account_scope,
            &ListQuery {
                limit,
                unread_only: filter.unread_only,
                flagged_only: filter.flagged_only,
                ..Default::default()
            },
        ),
    }
}

/// The message immediately following `focused` in `emails`, if any.
pub fn next_prefetch_target(emails: &[EmailSummary], focused: Option<&MsgRef>) -> Option<MsgRef> {
    let focused = focused?;
    let ix = emails.iter().position(|e| e.msg_ref() == *focused)?;

    emails.get(ix + 1).map(EmailSummary::msg_ref)
}

/// The `±1` adjacent messages around `focused` in `emails` (next first, then previous).
fn adjacent_targets(emails: &[EmailSummary], focused: &MsgRef) -> Vec<MsgRef> {
    let Some(ix) = emails.iter().position(|e| e.msg_ref() == *focused) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(2);

    if let Some(next) = emails.get(ix + 1) {
        out.push(next.msg_ref());
    }

    if ix > 0
        && let Some(prev) = emails.get(ix - 1)
    {
        out.push(prev.msg_ref());
    }

    out
}

/// Central window state entity shared by the root shell and its views.
pub struct AppState {
    /// Store, cached provider connections, and configuration.
    pub backend: Backend,
    /// Handle to the Tokio runtime used for network and async core calls.
    pub tokio: Tokio,
    /// Per-account connect mutexes so calls for the same account serialise while
    /// distinct accounts connect concurrently.
    pub connecting: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Path to the Omarchy theme file to read and watch; `None` in tests.
    pub theme_path: Option<PathBuf>,
    /// Last detected Omarchy theme, if any.
    pub theme: Option<Theme>,
    /// True once the initial theme has already been applied onto GPUI Kit.
    theme_applied: bool,
    /// Element id the shell should move focus to on its next render.
    pub focus_request: Option<String>,
    /// Row key the message list should scroll into view on its next render.
    pub scroll_request: Option<String>,
    /// Active folder shown when search is empty.
    pub selected_mailbox: Option<Folder>,
    /// The mailboxes of every enabled account.
    pub mailboxes: Vec<Mailbox>,
    /// Cached mailbox groups derived from `mailboxes` and enabled accounts.
    mailbox_groups_cache: Vec<MailboxGroup>,
    /// Unified revision bumped on every input to `SidebarView` rows.
    pub(crate) sidebar_rev: u64,
    /// Cached total unread count across enabled Inbox-role mailboxes (per-mailbox clamped).
    pub(crate) inbox_unread_cache: i64,
    /// Keys of the mailbox groups whose per-account members the sidebar lists.
    pub expanded: BTreeSet<String>,
    /// Each account's sending identities, as last synced.
    pub identities: BTreeMap<String, Vec<Identity>>,
    /// Each account's masked email addresses, as last synced.
    pub masked: BTreeMap<String, Vec<MaskedEmail>>,
    /// Emails currently shown in the message list.
    pub emails: Vec<EmailSummary>,
    /// Query identity of the rows currently stored in `emails`, if loaded.
    pub(crate) displayed_query: Option<ListQueryIdentity>,
    /// True while a background `reload_list` query is in flight.
    pub list_loading: bool,
    /// Monotonic revision bumped whenever list inputs (`emails`, `mailboxes`,
    /// `classified`, `selected_mailbox`, `search_query`, `triage`, `has_more`,
    /// or `backend.cfg`) change.
    pub(crate) list_rev: u64,
    /// The selected messages, as row keys (`<account>/<id>`); the focused one is
    /// shown in the reader.
    pub selection: Selection,
    /// Monotonic counter incremented only when a user-initiated selection edit
    /// changes `self.selection`.
    pub(crate) user_selection_rev: u64,
    /// Cached summary for the currently focused message (avoids render-time SQLite reads).
    pub focused_email: Option<EmailSummary>,
    /// Cached classification for the currently focused message (both applied and unapplied).
    pub focused_classification: Option<Classified>,
    /// The body of the focused message, with the message it belongs to.
    pub body: Option<(MsgRef, Arc<EmailBody>)>,
    /// Monotonic counter bumped on every [`Self::set_body`] or [`Self::clear_body`].
    pub body_gen: u64,
    /// Request generation for primary `load_body` delivery guards.
    pub(crate) body_req_gen: u64,
    /// Per-message body content revision (incremented only when body content changes).
    pub(crate) body_content_rev: HashMap<MsgRef, u64>,
    /// Shared bounded 64-entry LRU cache of rendered mail bodies.
    pub(crate) render_cache: Arc<Mutex<RenderCache>>,
    /// Single replaceable task for 25 ms-debounced `±1` speculative warming.
    pub(crate) warm_task: Option<Task<()>>,
    /// Error shown in the reader when loading the body failed.
    pub body_error: Option<String>,
    /// Whether remote content is allowed for the focused message.
    pub allow_remote: bool,
    /// Whether the reader displays messages in serif reader mode.
    pub reader_mode: bool,
    /// Current search query text.
    pub search_query: String,
    /// Monotonic counter incremented only on explicit programmatic search replacements
    /// (`clear_search` and `select_mailbox`), separating them from external refreshes.
    pub search_replace_rev: u64,
    /// Active keyword filter applied to the message list before `LIMIT`.
    pub list_filter: ListFilter,
    /// Optional enabled account slug scoping multi-account list/search views (`None` = All Accounts).
    pub account_scope: Option<String>,
    /// Maximum number of rows loaded for the current list or search.
    pub list_limit: u32,
    /// True when the last query filled its page, so older mail may remain.
    pub has_more: bool,
    /// Active composer draft, if the composer is open.
    pub composer: Option<compose::Draft>,
    /// Counter incremented on every [`Self::open_composer`] call so each
    /// opening mounts a fresh composer view entity.
    pub composer_openings: u64,
    /// Raw To field text in the open composer.
    pub composer_to: String,
    /// Raw Cc field text in the open composer.
    pub composer_cc: String,
    /// Whether the composer's From menu is open.
    pub from_menu: bool,
    /// Whether Settings is shown in the main pane.
    pub show_settings: bool,
    /// Counter incremented on every [`Self::open_settings`] call so each
    /// opening mounts a fresh Settings view entity.
    pub settings_openings: u64,
    /// Injected browser launcher used by Google sign-in; tests replace it with a recorder.
    pub browser_opener: Arc<dyn Fn(&str) + std::marker::Send + std::marker::Sync>,
    /// Whether the move picker is open.
    pub show_move_picker: bool,
    /// True while the label picker is open.
    pub show_label_picker: bool,
    /// Whether the classify picker is open.
    pub show_classify_picker: bool,
    /// Whether the command palette overlay is open.
    pub show_palette: bool,
    /// Counter incremented on every [`Self::open_palette`] call so each
    /// opening mounts a fresh command palette view entity.
    pub palette_openings: u64,
    /// The tray in force and whether it is unsure, for each listed message (by row key)
    /// whose classification is not applied yet; once applied, its labels say it.
    pub classified: HashMap<String, (String, bool)>,
    /// Unsure, uncorrected messages per account.
    pub unsure: BTreeMap<String, usize>,
    /// Owed emails per enabled account (`Store::sidebar_snapshot`).
    pub triage_by_account: BTreeMap<String, usize>,
    /// Owed emails over the enabled accounts (`Store::triage_email_ids`).
    pub triage: usize,
    /// Active confirmation dialog, if any.
    pub confirm: Option<Confirm>,
    /// The open right-click menu, if any.
    pub menu: Option<Menu>,
    /// Current status toast text, empty when hidden.
    pub status: String,
    /// Semantic tone for `status`, assigned explicitly at each call site.
    pub(crate) status_tone: StatusTone,
    /// True when `status` currently displays a `reload_list` failure so a
    /// subsequent successful list recovery clears only that error.
    status_is_list_load_error: bool,
    /// Active keyboard shortcut map.
    pub keymap: Keymap,
    /// Whether the sidebar pane is visible.
    pub sidebar_open: bool,
    /// The window folded the sidebar away (too narrow); widening brings it back.
    sidebar_folded: bool,
    /// Whether the window was narrower than the panes need at the last resize.
    narrow: bool,
    /// The search box takes focus when it next mounts (the sidebar was hidden).
    pub focus_search: bool,
    /// Persisted sidebar column width in pixels.
    pub sidebar_width: u32,
    /// Persisted message-list column width in pixels.
    pub list_width: u32,
    /// True when an account has no credentials and the sign-in banner should show.
    pub needs_token: bool,
    /// Set while a mutating action runs, so a second key press cannot race it.
    pub(crate) busy: bool,
    /// Set while a sync pass is running.
    syncing: bool,
    /// Timestamp of the start of the most recent sync pass.
    last_sync: Option<Instant>,
    /// Jobs waiting their turn, oldest first.
    pub(crate) jobs: VecDeque<Job>,
    /// The push being sent now (`None` while a `Run` job or nothing runs).
    pub(crate) in_flight: Option<Queued>,
    /// True while `drain_jobs` runs.
    pub(crate) draining: bool,
    /// Bumped by every `reload_list`; an older load never overwrites a newer one.
    pub(crate) list_gen: u64,
    /// Monotonic generation for single-flight background body prefetching.
    pub(crate) prefetch_gen: u64,
    /// Monotonic generation for the 1-second automatic `mark_read_later` timer;
    /// bumped whenever focus changes or the focused message is marked unread so
    /// an earlier timer can never flip a message back to read.
    pub(crate) read_timer_gen: u64,
    /// Active background body prefetch task, cancelled when replaced or cleared.
    pub(crate) prefetch_task: Option<Task<()>>,
    /// Mirror of `conn_rev`, queued pushes, and in-flight push for reconcile callbacks.
    pub(crate) live: Arc<Mutex<Live>>,
    /// Serialises foreground optimistic writes against bridged reconcile polls.
    pub(crate) gate: Arc<Mutex<()>>,
    /// Test-only sink for `save_config`, recording saved configs without touching disk.
    #[cfg(test)]
    pub(crate) config_writer: Option<ConfigWriter>,
    /// Test-only override for the sync lock file path so UI sync tests never contend
    /// with `~/.local/share/posto/sync.lock`.
    #[cfg(test)]
    pub(crate) sync_lock_path: Option<PathBuf>,
    /// Test-only deterministic hold/release hook for async `reload_list` workers.
    #[cfg(test)]
    pub(crate) list_load_gate: Option<ListLoadGate>,
    /// Test-only deterministic hold/release hook for background body/warming workers.
    #[cfg(test)]
    pub(crate) body_load_gate: Option<BodyLoadGate>,
    /// Test-only count of ammonia HTML cleans executed on background render workers.
    #[cfg(test)]
    pub(crate) worker_render_cleans: Arc<AtomicUsize>,
}

impl AppState {
    /// Creates a new [`AppState`] with keymap and column widths loaded from `backend.cfg`.
    pub fn new(backend: Backend, tokio: Tokio, theme_path: Option<PathBuf>) -> Self {
        let theme = theme_path.as_deref().and_then(theme::detect_at);

        Self::new_with_theme(backend, tokio, theme_path, theme, false)
    }

    /// Creates a new [`AppState`] reusing an already-detected startup `theme` so
    /// boot parses `colors.toml` and calls `theme::apply` only once.
    pub fn new_with_theme(
        backend: Backend,
        tokio: Tokio,
        theme_path: Option<PathBuf>,
        theme: Option<Theme>,
        theme_applied: bool,
    ) -> Self {
        let keymap =
            Keymap::from_config(&backend.cfg.shortcuts).unwrap_or_else(|_| Keymap::defaults());
        let sidebar_width = clamp_sidebar(backend.cfg.ui.sidebar_width);
        let list_width = clamp_list(backend.cfg.ui.list_width);
        let live = Arc::new(Mutex::new(Live {
            conn_rev: backend.conn_rev,
            queued: Vec::new(),
            in_flight: None,
        }));

        Self {
            backend,
            tokio,
            connecting: Arc::new(Mutex::new(HashMap::new())),
            theme_path,
            theme,
            theme_applied,
            focus_request: None,
            scroll_request: None,
            selected_mailbox: None,
            mailboxes: Vec::new(),
            mailbox_groups_cache: Vec::new(),
            sidebar_rev: 0,
            inbox_unread_cache: 0,
            expanded: BTreeSet::new(),
            identities: BTreeMap::new(),
            masked: BTreeMap::new(),
            emails: Vec::new(),
            displayed_query: None,
            list_loading: false,
            list_rev: 0,
            selection: Selection::default(),
            user_selection_rev: 0,
            focused_email: None,
            focused_classification: None,
            body: None,
            body_gen: 0,
            body_req_gen: 0,
            body_content_rev: HashMap::new(),
            render_cache: Arc::new(Mutex::new(RenderCache::default())),
            warm_task: None,
            body_error: None,
            allow_remote: false,
            reader_mode: false,
            search_query: String::new(),
            search_replace_rev: 0,
            list_filter: ListFilter::All,
            account_scope: None,
            list_limit: PAGE,
            has_more: false,
            composer: None,
            composer_openings: 0,
            composer_to: String::new(),
            composer_cc: String::new(),
            from_menu: false,
            show_settings: false,
            settings_openings: 0,
            browser_opener: Arc::new(crate::views::settings::general::open_browser),
            show_move_picker: false,
            show_label_picker: false,
            show_classify_picker: false,
            show_palette: false,
            palette_openings: 0,
            classified: HashMap::new(),
            unsure: BTreeMap::new(),
            triage_by_account: BTreeMap::new(),
            triage: 0,
            confirm: None,
            menu: None,
            status: String::new(),
            status_tone: StatusTone::Info,
            status_is_list_load_error: false,
            keymap,
            sidebar_open: true,
            sidebar_folded: false,
            narrow: false,
            focus_search: false,
            sidebar_width,
            list_width,
            needs_token: false,
            busy: false,
            syncing: false,
            last_sync: None,
            jobs: VecDeque::new(),
            in_flight: None,
            draining: false,
            list_gen: 0,
            prefetch_gen: 0,
            read_timer_gen: 0,
            prefetch_task: None,
            live,
            gate: Arc::new(Mutex::new(())),
            #[cfg(test)]
            config_writer: None,
            #[cfg(test)]
            sync_lock_path: None,
            #[cfg(test)]
            list_load_gate: None,
            #[cfg(test)]
            body_load_gate: None,
            #[cfg(test)]
            worker_render_cleans: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// True while a sync pass is currently running.
    pub fn is_syncing(&self) -> bool {
        self.syncing
    }

    /// Loads mailboxes, identities, and the initial message list, focuses the
    /// root shell, and starts the periodic refresh loop when `refresh` is true.
    pub fn start(&mut self, refresh: bool, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let Ok(reload) = this.update(cx, |s, cx| {
                s.reload_mailboxes(cx);
                s.reload_identities(cx);
                s.reload_list(cx)
            }) else {
                return;
            };

            reload.await;

            let next = this.update(cx, |s, cx| {
                tracing::info!(
                    mailboxes = s.mailboxes.len(),
                    emails = s.emails.len(),
                    "loaded"
                );
                s.focus_root(cx);
                refresh.then(|| s.refresh_loop(cx))
            });

            if let Ok(Some(loop_task)) = next {
                loop_task.await;
            }
        })
    }

    /// Mirrors `backend.conn_rev`, queued push jobs, and the in-flight push into
    /// `self.live` so bridged reconcile callbacks observe the latest state.
    pub(crate) fn sync_live(&mut self) {
        let queued = self
            .jobs
            .iter()
            .filter_map(|job| match job {
                Job::Push(q) => Some((q.pending.account.clone(), q.pending.ids.clone())),
                Job::Run(_) => None,
            })
            .collect();
        let in_flight = self
            .in_flight
            .as_ref()
            .map(|q| (q.pending.account.clone(), q.pending.ids.clone()));

        if let Ok(mut live) = self.live.lock() {
            live.conn_rev = self.backend.conn_rev;
            live.queued = queued;
            live.in_flight = in_flight;
        }
    }

    /// Drops every cached provider connection, increments `conn_rev`, refreshes
    /// cached sidebar/group view models, bumps `list_rev` and `sidebar_rev`,
    /// cancels any in-flight body prefetch/warming, and mirrors the new revision
    /// into `self.live`.
    pub fn reset_clients(&mut self, cx: &mut Context<Self>) {
        self.backend.reset_client();
        self.refresh_mailbox_caches();
        self.bump_list_rev();
        self.cancel_prefetch();
        self.sync_live();
        cx.notify();
    }

    /// Cached mailbox groups across enabled accounts, recomputed only on
    /// `reload_mailboxes` or config/account changes.
    pub fn mailbox_groups(&self) -> &[MailboxGroup] {
        &self.mailbox_groups_cache
    }

    /// Per-message content revision for `r` (defaults to `0` when absent).
    pub fn content_rev(&self, r: &MsgRef) -> u64 {
        self.body_content_rev.get(r).copied().unwrap_or(0)
    }

    /// Recomputes `mailbox_groups_cache` and `inbox_unread_cache` (via the
    /// clamped `inbox_unread_count` helper) and advances `sidebar_rev`.
    fn refresh_mailbox_caches(&mut self) {
        let enabled = enabled_ids(&self.backend.cfg);

        self.mailbox_groups_cache = mailbox_groups(&self.mailboxes, &enabled);
        self.inbox_unread_cache = inbox_unread_count(&self.mailboxes, &enabled);
        self.bump_sidebar_rev();
    }

    /// Bumps [`Self::sidebar_rev`] so [`crate::views::sidebar::SidebarView`]
    /// rebuilds its cached row model.
    pub(crate) fn bump_sidebar_rev(&mut self) {
        self.sidebar_rev = self.sidebar_rev.wrapping_add(1);
    }

    /// Bumps [`Self::list_rev`] so [`crate::views::message_list::MessageListView`]
    /// rebuilds its cached row metadata and item sizes.
    fn bump_list_rev(&mut self) {
        self.list_rev = self.list_rev.wrapping_add(1);
    }

    /// Directly replaces the body of `r`, bumping `body_content_rev[r]` (so all
    /// cached render variants for `r` are bypassed) and bumping `body_req_gen`
    /// when `r` is currently focused (invalidating any in-flight `load_body`).
    pub fn set_body(&mut self, r: MsgRef, body: EmailBody) {
        let rev = self.body_content_rev.entry(r.clone()).or_insert(0);

        *rev = rev.wrapping_add(1);

        if self.focus_ref().as_ref() == Some(&r) {
            self.body_req_gen = self.body_req_gen.wrapping_add(1);
        }

        self.body = Some((r, Arc::new(body)));
        self.body_gen = self.body_gen.wrapping_add(1);
    }

    /// Clears the loaded body, cancels pending warming, and advances
    /// [`Self::body_gen`] and [`Self::body_req_gen`].
    pub fn clear_body(&mut self) {
        self.body = None;
        self.body_gen = self.body_gen.wrapping_add(1);
        self.body_req_gen = self.body_req_gen.wrapping_add(1);
        self.warm_task = None;
    }

    /// Cancels any in-flight background body prefetch and speculative warming.
    fn cancel_prefetch(&mut self) {
        self.prefetch_gen = self.prefetch_gen.wrapping_add(1);
        self.prefetch_task = None;
        self.warm_task = None;
    }

    /// Returns the summary for `r` from `self.emails` first, falling back to the
    /// local store only when absent.
    fn email_summary(&self, r: &MsgRef) -> Option<EmailSummary> {
        self.emails
            .iter()
            .find(|e| e.msg_ref() == *r)
            .cloned()
            .or_else(|| {
                self.backend
                    .store
                    .email(&r.account_id, &r.id)
                    .ok()
                    .flatten()
            })
    }

    /// Refreshes [`Self::focused_email`] from `self.emails`, falling back to the
    /// local store only when the focused message is absent from `self.emails`.
    fn refresh_focused_email(&mut self) {
        self.focused_email = self.focus_ref().and_then(|r| self.email_summary(&r));
    }

    /// Refreshes [`Self::focused_classification`] directly from the store
    /// (returning both applied and unapplied classifications).
    fn refresh_focused_classification(&mut self) {
        self.focused_classification = self.focus_ref().and_then(|r| {
            self.backend
                .store
                .classification(&r.account_id, &r.id)
                .ok()
                .flatten()
        });
    }

    /// Runs what an accepted [`Confirm`] asked for.
    pub fn accept(&mut self, what: Accept, cx: &mut Context<Self>) {
        match what {
            Accept::Action(a) => self.dispatch(a, false, cx),
            Accept::DeleteRefs(refs) => self.delete_refs(refs, cx).detach(),
            Accept::Empty(folder) => self.empty_folder(folder, cx).detach(),
        }
    }

    /// Opens the right-click menu for a Trash or Spam row.
    pub fn open_empty_menu(
        &mut self,
        folder: Folder,
        name: String,
        x: f64,
        y: f64,
        cx: &mut Context<Self>,
    ) {
        self.menu = Some(Menu {
            x,
            y,
            kind: MenuKind::Empty { folder, name },
        });
        cx.notify();
    }

    /// Opens the message menu for a right-click on row `key`: a row outside the
    /// selection becomes the selection first, a row inside it keeps it.
    pub fn open_message_menu(&mut self, key: &str, x: f64, y: f64, cx: &mut Context<Self>) {
        if !self.selection.is_selected(key) {
            self.click_email(key, Click::Plain, cx);
        }

        self.menu = Some(Menu {
            x,
            y,
            kind: MenuKind::Messages,
        });
        cx.notify();
    }

    /// Closes the menu and runs `action` on the selection.
    pub fn menu_action(&mut self, action: Action, cx: &mut Context<Self>) {
        self.menu = None;
        self.focus_root(cx);
        self.dispatch(action, false, cx);
    }

    /// The `(account, mailbox)` pairs a folder stands for; none for Unsure and Triage.
    fn folder_members(&self, folder: &Folder) -> Vec<(String, String)> {
        match folder {
            Folder::Merged { key } => self
                .group_by_key(key)
                .map(|g| g.members)
                .unwrap_or_default(),
            Folder::Mailbox { account_id, id } => vec![(account_id.clone(), id.clone())],
            Folder::Unsure | Folder::Triage => Vec::new(),
        }
    }

    /// Closes the menu and asks before emptying its folder.
    pub fn confirm_empty(&mut self, cx: &mut Context<Self>) {
        let taken = self.menu.take();

        if taken.is_some() {
            cx.notify();
        }

        let Some(Menu {
            kind: MenuKind::Empty { folder, name },
            ..
        }) = taken
        else {
            return;
        };
        let members = self.folder_members(&folder);
        let total = self
            .mailboxes
            .iter()
            .filter(|m| {
                members
                    .iter()
                    .any(|(a, id)| *a == m.account_id && *id == m.id)
            })
            .map(|m| m.total)
            .sum();

        self.confirm = Some(empty_prompt(folder, &name, total));
        cx.notify();
    }

    /// Permanently deletes everything `folder` holds now, account by account;
    /// every account is attempted even when one fails. The ids are captured now
    /// and destroyed in turn, so a message deleted after the question was
    /// confirmed is not taken along.
    pub(crate) fn empty_folder(&mut self, folder: Folder, cx: &mut Context<Self>) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        let store = self.backend.store.clone();
        let tokio = self.tokio.clone();
        let (mut deleted, mut failures) = (0, Vec::new());
        let mut targets = Vec::new();

        for (account, mailbox) in self.folder_members(&folder) {
            match store.email_ids_in_mailbox(&account, &mailbox) {
                Ok(ids) => targets.push((account, ids)),
                Err(e) => failures.push(format!("{account}: {e}")),
            }
        }

        let accounts: Vec<String> = targets.iter().map(|(a, _)| a.clone()).collect();
        let turn = self.in_turn(
            move |rev, this, mut cx| async move {
                let (mut deleted, mut failures) = (0, Vec::new());

                for (account, ids) in targets {
                    let client_res = match this.update(&mut cx, |s, cx| s.get_client(&account, cx))
                    {
                        Ok(task) => task.await,
                        Err(_) => Err(cancelled()),
                    };
                    let result = match client_res {
                        Ok(client) => {
                            let rev_ok = this
                                .read_with(&cx, |s, _| s.same_rev(rev))
                                .unwrap_or_else(|_| Err(cancelled()));

                            match rev_ok {
                                Ok(()) => {
                                    let store = store.clone();
                                    let account = account.clone();

                                    match tokio
                                        .run(async move {
                                            actions::apply(
                                                &store,
                                                client.as_deref(),
                                                &account,
                                                &ids,
                                                actions::Action::Destroy,
                                            )
                                            .await
                                        })
                                        .await
                                    {
                                        Ok(res) => res,
                                        Err(e) => Err(e.into()),
                                    }
                                }
                                Err(e) => Err(e),
                            }
                        }
                        Err(e) => Err(e),
                    };

                    match result {
                        Ok(n) => deleted += n,
                        Err(e) => failures.push(format!("{account}: {e}")),
                    }
                }

                (deleted, failures)
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let outcome = async {
                let destroyed = turn.await;

                match destroyed {
                    Ok((n, failed)) => {
                        deleted += n;
                        failures.extend(failed);
                    }
                    Err(e) => failures.extend(accounts.iter().map(|a| format!("{a}: {e}"))),
                }

                let Ok(reload) = this.update(cx, |s, cx| {
                    s.reload_mailboxes(cx);
                    s.change_selection(|sel| *sel = Selection::default(), false, cx);
                    s.reload_list(cx)
                }) else {
                    return None;
                };

                reload.await;

                let done = format!(
                    "Permanently deleted {deleted} message{}",
                    if deleted == 1 { "" } else { "s" }
                );
                let (msg, tone) = if failures.is_empty() {
                    (done, StatusTone::Success)
                } else {
                    let tone = if deleted == 0 {
                        StatusTone::Error
                    } else {
                        StatusTone::Warning
                    };

                    (format!("{done}; failed in {}", failures.join("; ")), tone)
                };

                Some((msg, tone))
            }
            .await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                if let Some((msg, tone)) = outcome {
                    s.set_status_with_tone(msg, tone, cx);
                }
            });
        })
    }

    /// The focused message: the one the reader shows and replies go to.
    pub fn selected_ref(&self) -> Option<MsgRef> {
        self.selection.focus.as_deref().and_then(MsgRef::parse)
    }

    /// Returns the focused message reference without side effects.
    fn focus_ref(&self) -> Option<MsgRef> {
        self.selection.focus.as_deref().and_then(MsgRef::parse)
    }

    /// Every selected message, in list order.
    pub fn selected_refs(&self) -> Vec<MsgRef> {
        self.selection
            .ids
            .iter()
            .filter_map(|k| MsgRef::parse(k))
            .collect()
    }

    /// Space the list and reader can share after the sidebar folds or reopens.
    pub(crate) fn mail_width(&self, window: &Window) -> f32 {
        let sidebar = if self.sidebar_open {
            self.sidebar_width
        } else {
            0
        };
        window.viewport_size().width.as_f32() - sidebar as f32
    }

    /// Shows or hides the sidebar by hand.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.sidebar_folded = false;
        cx.notify();
    }

    /// Shows the sidebar if needed and focuses its search box.
    fn open_search(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_open {
            self.focus("search", cx);
        } else {
            self.focus_search = true;
            self.sidebar_open = true;
            self.sidebar_folded = false;
            cx.notify();
        }
    }

    /// Opens Settings in the main pane.
    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.show_settings = true;
        self.settings_openings += 1;
        cx.notify();
    }

    /// Opens the command palette overlay with a fresh opening counter.
    pub fn open_palette(&mut self, cx: &mut Context<Self>) {
        self.show_palette = true;
        self.palette_openings += 1;
        cx.notify();
    }

    /// Takes the window width in pixels. Becoming narrower than sidebar, list and
    /// [`READER_MIN`] hides the sidebar; widening past that again shows it, unless
    /// it was shown or hidden by hand in between.
    pub fn set_window_width(&mut self, width: f64, cx: &mut Context<Self>) {
        let need = self.sidebar_width + self.list_width + 12 + READER_MIN;
        let narrow = width < f64::from(need);

        if narrow == self.narrow {
            return;
        }

        self.narrow = narrow;

        if narrow && self.sidebar_open {
            self.sidebar_open = false;
            self.sidebar_folded = true;
        } else if !narrow && self.sidebar_folded {
            self.sidebar_open = true;
            self.sidebar_folded = false;
        }

        cx.notify();
    }

    /// Writes the current config to disk, reporting a failure in the toast.
    /// Does nothing in UI test mode.
    pub fn save_config(&mut self, cx: &mut Context<Self>) {
        self.refresh_mailbox_caches();
        self.bump_list_rev();

        #[cfg(test)]
        if let Some(writer) = self.config_writer.clone() {
            let result = match self.backend.config_for_save() {
                Ok(cfg) => writer(cfg).map_err(|e| e.to_string()),
                Err(_) => return,
            };

            if let Err(e) = result {
                self.set_error(format!("Could not save settings: {e}"), cx);
            }

            return;
        }

        self.save_config_with(Config::save, cx);
    }

    /// Writes the current config through `write`, reporting a failure in the
    /// toast. Does nothing in UI test mode or while a load error is recorded.
    pub(crate) fn save_config_with(
        &mut self,
        write: impl FnOnce(&Config) -> Result<()>,
        cx: &mut Context<Self>,
    ) {
        if self.backend.ui_test {
            return;
        }

        let result = match self.backend.config_for_save() {
            Ok(cfg) => write(cfg).map_err(|e| e.to_string()),
            Err(_) => return,
        };

        if let Err(e) = result {
            self.set_error(format!("Could not save settings: {e}"), cx);
        }
    }

    /// Runs a keyboard or toolbar action.
    pub fn dispatch(&mut self, action: Action, from_text_field: bool, cx: &mut Context<Self>) {
        let modal = self.composer.is_some()
            || self.show_settings
            || self.show_move_picker
            || self.show_label_picker
            || self.show_classify_picker
            || self.show_palette
            || self.confirm.is_some()
            || self.menu.is_some();

        if !modal && action == Action::Delete {
            let (destroy, trash) = self.split_trash(self.selected_refs());

            if let Some(prompt) = delete_prompt(destroy.len() + trash.len(), destroy.len()) {
                self.confirm = Some(prompt);
                cx.notify();

                return;
            }
        }

        match action {
            Action::Escape if !modal && !from_text_field && self.selection.len() > 1 => {
                self.change_selection(Selection::collapse, true, cx);
            }
            Action::Back | Action::Escape => self.close_top(cx),
            Action::Send if self.composer.is_some() => self.send(false, cx),
            Action::ToggleSidebar => self.toggle_sidebar(cx),
            _ if modal => {}
            Action::Next => self.move_focus(1, false, cx),
            Action::Prev => self.move_focus(-1, false, cx),
            Action::ExtendNext => self.move_focus(1, true, cx),
            Action::ExtendPrev => self.move_focus(-1, true, cx),
            Action::SelectAll => {
                let order = self.list_order();

                self.change_selection(|s| s.all(&order), true, cx);
            }
            Action::Open => self.focus("reader-body", cx),
            Action::Archive => self.act_on_selected(actions::Action::Archive, cx).detach(),
            Action::Delete | Action::DeleteConfirmed => self.delete_selected(cx).detach(),
            Action::Junk => self.act_on_selected(actions::Action::Junk, cx).detach(),
            Action::Reply => self.start_reply(false, cx).detach(),
            Action::ReplyAll => self.start_reply(true, cx).detach(),
            Action::Compose => self.open_composer(compose::Draft::default(), cx),
            Action::ToggleRead => self.toggle(true, cx),
            Action::ToggleFlag => self.toggle(false, cx),
            Action::Move => {
                if !self.selected_refs().is_empty() {
                    self.show_move_picker = true;
                    cx.notify();
                }
            }
            Action::Label => {
                if !self.selected_refs().is_empty() {
                    self.show_label_picker = true;
                    cx.notify();
                }
            }
            Action::Classify => {
                if !self.selected_refs().is_empty() {
                    self.show_classify_picker = true;
                    cx.notify();
                }
            }
            Action::Search => self.open_search(cx),
            Action::Sync => self.run_sync(true, cx).detach(),
            Action::CommandPalette => self.open_palette(cx),
            Action::Send => {}
        }
    }

    /// Shows `msg` in the toast with an explicit [`StatusTone`] for a few seconds.
    pub(crate) fn set_status_with_tone(
        &mut self,
        msg: impl Into<String>,
        tone: StatusTone,
        cx: &mut Context<Self>,
    ) {
        let msg = msg.into();

        self.status_is_list_load_error = false;
        self.status = msg.clone();
        self.status_tone = tone;
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST).await;

            let _ = this.update(cx, |s, cx| {
                if s.status == msg {
                    s.status.clear();
                    s.status_tone = StatusTone::Info;
                    s.status_is_list_load_error = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Shows `msg` in the toast with neutral [`StatusTone::Info`] tone.
    pub fn set_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.set_status_with_tone(msg, StatusTone::Info, cx);
    }

    /// Shows `msg` in the toast with [`StatusTone::Success`] tone.
    pub fn set_success(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.set_status_with_tone(msg, StatusTone::Success, cx);
    }

    /// Shows `msg` in the toast with [`StatusTone::Warning`] tone.
    pub fn set_warning(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.set_status_with_tone(msg, StatusTone::Warning, cx);
    }

    /// Shows `msg` in the toast with [`StatusTone::Error`] tone.
    pub fn set_error(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.set_status_with_tone(msg, StatusTone::Error, cx);
    }

    /// Shows a list-load failure toast and marks it as clearable on the next
    /// committed list recovery.
    fn set_list_load_error(&mut self, msg: String, cx: &mut Context<Self>) {
        self.set_error(msg, cx);
        self.status_is_list_load_error = true;
    }

    /// Clears `self.status` if (and only if) it currently holds a list-load error.
    fn clear_list_load_error(&mut self) {
        if self.status_is_list_load_error {
            self.status.clear();
            self.status_tone = StatusTone::Info;
            self.status_is_list_load_error = false;
        }
    }

    /// Reports a failed operation; rejected credentials drop the connection.
    fn fail(&mut self, what: &str, e: Error, cx: &mut Context<Self>) {
        match e {
            Error::NotConfigured(_) => self.set_error("Not signed in — open Settings", cx),
            Error::Auth => {
                self.backend.reset_client();
                self.cancel_prefetch();
                self.sync_live();
                self.set_error(format!("{what}: the server rejected the credentials"), cx);
            }
            e => self.set_error(format!("{what}: {e}"), cx),
        }
    }

    /// Requests keyboard focus on the element with `id`.
    pub fn focus(&mut self, id: &str, cx: &mut Context<Self>) {
        self.focus_request = Some(id.to_string());
        cx.notify();
    }

    /// Requests keyboard focus back on the root shell element.
    pub fn focus_root(&mut self, cx: &mut Context<Self>) {
        self.focus_request = Some("app".into());
        cx.notify();
    }

    /// Requests the message list to scroll the row with `key` into view.
    pub(crate) fn scroll_to_row(&mut self, key: &str, cx: &mut Context<Self>) {
        self.scroll_request = Some(key.to_string());
        cx.notify();
    }

    /// Closes the topmost of composer, settings, pickers, then leaves the search box.
    fn close_top(&mut self, cx: &mut Context<Self>) {
        if self.from_menu && self.composer.is_some() {
            self.from_menu = false;
            self.focus_root(cx);

            return;
        }

        if self.composer.is_some() {
            self.composer = None;
        } else if self.show_settings {
            self.show_settings = false;
        } else if self.show_move_picker {
            self.show_move_picker = false;
        } else if self.show_label_picker {
            self.show_label_picker = false;
        } else if self.show_classify_picker {
            self.show_classify_picker = false;
        } else if self.confirm.is_some() {
            self.confirm = None;
        } else if self.menu.is_some() {
            self.menu = None;
        } else if self.show_palette {
            self.show_palette = false;
        }

        self.focus_root(cx);
    }

    /// Moves the focus `delta` rows; `extend` grows the selection instead of replacing it.
    fn move_focus(&mut self, delta: i32, extend: bool, cx: &mut Context<Self>) {
        let order = self.list_order();

        self.change_selection(
            |s| {
                if extend {
                    s.extend(&order, delta);
                } else {
                    s.step(&order, delta);
                }
            },
            true,
            cx,
        );

        if let Some(id) = self.selection.focus.clone() {
            self.scroll_to_row(&id, cx);
        }
    }

    /// Total triage count for the active [`Self::account_scope`] (or across all
    /// enabled accounts when `account_scope` is `None`).
    pub fn triage_count_for_scope(&self) -> usize {
        match self.account_scope.as_deref() {
            Some(id) => self.triage_by_account.get(id).copied().unwrap_or(0),
            None => self.triage,
        }
    }

    /// Total unsure count for the active [`Self::account_scope`] (or across all
    /// enabled accounts when `account_scope` is `None`).
    pub fn unsure_count_for_scope(&self) -> usize {
        match self.account_scope.as_deref() {
            Some(id) => self.unsure.get(id).copied().unwrap_or(0),
            None => self.unsure.values().sum(),
        }
    }

    /// Resolves the logical [`Folder::Merged`] group owning `(account_id, mailbox_id)`
    /// by membership in [`Self::mailbox_groups`], falling back to `role:inbox` if
    /// present, else [`default_folder`].
    fn promoted_group_for_mailbox(&self, account_id: &str, mailbox_id: &str) -> Option<Folder> {
        if let Some(group) = self.mailbox_groups().iter().find(|g| {
            g.members
                .iter()
                .any(|(acc, id)| acc == account_id && id == mailbox_id)
        }) {
            return Some(Folder::Merged {
                key: group.key.clone(),
            });
        }

        if self.mailbox_groups().iter().any(|g| g.key == "role:inbox") {
            return Some(Folder::Merged {
                key: "role:inbox".into(),
            });
        }

        default_folder(&self.mailboxes, &enabled_ids(&self.backend.cfg))
    }

    /// Normalizes [`Self::account_scope`] against the enabled accounts in
    /// `self.backend.cfg`. Resets `account_scope` to `None` when at most one
    /// account is enabled or the scoped account is no longer enabled.
    pub fn normalize_account_scope(&mut self) -> bool {
        let Some(id) = self.account_scope.as_deref() else {
            return false;
        };
        let enabled = enabled_ids(&self.backend.cfg);

        if enabled.len() <= 1 || !enabled.iter().any(|a| a == id) {
            self.account_scope = None;
            true
        } else {
            false
        }
    }

    /// Selects a folder, leaving search, resetting [`Self::list_filter`] when
    /// switching to a different folder, and syncing [`Self::account_scope`].
    pub fn select_mailbox(&mut self, folder: Folder, cx: &mut Context<Self>) {
        if self.selected_mailbox.as_ref() != Some(&folder) {
            self.list_filter = ListFilter::All;
        }

        match &folder {
            Folder::Mailbox { account_id, .. } => {
                let enabled = enabled_ids(&self.backend.cfg);

                if enabled.len() > 1 && enabled.iter().any(|a| a == account_id) {
                    self.account_scope = Some(account_id.clone());
                } else {
                    self.account_scope = None;
                }
            }
            Folder::Merged { .. } | Folder::Triage | Folder::Unsure => {
                self.normalize_account_scope();
            }
        }

        self.selected_mailbox = Some(folder);
        self.search_query.clear();
        self.search_replace_rev = self.search_replace_rev.wrapping_add(1);
        self.list_limit = PAGE;
        self.bump_list_rev();
        self.bump_sidebar_rev();
        self.cancel_prefetch();
        self.change_selection(|s| *s = Selection::default(), true, cx);
        self.reload_list(cx).detach();
    }

    /// Switches [`Self::list_filter`] to `filter`, resetting to the first page
    /// and reloading asynchronously when changed. No-op when unchanged.
    pub fn set_list_filter(&mut self, filter: ListFilter, cx: &mut Context<Self>) {
        if self.list_filter == filter {
            return;
        }

        self.list_filter = filter;
        self.list_limit = PAGE;
        self.bump_list_rev();
        cx.notify();
        self.reload_list(cx).detach();
    }

    /// Toggles the unread-only message list filter (`Unread <-> All`).
    pub fn toggle_unread_only(&mut self, cx: &mut Context<Self>) {
        let next = if self.list_filter == ListFilter::Unread {
            ListFilter::All
        } else {
            ListFilter::Unread
        };

        self.set_list_filter(next, cx);
    }

    /// Toggles the flagged-only message list filter (`Flagged <-> All`).
    pub fn toggle_flagged_only(&mut self, cx: &mut Context<Self>) {
        let next = if self.list_filter == ListFilter::Flagged {
            ListFilter::All
        } else {
            ListFilter::Flagged
        };

        self.set_list_filter(next, cx);
    }

    /// Sets [`Self::account_scope`] (`None` for All Accounts or `Some(id)` for
    /// one enabled account in multi-account mode), promoting any single-account
    /// [`Folder::Mailbox`] that no longer matches the new scope to its logical
    /// [`Folder::Merged`] group.
    pub fn set_account_scope(&mut self, scope: Option<String>, cx: &mut Context<Self>) {
        let enabled = enabled_ids(&self.backend.cfg);
        let target = if enabled.len() > 1 {
            scope.filter(|id| !id.trim().is_empty() && enabled.iter().any(|a| a == id))
        } else {
            None
        };
        let next_mailbox = if enabled.len() > 1 {
            match &self.selected_mailbox {
                Some(Folder::Mailbox { account_id, id })
                    if target.as_deref() != Some(account_id.as_str()) =>
                {
                    self.promoted_group_for_mailbox(account_id, id)
                }
                other => other.clone(),
            }
        } else {
            self.selected_mailbox.clone()
        };

        if self.account_scope == target && self.selected_mailbox == next_mailbox {
            return;
        }

        self.account_scope = target;
        self.selected_mailbox = next_mailbox;
        self.list_limit = PAGE;
        self.bump_list_rev();
        self.bump_sidebar_rev();
        self.cancel_prefetch();
        self.change_selection(|s| *s = Selection::default(), true, cx);
        self.reload_list(cx).detach();
    }

    /// Clears the active search immediately without waiting for the debounce timer,
    /// bumping [`Self::search_replace_rev`] so a focused search field updates too.
    pub fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search_query.clear();
        self.search_replace_rev = self.search_replace_rev.wrapping_add(1);
        self.list_limit = PAGE;
        self.bump_list_rev();
        cx.notify();
        self.reload_list(cx).detach();
    }

    /// Shows the next page of the current list.
    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        self.list_limit += PAGE;
        self.reload_list(cx).detach();
    }

    /// Search box input, applied after a 100 ms pause.
    pub fn search_input(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_query = query.clone();
        self.list_limit = PAGE;
        self.bump_list_rev();
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;

            let reload = this.update(cx, |s, cx| {
                (s.search_query == query).then(|| s.reload_list(cx))
            });

            if let Ok(Some(task)) = reload {
                task.await;
            }
        })
        .detach();
    }

    /// The keys of the rows on screen, in order.
    pub(crate) fn list_order(&self) -> Vec<String> {
        self.emails.iter().map(row_key).collect()
    }

    /// A click on the row with this key.
    pub fn click_email(&mut self, key: &str, kind: Click, cx: &mut Context<Self>) {
        let order = self.list_order();

        self.change_selection(|s| s.click(&order, key, kind), true, cx);
    }

    /// Applies `edit` to the selection. Increments `user_selection_rev` only when
    /// `user_initiated` is true and `self.selection` actually changed. When the
    /// focused message changes, loads its body and marks it read after a second.
    fn change_selection(
        &mut self,
        edit: impl FnOnce(&mut Selection),
        user_initiated: bool,
        cx: &mut Context<Self>,
    ) {
        let before_sel = self.selection.clone();
        let before = before_sel.focus.clone();

        edit(&mut self.selection);

        if user_initiated && self.selection != before_sel {
            self.user_selection_rev = self.user_selection_rev.wrapping_add(1);
        }

        cx.notify();

        let after = self.selection.focus.clone();

        if before == after {
            return;
        }

        self.cancel_prefetch();
        self.read_timer_gen = self.read_timer_gen.wrapping_add(1);
        self.refresh_focused_email();
        self.refresh_focused_classification();

        let focus = after.as_deref().and_then(MsgRef::parse);

        self.allow_remote = focus.as_ref().is_some_and(|r| self.remote_trusted(r));
        self.clear_body();
        self.body_error = None;

        if let Some(r) = focus {
            self.load_body(r.clone(), cx).detach();
            self.mark_read_later(r, cx).detach();
        }
    }

    /// True when the policy lets the sender of the message load remote content.
    fn remote_trusted(&self, r: &MsgRef) -> bool {
        let from = self
            .emails
            .iter()
            .find(|e| e.msg_ref() == *r)
            .and_then(|e| e.from.first().map(|a| a.email.clone()))
            .or_else(|| {
                self.backend
                    .store
                    .email(&r.account_id, &r.id)
                    .ok()
                    .flatten()
                    .and_then(|e| e.from.first().map(|a| a.email.clone()))
            })
            .unwrap_or_default();

        state::remote_allowed(&self.backend.cfg, &from)
    }

    /// Adds `domain` to the trusted senders, saves, and loads remote content now.
    pub fn trust_domain(&mut self, domain: &str, cx: &mut Context<Self>) {
        let domain = domain.to_lowercase();

        if !self.backend.cfg.trusted_senders.contains(&domain) {
            self.backend.cfg.trusted_senders.push(domain);
        }

        self.save_config(cx);
        self.allow_remote = true;
        cx.notify();
    }

    /// The body of a message, connecting to its account's server when it is not cached.
    fn body_for(&mut self, r: MsgRef, cx: &mut Context<Self>) -> Task<Result<EmailBody>> {
        match self.backend.store.body(&r.account_id, &r.id) {
            Ok(Some(body)) => return Task::ready(Ok(body)),
            Ok(None) if self.backend.ui_test => return Task::ready(Err(Error::NotFound(r.id))),
            Err(e) => return Task::ready(Err(e)),
            Ok(None) => {}
        }

        let tokio = self.tokio.clone();
        let store = self.backend.store.clone();
        let cached = self.backend.clients.get(&r.account_id).cloned();

        cx.spawn(async move |this, cx| {
            let first = {
                let store = store.clone();
                let r = r.clone();

                tokio
                    .run(async move {
                        body::fetch_body(&store, cached.as_deref(), &r.account_id, &r.id).await
                    })
                    .await?
            };

            match first {
                Err(Error::NotFound(_)) => {
                    let client_task = this
                        .update(cx, |s, cx| s.get_client(&r.account_id, cx))
                        .map_err(|_| Error::Other("window closed".into()))?;
                    let client = client_task.await?;

                    tokio
                        .run(async move {
                            body::fetch_body(&store, client.as_deref(), &r.account_id, &r.id).await
                        })
                        .await?
                }
                other => other,
            }
        })
    }

    /// Loads the body of `r` and pre-renders its active policy variant off-thread,
    /// committing into `AppState` and `RenderCache` only when the 4-part delivery
    /// guard (`body_req_gen`, `focus_ref`, `conn_rev`, `content_rev`) still matches.
    pub(crate) fn load_body(&mut self, r: MsgRef, cx: &mut Context<Self>) -> Task<()> {
        self.body_req_gen = self.body_req_gen.wrapping_add(1);

        let req_gen = self.body_req_gen;
        let conn_rev = self.backend.conn_rev;
        let start_content_rev = self.content_rev(&r);
        let captured_reader_mode = self.reader_mode;
        let captured_allow_remote = self.allow_remote;
        let cache_key = RenderCacheKey {
            msg_ref: r.clone(),
            content_rev: start_content_rev,
            reader_mode: captured_reader_mode,
            allow_remote: captured_allow_remote,
        };
        let already_rendered = self
            .render_cache
            .lock()
            .ok()
            .is_some_and(|c| c.contains(&cache_key));
        let store = self.backend.store.clone();
        let ui_test = self.backend.ui_test;
        let cached_client = self.backend.clients.get(&r.account_id).cloned();
        let tokio = self.tokio.clone();
        #[cfg(test)]
        let worker_cleans = self.worker_render_cleans.clone();
        #[cfg(test)]
        let gate = self.body_load_gate.as_ref().and_then(|hook| {
            hook(BodyLoadKind::Primary {
                req_gen,
                content_rev: start_content_rev,
                msg_ref: r.clone(),
            })
        });

        cx.spawn(async move |this, cx| {
            let local_store = store.clone();
            let local_ref = r.clone();
            #[cfg(test)]
            let local_cleans = worker_cleans.clone();
            let local_result = cx
                .background_executor()
                .spawn(async move {
                    match local_store.body(&local_ref.account_id, &local_ref.id) {
                        Ok(Some(body)) => {
                            let rendered = if already_rendered {
                                None
                            } else {
                                #[cfg(test)]
                                let val = {
                                    let (v, cleans) =
                                        posto_core::html::count_cleans_on_thread(|| {
                                            resolve_body(
                                                Some(&body),
                                                None,
                                                captured_reader_mode,
                                                captured_allow_remote,
                                            )
                                        });
                                    local_cleans.fetch_add(cleans, Ordering::SeqCst);
                                    v
                                };
                                #[cfg(not(test))]
                                let val = resolve_body(
                                    Some(&body),
                                    None,
                                    captured_reader_mode,
                                    captured_allow_remote,
                                );

                                Some(val)
                            };

                            Ok(Some((body, rendered)))
                        }
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    }
                })
                .await;

            let outcome = match local_result {
                Ok(Some((body, rendered))) => Ok((body, rendered, false)),
                Ok(None) if ui_test => Err(Error::NotFound(r.id.clone())),
                Err(e) => Err(e),
                Ok(None) => {
                    let first = {
                        let store = store.clone();
                        let r = r.clone();

                        match tokio
                            .run(async move {
                                body::fetch_body(
                                    &store,
                                    cached_client.as_deref(),
                                    &r.account_id,
                                    &r.id,
                                )
                                .await
                            })
                            .await
                        {
                            Ok(res) => res,
                            Err(e) => Err(e.into()),
                        }
                    };
                    let fetched = match first {
                        Err(Error::NotFound(_)) => {
                            match this.update(cx, |s, cx| s.get_client(&r.account_id, cx)) {
                                Ok(client_task) => match client_task.await {
                                    Ok(client) => {
                                        let store = store.clone();
                                        let r = r.clone();

                                        match tokio
                                            .run(async move {
                                                body::fetch_body(
                                                    &store,
                                                    client.as_deref(),
                                                    &r.account_id,
                                                    &r.id,
                                                )
                                                .await
                                            })
                                            .await
                                        {
                                            Ok(res) => res,
                                            Err(e) => Err(e.into()),
                                        }
                                    }
                                    Err(e) => Err(e),
                                },
                                Err(_) => Err(Error::Other("window closed".into())),
                            }
                        }
                        other => other,
                    };

                    match fetched {
                        Ok(body) => {
                            #[cfg(test)]
                            let net_cleans = worker_cleans.clone();
                            let (body, rendered) = cx
                                .background_executor()
                                .spawn(async move {
                                    #[cfg(test)]
                                    let val = {
                                        let (v, cleans) =
                                            posto_core::html::count_cleans_on_thread(|| {
                                                resolve_body(
                                                    Some(&body),
                                                    None,
                                                    captured_reader_mode,
                                                    captured_allow_remote,
                                                )
                                            });
                                        net_cleans.fetch_add(cleans, Ordering::SeqCst);
                                        v
                                    };
                                    #[cfg(not(test))]
                                    let val = resolve_body(
                                        Some(&body),
                                        None,
                                        captured_reader_mode,
                                        captured_allow_remote,
                                    );

                                    (body, Some(val))
                                })
                                .await;

                            Ok((body, rendered, true))
                        }
                        Err(e) => Err(e),
                    }
                }
            };

            #[cfg(test)]
            let outcome = if let Some(action) = gate {
                if let Some(entered) = action.entered {
                    let _ = entered.send(());
                }

                match action.release.await {
                    Ok(Some(err)) => Err(Error::Other(err)),
                    _ => outcome,
                }
            } else {
                outcome
            };

            let _ = this.update(cx, |s, cx| {
                if s.body_req_gen != req_gen
                    || s.focus_ref().as_ref() != Some(&r)
                    || s.same_rev(conn_rev).is_err()
                    || s.content_rev(&r) != start_content_rev
                {
                    return;
                }

                match outcome {
                    Ok((body, rendered, from_network)) => {
                        let final_content_rev = if from_network
                            && s.render_cache
                                .lock()
                                .ok()
                                .is_some_and(|c| c.has_msg_at_rev(&r, start_content_rev))
                        {
                            let next = start_content_rev.wrapping_add(1);

                            s.body_content_rev.insert(r.clone(), next);
                            next
                        } else {
                            start_content_rev
                        };

                        if let Some(rendered_val) = rendered
                            && let Ok(mut cache) = s.render_cache.lock()
                        {
                            cache.insert(
                                RenderCacheKey {
                                    msg_ref: r.clone(),
                                    content_rev: final_content_rev,
                                    reader_mode: captured_reader_mode,
                                    allow_remote: captured_allow_remote,
                                },
                                rendered_val,
                            );
                        }

                        s.body = Some((r.clone(), Arc::new(body)));
                        s.body_gen = s.body_gen.wrapping_add(1);
                        s.body_error = None;
                        s.maybe_prefetch_next(&r, cx);
                        s.schedule_warm_neighbors(&r, cx);
                    }
                    Err(Error::NotFound(_)) => {
                        s.body_error = Some("This message body is not available offline.".into());
                    }
                    Err(e) => s.body_error = Some(format!("Could not load message: {e}")),
                }

                cx.notify();
            });
        })
    }

    /// Schedules a single replaceable 25 ms-debounced background pass that
    /// speculatively pre-renders the `±1` adjacent messages into `RenderCache`
    /// without touching `body`/`body_error` or notifying the UI.
    fn schedule_warm_neighbors(&mut self, focused: &MsgRef, cx: &mut Context<Self>) {
        let targets = adjacent_targets(&self.emails, focused);

        if targets.is_empty() {
            self.warm_task = None;

            return;
        }

        let conn_rev = self.backend.conn_rev;
        let folder = self.selected_mailbox.clone();
        let list_gen = self.list_gen;
        let focused = focused.clone();
        let reader_mode = self.reader_mode;
        let focused_allow_remote = self.allow_remote;

        struct WarmWorkItem {
            key: RenderCacheKey,
            #[cfg(test)]
            gate: Option<BodyLoadGateAction>,
        }

        self.warm_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(25))
                .await;

            let Ok(Some((store, work_items))) = this.read_with(cx, |s, _| {
                if s.same_rev(conn_rev).is_err()
                    || s.selected_mailbox != folder
                    || s.list_gen != list_gen
                    || s.focus_ref().as_ref() != Some(&focused)
                    || s.reader_mode != reader_mode
                    || s.allow_remote != focused_allow_remote
                {
                    return None;
                }

                let cache = s.render_cache.lock().ok();
                let mut items = Vec::new();

                for neighbor_ref in &targets {
                    let content_rev = s.content_rev(neighbor_ref);
                    let neighbor_allow_remote = s.remote_trusted(neighbor_ref);
                    let key = RenderCacheKey {
                        msg_ref: neighbor_ref.clone(),
                        content_rev,
                        reader_mode,
                        allow_remote: neighbor_allow_remote,
                    };

                    if cache.as_ref().is_some_and(|c| c.contains(&key)) {
                        continue;
                    }

                    #[cfg(test)]
                    let gate = s.body_load_gate.as_ref().and_then(|hook| {
                        hook(BodyLoadKind::Warm {
                            msg_ref: neighbor_ref.clone(),
                            content_rev,
                            reader_mode,
                            allow_remote: neighbor_allow_remote,
                        })
                    });

                    items.push(WarmWorkItem {
                        key,
                        #[cfg(test)]
                        gate,
                    });
                }

                if items.is_empty() {
                    None
                } else {
                    Some((s.backend.store.clone(), items))
                }
            }) else {
                return;
            };

            #[cfg(test)]
            let Ok(worker_cleans) = this.read_with(cx, |s, _| s.worker_render_cleans.clone())
            else {
                return;
            };

            let rendered = cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::with_capacity(work_items.len());

                    for item in work_items {
                        let key = item.key;
                        let value = match store.body(&key.msg_ref.account_id, &key.msg_ref.id) {
                            Ok(Some(body)) => {
                                #[cfg(test)]
                                let val = {
                                    let (v, cleans) =
                                        posto_core::html::count_cleans_on_thread(|| {
                                            resolve_body(
                                                Some(&body),
                                                None,
                                                key.reader_mode,
                                                key.allow_remote,
                                            )
                                        });
                                    worker_cleans.fetch_add(cleans, Ordering::SeqCst);
                                    v
                                };
                                #[cfg(not(test))]
                                let val = resolve_body(
                                    Some(&body),
                                    None,
                                    key.reader_mode,
                                    key.allow_remote,
                                );

                                Some(val)
                            }
                            _ => None,
                        };

                        #[cfg(test)]
                        if let Some(action) = item.gate {
                            if let Some(entered) = action.entered {
                                let _ = entered.send(());
                            }
                            let _ = action.release.await;
                        }

                        if let Some(val) = value {
                            out.push((key, val));
                        }
                    }

                    out
                })
                .await;

            let _ = this.read_with(cx, |s, _| {
                if s.same_rev(conn_rev).is_err()
                    || s.selected_mailbox != folder
                    || s.list_gen != list_gen
                    || s.focus_ref().as_ref() != Some(&focused)
                    || s.reader_mode != reader_mode
                    || s.allow_remote != focused_allow_remote
                {
                    return;
                }

                if let Ok(mut cache) = s.render_cache.lock() {
                    for (key, val) in rendered {
                        if s.content_rev(&key.msg_ref) == key.content_rev
                            && s.remote_trusted(&key.msg_ref) == key.allow_remote
                        {
                            cache.insert(key, val);
                        }
                    }
                }
            });
        }));
    }

    /// Starts a read-only single-flight background fetch for the message after
    /// `focused` when it is not cached and its account already has a live client.
    fn maybe_prefetch_next(&mut self, focused: &MsgRef, cx: &mut Context<Self>) {
        if self.backend.ui_test {
            return;
        }

        let Some(next) = next_prefetch_target(&self.emails, Some(focused)) else {
            return;
        };

        if !matches!(
            self.backend.store.body(&next.account_id, &next.id),
            Ok(None)
        ) {
            return;
        }

        let Some(client) = self.backend.clients.get(&next.account_id).cloned() else {
            return;
        };

        let rev = self.backend.conn_rev;

        self.prefetch_gen = self.prefetch_gen.wrapping_add(1);

        let generation = self.prefetch_gen;
        let folder = self.selected_mailbox.clone();
        let list_gen = self.list_gen;
        let focused = focused.clone();
        let next_id = next.id.clone();
        let tokio = self.tokio.clone();

        self.prefetch_task = Some(cx.spawn(async move |this, cx| {
            let result = tokio.run(async move { client.body(&next_id).await }).await;

            let _ = this.update(cx, |s, _| {
                s.commit_prefetch(rev, generation, &folder, list_gen, &focused, &next, result);
            });
        }));
    }

    /// Commits a background prefetch result into the store only if every captured
    /// guard still matches the current state.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_prefetch(
        &mut self,
        rev: u64,
        generation: u64,
        folder: &Option<Folder>,
        list_gen: u64,
        focused: &MsgRef,
        next: &MsgRef,
        result: std::result::Result<Result<Option<EmailBody>>, Panicked>,
    ) {
        if self.prefetch_gen == generation {
            self.prefetch_task = None;
        }

        if self.same_rev(rev).is_err()
            || self.prefetch_gen != generation
            || self.selected_mailbox != *folder
            || self.list_gen != list_gen
            || self.focus_ref().as_ref() != Some(focused)
            || next_prefetch_target(&self.emails, Some(focused)).as_ref() != Some(next)
        {
            return;
        }

        match result {
            Ok(Ok(Some(body))) => {
                if let Err(e) = self.backend.store.put_body(&next.account_id, &body) {
                    tracing::debug!(
                        account = %next.account_id,
                        email = %next.id,
                        error = %e,
                        "prefetch store write failed"
                    );
                }
            }
            Ok(Ok(None)) => {
                tracing::debug!(
                    account = %next.account_id,
                    email = %next.id,
                    "prefetch returned no body"
                );
            }
            Ok(Err(e)) => {
                tracing::debug!(
                    account = %next.account_id,
                    email = %next.id,
                    error = %e,
                    "prefetch failed"
                );
            }
            Err(e) => {
                tracing::debug!(
                    account = %next.account_id,
                    email = %next.id,
                    error = %e,
                    "prefetch task panicked"
                );
            }
        }
    }

    /// Marks `r` as read after one second if it is still focused, unread, and
    /// no newer focus change or explicit mark-unread has cancelled this timer.
    fn mark_read_later(&mut self, r: MsgRef, cx: &mut Context<Self>) -> Task<()> {
        self.read_timer_gen = self.read_timer_gen.wrapping_add(1);
        let timer_gen = self.read_timer_gen;

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;

            let mark = this.update(cx, |s, cx| {
                if s.read_timer_gen != timer_gen || s.focus_ref().as_ref() != Some(&r) {
                    return None;
                }

                let unread = s.email_summary(&r).is_some_and(|e| e.is_unread());

                unread
                    .then(|| s.apply_local(std::slice::from_ref(&r), actions::Action::MarkRead, cx))
            });

            if let Ok(Some(task)) = mark
                && task.await.is_ok()
            {
                let _ = this.update(cx, |s, cx| s.refresh_row(&r, cx));
            }
        })
    }

    /// The server connection of `account_id`; sets the "not signed in" banner as a side
    /// effect when it has no credentials.
    pub fn get_client(
        &mut self,
        account_id: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Option<Arc<Connection>>>> {
        let task = self.client(account_id, cx);

        cx.spawn(async move |this, cx| {
            let result = task.await;

            if matches!(result, Err(Error::NotConfigured(_))) {
                let _ = this.update(cx, |s, cx| {
                    if !s.needs_token {
                        s.needs_token = true;
                        cx.notify();
                    }
                });
            }

            result
        })
    }

    /// Applies `action` synchronously to `refs` on the local store and queues
    /// pushes; callers only invoke this for non-`Destroy` actions.
    fn apply_local_sync(
        &mut self,
        refs: &[MsgRef],
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Result<usize> {
        let mut applied = 0;

        for (account, ids) in group_by_account(refs) {
            applied += self.apply_one_account_local(&account, &ids, action.clone(), cx)?;
        }

        Ok(applied)
    }

    /// Applies `action` to the server and store, account by account, and re-reads
    /// the mailbox badges.
    pub(crate) fn apply_local(
        &mut self,
        refs: &[MsgRef],
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize>> {
        if action != actions::Action::Destroy {
            return Task::ready(self.apply_local_sync(refs, action, cx));
        }

        let groups = group_by_account(refs);

        cx.spawn(async move |this, cx| {
            let mut applied = 0;

            for (account, ids) in groups {
                let task = this
                    .update(cx, |s, cx| {
                        s.apply_one_account(&account, &ids, action.clone(), cx)
                    })
                    .map_err(|_| Error::Other("window closed".into()))?;

                applied += task.await?;
            }

            Ok(applied)
        })
    }

    /// Synchronous optimistic path of [`Self::apply_one_account`]: holds the
    /// reconcile gate across `actions::apply_local`, badge reload, and queue
    /// insertion with `sync_live`.
    fn apply_one_account_local(
        &mut self,
        account: &str,
        ids: &[String],
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Result<usize> {
        let gate = self.gate.clone();
        let _guard = gate.lock().unwrap_or_else(|e| e.into_inner());
        let pending = actions::apply_local(&self.backend.store, account, ids, action)?;

        self.reload_mailboxes(cx);

        if !pending.ids.is_empty() {
            let rev = self.backend.conn_rev;

            self.enqueue(
                Job::Push(Queued {
                    rev,
                    pending: pending.clone(),
                }),
                cx,
            );
        }

        Ok(pending.mirrored)
    }

    /// Applies `action` to `ids` of one `account` and returns how many emails the
    /// core reports as changed. Everything but [`actions::Action::Destroy`] changes
    /// the store and the badges at once ([`actions::apply_local`]) and queues the
    /// push for the worker: this path makes no connection and awaits nothing.
    /// `Destroy` goes to the server first, as before; its callers put it in turn
    /// with [`Self::in_turn`].
    fn apply_one_account(
        &mut self,
        account: &str,
        ids: &[String],
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize>> {
        if action != actions::Action::Destroy {
            return Task::ready(self.apply_one_account_local(account, ids, action, cx));
        }

        let store = self.backend.store.clone();
        let tokio = self.tokio.clone();
        let account = account.to_string();
        let ids = ids.to_vec();

        cx.spawn(async move |this, cx| {
            let client_task = this
                .update(cx, |s, cx| s.get_client(&account, cx))
                .map_err(|_| Error::Other("window closed".into()))?;
            let client = client_task.await?;
            let applied = tokio
                .run(async move {
                    actions::apply(&store, client.as_deref(), &account, &ids, action).await
                })
                .await?;

            let _ = this.update(cx, |s, cx| s.reload_mailboxes(cx));

            applied
        })
    }

    /// True when a push still waiting in the queue holds `id` of `account`.
    pub fn queued(&self, account: &str, id: &str) -> bool {
        self.jobs.iter().any(|job| {
            matches!(job, Job::Push(q)
                if q.pending.account == account && q.pending.ids.iter().any(|i| i == id))
        })
    }

    /// True when `id` of `account` is owed to the server: [`Self::queued`], or
    /// being sent now.
    pub fn owed(&self, account: &str, id: &str) -> bool {
        self.queued(account, id)
            || self.in_flight.as_ref().is_some_and(|q| {
                q.pending.account == account && q.pending.ids.iter().any(|i| i == id)
            })
    }

    /// True when a push for `account` is waiting in the queue.
    fn account_queued(&self, account: &str) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(job, Job::Push(q) if q.pending.account == account))
    }

    /// Puts `job` at the back of the queue and starts the worker unless it runs.
    pub(crate) fn enqueue(&mut self, job: Job, cx: &mut Context<Self>) {
        self.jobs.push_back(job);
        self.sync_live();

        if !self.draining {
            self.draining = true;
            self.drain_jobs(cx).detach();
        }
    }

    /// `Err` when the settings changed (`conn_rev`) since `rev`. A job holds
    /// targets captured under `rev`, and must never send them through a
    /// connection made for newer settings (an account replaced under the same
    /// slug): call this right after every `get_client(..).await`, before any
    /// server write.
    fn same_rev(&self, rev: u64) -> Result<()> {
        if self.backend.conn_rev == rev {
            Ok(())
        } else {
            Err(cancelled())
        }
    }

    /// Queues `work` behind everything queued so far and waits for its result.
    /// The targets it acts on are captured by the caller now, with the
    /// connection revision `rev` that `work` receives; if the settings changed
    /// by the time the job runs, `work` does not run and this returns
    /// [`cancelled`].
    ///
    /// Code that runs inside a job never awaits `in_turn`: a job that awaits a job
    /// queued after it waits forever.
    fn in_turn<T, F, Fut>(&mut self, work: F, cx: &mut Context<Self>) -> Task<Result<T>>
    where
        T: 'static,
        F: FnOnce(u64, WeakEntity<Self>, AsyncApp) -> Fut + 'static,
        Fut: Future<Output = T> + 'static,
    {
        let rev = self.backend.conn_rev;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let weak = cx.weak_entity();
        let async_cx = cx.to_async();

        self.enqueue(
            Job::Run(Box::pin(async move {
                let check = weak
                    .read_with(&async_cx, |s, _| s.same_rev(rev))
                    .unwrap_or_else(|_| Err(cancelled()));
                let outcome = match check {
                    Ok(()) => Ok(work(rev, weak, async_cx).await),
                    Err(e) => Err(e),
                };

                let _ = tx.send(outcome);
            })),
            cx,
        );

        cx.spawn(async move |_, _| rx.await.unwrap_or_else(|_| Err(cancelled())))
    }

    /// Polls until no action holds `busy`. Only a spawned task calls it, never
    /// the worker.
    fn busy_settled(&mut self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while this.read_with(cx, |s, _| s.busy).unwrap_or(false) {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
        })
    }

    /// Runs the queued jobs one at a time, oldest first, until none is left.
    fn drain_jobs(&mut self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |s, _| {
                    let job = s.jobs.pop_front();

                    match &job {
                        Some(Job::Push(q)) => {
                            s.in_flight = Some(q.clone());
                            s.sync_live();
                        }
                        Some(Job::Run(_)) => {
                            s.sync_live();
                        }
                        None => {
                            s.draining = false;
                        }
                    }

                    job
                });
                let Ok(Some(job)) = next else {
                    break;
                };

                match job {
                    Job::Push(q) => {
                        let outcome = match this.update(cx, |s, cx| s.send_queued(q, cx)) {
                            Ok(task) => task.await,
                            Err(_) => break,
                        };
                        let report_task = this.update(cx, |s, cx| {
                            s.in_flight = None;
                            s.sync_live();

                            // Spawned: the worker moves on at once.
                            outcome.map(|o| s.report(o, cx))
                        });

                        if let Ok(Some(task)) = report_task {
                            task.detach();
                        }
                    }
                    Job::Run(work) => work.await,
                }
            }

            let _ = this.update(cx, |s, _| {
                s.draining = false;
            });
        })
    }

    /// Sends one queued push and, when it is the account's last one queued,
    /// settles the account's stale rows and counts from the server. `None`: nothing
    /// to report.
    fn send_queued(
        &mut self,
        q: Queued,
        cx: &mut Context<Self>,
    ) -> Task<Option<Result<Vec<String>>>> {
        let tokio = self.tokio.clone();
        let gate = self.gate.clone();
        let live = self.live.clone();

        cx.spawn(async move |this, cx| {
            let p = q.pending;
            let rev = q.rev;
            let not_sent = || {
                Some(Err(Error::Other(
                    "not sent: the account settings changed".into(),
                )))
            };
            let stale_rev = |this: &WeakEntity<Self>, cx: &AsyncApp| {
                this.read_with(cx, |s, _| s.backend.conn_rev != rev)
                    .unwrap_or(true)
            };

            if stale_rev(&this, cx) {
                return not_sent();
            }

            let client_task = match this.update(cx, |s, cx| s.get_client(&p.account, cx)) {
                Ok(task) => task,
                Err(_) => return None,
            };
            let client = match client_task.await {
                Ok(Some(c)) => c,
                // UI test mode: the local change stays.
                Ok(None) => return None,
                // The marks stay; the next sync reconciles.
                Err(e) => return Some(Err(e)),
            };

            // The settings changed while connecting.
            if stale_rev(&this, cx) {
                return not_sent();
            }

            let pushed = {
                let client = client.clone();
                let pending = p.clone();

                match tokio
                    .run(async move { actions::push(&client, &pending).await })
                    .await
                {
                    Ok(res) => res,
                    Err(e) => Err(e.into()),
                }
            };

            // A burst is settled once, by its last push. `queued` (not `owed`) lets
            // this push's own ids, already popped, be settled.
            let should_reconcile = this
                .read_with(cx, |s, _| !s.account_queued(&p.account))
                .unwrap_or(false);

            if should_reconcile {
                let Ok(store) = this.read_with(cx, |s, _| s.backend.store.clone()) else {
                    return Some(pushed);
                };
                let account = p.account.clone();
                let account_check = account.clone();
                let left_alone = move |id: &str| {
                    let Ok(l) = live.lock() else {
                        return true;
                    };

                    l.conn_rev != rev || l.queued(&account_check, id)
                };
                let reconciled = tokio
                    .run(Gated::new(gate, async move {
                        actions::reconcile(&store, &client, &account, left_alone).await
                    }))
                    .await;

                if !matches!(reconciled, Ok(Ok(_))) {
                    tracing::warn!("reconcile after a push failed");
                }
            }

            Some(pushed)
        })
    }

    /// Shows what a push came to, once the action that queued it has finished its
    /// own reload and toast.
    fn report(&mut self, outcome: Result<Vec<String>>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let Ok(settled) = this.update(cx, |s, cx| s.busy_settled(cx)) else {
                return;
            };

            settled.await;

            let Ok(reload) = this.update(cx, |s, cx| {
                s.reload_mailboxes(cx);
                s.reload_list(cx)
            }) else {
                return;
            };

            reload.await;

            let _ = this.update(cx, |s, cx| match outcome {
                Ok(refused) if refused.is_empty() => {}
                Ok(refused) => {
                    let n = refused.len();

                    s.set_error(
                        format!(
                            "The server refused {n} message{}",
                            if n == 1 { "" } else { "s" }
                        ),
                        cx,
                    );
                }
                Err(e) => s.fail("Action failed", e, cx),
            });
        })
    }

    /// Replaces the visible row of `r` in place without scheduling a reload.
    /// Returns true if any displayed row or focused summary was updated.
    fn refresh_row_in_place(&mut self, r: &MsgRef) -> bool {
        let Ok(Some(fresh)) = self.backend.store.email(&r.account_id, &r.id) else {
            return false;
        };
        let mut changed = false;

        if let Some(row) = self.emails.iter_mut().find(|e| e.msg_ref() == *r) {
            *row = fresh.clone();
            self.bump_list_rev();
            changed = true;
        }

        if self.focus_ref().as_ref() == Some(r) {
            self.focused_email = Some(fresh);
            self.refresh_focused_classification();
            changed = true;
        }

        changed
    }

    /// Finalises one or more in-place row refreshes: if an async `reload_list`
    /// is in flight, invalidates it and starts a replacement reload so the stale
    /// pre-mutation snapshot cannot overwrite the updated row while loading
    /// still settles; otherwise notifies if anything changed.
    fn finish_row_refresh(&mut self, changed: bool, cx: &mut Context<Self>) {
        if self.list_loading {
            self.reload_list(cx).detach();
        } else if changed {
            cx.notify();
        }
    }

    /// Replaces the visible row of a message with its current state and
    /// invalidates/replaces any in-flight list reload that could overwrite it.
    fn refresh_row(&mut self, r: &MsgRef, cx: &mut Context<Self>) {
        let changed = self.refresh_row_in_place(r);

        self.finish_row_refresh(changed, cx);
    }

    /// Re-reads every account's cached sending identities and masked emails in a
    /// single WAL read snapshot.
    pub fn reload_identities(&mut self, cx: &mut Context<Self>) {
        let accounts: Vec<String> = self
            .backend
            .cfg
            .accounts
            .iter()
            .map(|a| a.id.clone())
            .collect();

        match self.backend.store.identities_and_masked_for(&accounts) {
            Ok((identities, masked)) => {
                self.identities = identities.into_iter().collect();
                self.masked = masked.into_iter().collect();
                cx.notify();
            }
            Err(e) => self.fail("Could not read identities", e, cx),
        }
    }

    /// The mailbox group with `key` among the enabled accounts' current mailboxes.
    fn group_by_key(&self, key: &str) -> Option<MailboxGroup> {
        self.mailbox_groups_cache
            .iter()
            .find(|g| g.key == key)
            .cloned()
    }

    /// Shows or hides the per-account members of the group with `key`.
    pub fn toggle_expanded(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }

        self.bump_sidebar_rev();
        cx.notify();
    }

    /// Re-reads the mailbox list, unsure counts, and triage count of every enabled
    /// account in a single WAL read snapshot; selects a default folder when none
    /// is selected or the selection is gone.
    pub fn reload_mailboxes(&mut self, cx: &mut Context<Self>) {
        let accounts = enabled_ids(&self.backend.cfg);
        let unsure_mailbox = self.backend.cfg.classify.unsure_mailbox.clone();
        let snap = match self
            .backend
            .store
            .sidebar_snapshot(&accounts, &unsure_mailbox)
        {
            Ok(snap) => snap,
            Err(e) => return self.set_error(format!("Could not read mailboxes: {e}"), cx),
        };
        let all = snap.mailboxes;
        let groups = mailbox_groups(&all, &accounts);

        if !self
            .selected_mailbox
            .as_ref()
            .is_some_and(|f| folder_exists_in(f, &all, &groups))
        {
            let next = default_folder(&all, &accounts);

            if next != self.selected_mailbox {
                self.selected_mailbox = next;
            }
        }

        let unsure: BTreeMap<String, usize> = snap.unsure.into_iter().collect();
        let triage_by_account: BTreeMap<String, usize> = snap.triage.into_iter().collect();
        let triage: usize = triage_by_account.values().sum();

        self.mailboxes = all;
        self.mailbox_groups_cache = groups;
        self.inbox_unread_cache = inbox_unread_count(&self.mailboxes, &accounts);
        self.unsure = unsure;
        self.triage_by_account = triage_by_account;
        self.triage = triage;
        self.normalize_account_scope();
        self.bump_list_rev();
        self.bump_sidebar_rev();
        cx.notify();
    }

    /// Refreshes unsure and triage counts in a single WAL read snapshot.
    fn reload_sidebar_counts(&mut self, cx: &mut Context<Self>) {
        let accounts = enabled_ids(&self.backend.cfg);
        let unsure_mailbox = self.backend.cfg.classify.unsure_mailbox.clone();
        let snap = match self
            .backend
            .store
            .sidebar_snapshot(&accounts, &unsure_mailbox)
        {
            Ok(snap) => snap,
            Err(e) => return self.set_error(format!("Could not read counts: {e}"), cx),
        };
        let unsure: BTreeMap<String, usize> = snap.unsure.into_iter().collect();
        let triage_by_account: BTreeMap<String, usize> = snap.triage.into_iter().collect();
        let triage: usize = triage_by_account.values().sum();
        let mut changed = false;

        if self.unsure != unsure {
            self.unsure = unsure;
            changed = true;
        }

        if self.triage != triage || self.triage_by_account != triage_by_account {
            self.triage = triage;
            self.triage_by_account = triage_by_account;
            self.bump_list_rev();
            changed = true;
        }

        if changed {
            self.bump_sidebar_rev();
            cx.notify();
        }
    }

    /// Re-reads the unapplied classification of every listed message. An applied
    /// one is left out: the user may have edited its labels since.
    fn reload_classified(&mut self, cx: &mut Context<Self>) {
        let refs: Vec<MsgRef> = self.emails.iter().map(EmailSummary::msg_ref).collect();

        match self.backend.store.classifications_for(&refs) {
            Ok(rows) => {
                self.classified = rows
                    .into_iter()
                    .filter(|c| !c.applied)
                    .map(|c| {
                        let key = MsgRef::new(&c.account_id, &c.email_id).to_string();

                        (key, (c.effective_tray().to_string(), c.unsure))
                    })
                    .collect();
                self.bump_list_rev();
                self.refresh_focused_classification();
                cx.notify();
            }
            Err(e) => self.set_error(format!("Could not read classifications: {e}"), cx),
        }
    }

    /// Captures the active query identity from `selected_mailbox`, `search_query`,
    /// `list_filter`, and `account_scope`.
    fn current_list_query(&self) -> ListQueryIdentity {
        ListQueryIdentity {
            folder: self.selected_mailbox.clone(),
            query: self.search_query.trim().to_string(),
            list_filter: self.list_filter,
            account_scope: self.account_scope.clone(),
        }
    }

    /// Allocates the next `list_gen` and cancels in-flight body prefetch/warming.
    /// Shared by both async [`Self::reload_list`] and [`Self::reload_list_sync`].
    fn begin_list_load(&mut self) -> (u64, ListQueryIdentity) {
        self.list_gen = self.list_gen.wrapping_add(1);
        self.cancel_prefetch();

        (self.list_gen, self.current_list_query())
    }

    /// Reloads the active query (search, else the selected folder) off-thread on
    /// GPUI's background executor.
    pub fn reload_list(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let task = self.reload_list_outcome(cx);

        cx.spawn(async move |_, _| {
            let _ = task.await;
        })
    }

    /// Reloads the active query off-thread, returning `Some(generation)` only when
    /// `generation` actually committed, else `None`.
    fn reload_list_outcome(&mut self, cx: &mut Context<Self>) -> Task<Option<u64>> {
        let (generation, identity) = self.begin_list_load();
        let query_changed = self.displayed_query.as_ref() != Some(&identity);

        self.list_loading = true;

        if query_changed {
            self.emails.clear();
            self.classified.clear();
            self.has_more = false;
            self.bump_list_rev();
            self.bump_sidebar_rev();
        }

        cx.notify();

        let store = self.backend.store.clone();
        let cfg = self.backend.cfg.clone();
        let limit = self.list_limit;
        let members = match &identity.folder {
            Some(Folder::Merged { key }) => self
                .group_by_key(key)
                .map(|g| g.members)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let accounts = enabled_ids(&cfg);
        let unsure_mailbox = cfg.classify.unsure_mailbox.clone();
        #[cfg(test)]
        let gate = self
            .list_load_gate
            .as_ref()
            .and_then(|hook| hook(generation, &identity));
        let bg_identity = identity.clone();
        let bg_task = cx.background_executor().spawn(async move {
            let loaded = query_list(
                &store,
                &bg_identity.query,
                bg_identity.folder.as_ref(),
                &members,
                &accounts,
                &unsure_mailbox,
                bg_identity.list_filter.to_email_filter(),
                bg_identity.account_scope.as_deref(),
                limit,
            )
            .map(|list| {
                // Before blocked senders are removed: a full page may still have more behind it.
                let has_more = list.len() >= limit as usize;
                let emails: Vec<EmailSummary> = list
                    .into_iter()
                    .filter(|e| {
                        !e.from
                            .iter()
                            .any(|a| state::sender_blocked(&cfg.blocked_senders, &a.email))
                    })
                    .filter(|e| cfg.account(&e.account_id).is_some_and(|a| a.enabled))
                    .collect();
                let refs: Vec<MsgRef> = emails.iter().map(EmailSummary::msg_ref).collect();
                let classified = store.classifications_for(&refs).map(|rows| {
                    rows.into_iter()
                        .filter(|c| !c.applied)
                        .map(|c| {
                            let key = MsgRef::new(&c.account_id, &c.email_id).to_string();

                            (key, (c.effective_tray().to_string(), c.unsure))
                        })
                        .collect::<HashMap<String, (String, bool)>>()
                });

                (emails, classified, has_more)
            });

            #[cfg(test)]
            let loaded = if let Some(action) = gate {
                if let Some(entered) = action.entered {
                    let _ = entered.send(());
                }

                match action.release.await {
                    Ok(Some(err)) => Err(Error::Other(err)),
                    _ => loaded,
                }
            } else {
                loaded
            };

            loaded
        });

        cx.spawn(async move |this, cx| {
            let loaded = bg_task.await;

            this.update(cx, |s, cx| {
                if s.list_gen != generation
                    || s.search_query.trim() != identity.query
                    || s.selected_mailbox != identity.folder
                    || s.list_filter != identity.list_filter
                    || s.account_scope != identity.account_scope
                {
                    return None;
                }

                s.list_loading = false;

                match loaded {
                    Ok((emails, classified_res, has_more)) => {
                        s.clear_list_load_error();
                        s.has_more = has_more;
                        s.emails = emails;
                        s.displayed_query = Some(identity);
                        s.bump_list_rev();
                        s.refresh_focused_email();

                        match classified_res {
                            Ok(classified) => {
                                s.classified = classified;
                                s.refresh_focused_classification();
                            }
                            Err(e) => {
                                s.set_error(format!("Could not read classifications: {e}"), cx);
                            }
                        }

                        s.drop_disabled_accounts_from_selection(cx);
                        cx.notify();

                        Some(generation)
                    }
                    Err(e) => {
                        s.set_list_load_error(format!("Could not load messages: {e}"), cx);

                        None
                    }
                }
            })
            .ok()
            .flatten()
        })
    }

    /// Synchronous list reload used ONLY by [`Self::settle_selection_now`] after
    /// an optimistic local action so selection advances immediately while still
    /// bumping `list_gen` and cancelling prefetch/warming via [`Self::begin_list_load`].
    fn reload_list_sync(&mut self, cx: &mut Context<Self>) {
        let (generation, identity) = self.begin_list_load();
        let limit = self.list_limit;
        let members = match &identity.folder {
            Some(Folder::Merged { key }) => self
                .group_by_key(key)
                .map(|g| g.members)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let accounts = enabled_ids(&self.backend.cfg);
        let unsure_mailbox = self.backend.cfg.classify.unsure_mailbox.clone();
        let loaded = query_list(
            &self.backend.store,
            &identity.query,
            identity.folder.as_ref(),
            &members,
            &accounts,
            &unsure_mailbox,
            identity.list_filter.to_email_filter(),
            identity.account_scope.as_deref(),
            limit,
        );

        if self.list_gen != generation
            || self.search_query.trim() != identity.query
            || self.selected_mailbox != identity.folder
            || self.list_filter != identity.list_filter
            || self.account_scope != identity.account_scope
        {
            return;
        }

        self.list_loading = false;

        match loaded {
            Ok(list) => {
                self.clear_list_load_error();
                // Before blocked senders are removed: a full page may still have more behind it.
                self.has_more = list.len() >= limit as usize;
                self.emails = list
                    .into_iter()
                    .filter(|e| !self.backend.is_blocked(e))
                    .filter(|e| {
                        self.backend
                            .cfg
                            .account(&e.account_id)
                            .is_some_and(|a| a.enabled)
                    })
                    .collect();
                self.displayed_query = Some(identity);
                self.bump_list_rev();
                self.refresh_focused_email();
                self.reload_classified(cx);
                self.drop_disabled_accounts_from_selection(cx);
                cx.notify();
            }
            Err(e) => self.set_list_load_error(format!("Could not load messages: {e}"), cx),
        }
    }

    /// Forgets selected messages whose account is disabled or gone, so the reader,
    /// reply and bulk actions never act on mail that is no longer shown.
    fn drop_disabled_accounts_from_selection(&mut self, cx: &mut Context<Self>) {
        let shown: Vec<String> = self
            .selection
            .ids
            .iter()
            .filter(|k| {
                MsgRef::parse(k).is_some_and(|r| {
                    self.backend
                        .cfg
                        .account(&r.account_id)
                        .is_some_and(|a| a.enabled)
                })
            })
            .cloned()
            .collect();

        self.change_selection(|s| s.retain(&shown), false, cx);
    }

    /// Splits `refs` into those already in Trash (to delete permanently) and the
    /// rest (to move to Trash). A lookup error counts as "not in Trash".
    fn split_trash(&self, refs: Vec<MsgRef>) -> (Vec<MsgRef>, Vec<MsgRef>) {
        refs.into_iter().partition(|r| {
            actions::in_trash(&self.backend.store, &r.account_id, &r.id).unwrap_or(false)
        })
    }

    /// Deletes the selection: messages in Trash permanently, the rest into Trash.
    fn delete_selected(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let refs = self.selected_refs();

        self.delete_refs(refs, cx)
    }

    /// Deletes explicit `refs`: messages in Trash permanently, the rest into Trash,
    /// without altering focus/selection unless a focused row leaves the list.
    fn delete_refs(&mut self, refs: Vec<MsgRef>, cx: &mut Context<Self>) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        let (destroy, trash) = self.split_trash(refs);
        let (d, t) = (destroy.len(), trash.len());

        if d + t == 0 {
            self.busy = false;

            return Task::ready(());
        }

        let (old_index, had_selection) = self.selection_snapshot();
        let done = match (d, t) {
            (d, 0) => format!("Permanently deleted {d}"),
            (0, t) => format!(
                "Moved {t} message{} to Trash",
                if t == 1 { "" } else { "s" }
            ),
            (d, t) => format!("Permanently deleted {d}, moved {t} to Trash"),
        };

        if let Err(e) = self.apply_local_sync(&trash, actions::Action::Delete, cx) {
            self.busy = false;
            self.fail("Action failed", e, cx);

            return Task::ready(());
        }

        if destroy.is_empty() {
            let result = self.settle_selection_now(old_index, had_selection, Ok(()), cx);

            self.busy = false;

            match result {
                Ok(()) => self.set_success(done, cx),
                Err(e) => self.fail("Action failed", e, cx),
            }

            return Task::ready(());
        }

        let store = self.backend.store.clone();
        let tokio = self.tokio.clone();
        let turn = self.in_turn(
            move |rev, this, mut cx| async move {
                for (account, ids) in group_by_account(&destroy) {
                    let client_task = this
                        .update(&mut cx, |s, cx| s.get_client(&account, cx))
                        .map_err(|_| cancelled())?;
                    let client = client_task.await?;

                    this.read_with(&cx, |s, _| s.same_rev(rev))
                        .unwrap_or_else(|_| Err(cancelled()))?;

                    let store = store.clone();
                    let account = account.clone();

                    tokio
                        .run(async move {
                            actions::apply(
                                &store,
                                client.as_deref(),
                                &account,
                                &ids,
                                actions::Action::Destroy,
                            )
                            .await
                        })
                        .await??;

                    let _ = this.update(&mut cx, |s, cx| s.reload_mailboxes(cx));
                }

                Ok::<(), Error>(())
            },
            cx,
        );
        let settled = self.settle_selection(
            async move {
                turn.await??;

                Ok(())
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let result = settled.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                match result {
                    Ok(()) => s.set_success(done, cx),
                    Err(e) => s.fail("Action failed", e, cx),
                }
            });
        })
    }

    /// Applies `action` to every selected email.
    fn act_on_selected(&mut self, action: actions::Action, cx: &mut Context<Self>) -> Task<()> {
        let refs = self.selected_refs();

        self.act_on_refs(refs, action, cx)
    }

    /// Applies `action` to explicit `refs` with a completion toast.
    fn act_on_refs(
        &mut self,
        refs: Vec<MsgRef>,
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        if refs.is_empty() {
            self.busy = false;

            return Task::ready(());
        }

        let n = refs.len();
        let s = if n == 1 { "" } else { "s" };
        let done = match &action {
            actions::Action::Archive => format!("Archived {n} message{s}"),
            actions::Action::Junk => format!("Marked {n} message{s} as junk"),
            _ => format!("Moved {n} message{s}"),
        };
        let task = self.act_on_emails(&refs, action, cx);

        cx.spawn(async move |this, cx| {
            let result = task.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                match result {
                    Ok(()) => s.set_success(done, cx),
                    Err(e) => s.fail("Action failed", e, cx),
                }
            });
        })
    }

    /// Applies `action` to `refs`, reloads the list, and drops the ones that left it from the
    /// selection. If that empties the selection, the row at the old focus's position takes over.
    pub(crate) fn act_on_emails(
        &mut self,
        refs: &[MsgRef],
        action: actions::Action,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if action != actions::Action::Destroy {
            let (old_index, had_selection) = self.selection_snapshot();
            let applied = self.apply_local_sync(refs, action, cx).map(|_| ());

            return Task::ready(self.settle_selection_now(old_index, had_selection, applied, cx));
        }

        let change = self.apply_local(refs, action, cx);
        let settled = self.settle_selection(change, cx);

        cx.spawn(async move |_, _| settled.await.map(|_| ()))
    }

    /// Captures the focused row's current list index and whether any row is selected.
    fn selection_snapshot(&self) -> (Option<usize>, bool) {
        let old_index = self
            .selection
            .focus
            .as_ref()
            .and_then(|f| self.emails.iter().position(|e| row_key(e) == *f));

        (old_index, !self.selection.is_empty())
    }

    /// Reloads counts, list, and selection immediately after a synchronous change.
    fn settle_selection_now<T>(
        &mut self,
        old_index: Option<usize>,
        had_selection: bool,
        result: Result<T>,
        cx: &mut Context<Self>,
    ) -> Result<T> {
        let done = result?;

        self.reload_sidebar_counts(cx);
        self.reload_list_sync(cx);
        self.restore_selection(old_index, had_selection, cx);

        Ok(done)
    }

    /// Restores the selection after a list reload, falling back to `old_index`.
    fn restore_selection(
        &mut self,
        old_index: Option<usize>,
        had_selection: bool,
        cx: &mut Context<Self>,
    ) {
        let order = self.list_order();

        self.change_selection(|s| s.retain(&order), false, cx);

        if had_selection && self.selection.is_empty() {
            let next = old_index
                .and_then(|i| order.get(i).or(order.last()))
                .cloned();

            if let Some(next) = next {
                self.scroll_to_row(&next, cx);
                let order = self.list_order();

                self.change_selection(|s| s.click(&order, &next, Click::Plain), false, cx);
            }
        }
    }

    /// Runs `change`, then reloads the list and fixes the selection as described
    /// at [`Self::act_on_emails`]; hands back what `change` returned.
    ///
    /// Restores selection ONLY when the reload it started actually committed AND
    /// neither `selected_mailbox` nor `user_selection_rev` changed while it was
    /// in flight.
    pub(crate) fn settle_selection<T: 'static>(
        &mut self,
        change: impl Future<Output = Result<T>> + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let (old_index, had_selection) = self.selection_snapshot();
        let origin_folder = self.selected_mailbox.clone();
        let origin_user_sel_rev = self.user_selection_rev;

        cx.spawn(async move |this, cx| {
            let done = change.await?;

            if let Ok((origin_gen, reload)) = this.update(cx, |s, cx| {
                s.reload_sidebar_counts(cx);
                let task = s.reload_list_outcome(cx);

                (s.list_gen, task)
            }) {
                let outcome = reload.await;

                let _ = this.update(cx, |s, cx| {
                    if outcome == Some(origin_gen)
                        && s.selected_mailbox == origin_folder
                        && s.user_selection_rev == origin_user_sel_rev
                    {
                        s.restore_selection(old_index, had_selection, cx);
                    }
                });
            }

            Ok(done)
        })
    }

    /// The display name of account `id`.
    fn account_name(&self, id: &str) -> String {
        self.backend
            .cfg
            .account(id)
            .map_or(id, Account::display_name)
            .to_string()
    }

    /// Display names of account ids, in order.
    fn account_names(&self, ids: &[String]) -> Vec<String> {
        ids.iter().map(|id| self.account_name(id)).collect()
    }

    /// Applies each `(account, email ids, action)` on its own: a failing account
    /// does not stop the others and is recorded in the outcome.
    fn apply_to_accounts(
        &mut self,
        jobs: Vec<(String, Vec<String>, actions::Action)>,
        cx: &mut Context<Self>,
    ) -> Task<GroupOutcome> {
        if jobs
            .iter()
            .all(|(_, _, action)| *action != actions::Action::Destroy)
        {
            let mut outcome = GroupOutcome::default();

            for (account, ids, action) in jobs {
                outcome.attempted += ids.len();

                match self.apply_one_account_local(&account, &ids, action, cx) {
                    Ok(n) => outcome.applied += n,
                    Err(e) => {
                        if matches!(e, Error::Auth) {
                            self.backend.reset_client();
                            self.cancel_prefetch();
                            self.sync_live();
                        }

                        outcome
                            .failures
                            .push((self.account_name(&account), e.to_string()));
                    }
                }
            }

            return Task::ready(outcome);
        }

        cx.spawn(async move |this, cx| {
            let mut outcome = GroupOutcome::default();

            for (account, ids, action) in jobs {
                outcome.attempted += ids.len();

                let Ok(task) =
                    this.update(cx, |s, cx| s.apply_one_account(&account, &ids, action, cx))
                else {
                    break;
                };

                match task.await {
                    Ok(n) => outcome.applied += n,
                    Err(e) => {
                        let name = this
                            .update(cx, |s, _| {
                                if matches!(e, Error::Auth) {
                                    s.backend.reset_client();
                                    s.cancel_prefetch();
                                    s.sync_live();
                                }

                                s.account_name(&account)
                            })
                            .unwrap_or(account);

                        outcome.failures.push((name, e.to_string()));
                    }
                }
            }

            outcome
        })
    }

    /// The group `key` and the selected messages, unless nothing is selected or
    /// the group is gone.
    fn group_selection(&self, key: &str) -> Option<(MailboxGroup, Vec<MsgRef>)> {
        let refs = self.selected_refs();

        if refs.is_empty() {
            return None;
        }

        Some((self.group_by_key(key)?, refs))
    }

    /// Toggles the group `key` on every selected message and keeps the picker
    /// open (see [`Self::label_group`]).
    pub fn toggle_label(&mut self, key: String, cx: &mut Context<Self>) {
        self.label_group(key, cx).detach();
    }

    /// Adds the group `key` to the selected messages unless every message that can
    /// take it has it, in which case it is removed from them; ignored while
    /// another action is pending. Each account is handled on its own, through its
    /// first member (add) or all its members (remove). The picker closes only when
    /// the selection ends up empty.
    pub fn label_group(&mut self, key: String, cx: &mut Context<Self>) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        let Some((group, refs)) = self.group_selection(&key) else {
            self.busy = false;

            return Task::ready(());
        };
        let picked = selected_emails(&self.emails, &self.selection);
        let intent = label_intent(&picked, &group.members);
        let removable = label_removable(&picked, &group.members);

        if intent == Some(false) && !removable {
            self.busy = false;
            self.set_warning("A message must keep at least one label.", cx);

            return Task::ready(());
        }

        let add = intent.unwrap_or(true);
        let (targets, missing) =
            member_targets(&group.members, &refs, &enabled_ids(&self.backend.cfg));
        let jobs = targets
            .into_iter()
            .map(|(account, first, ids)| {
                let patch = if add {
                    (vec![first], vec![])
                } else {
                    let all = account_members(&group.members, &account);

                    (vec![], all.map(String::from).collect())
                };

                (
                    account,
                    ids,
                    actions::Action::PatchMailboxes {
                        add: patch.0,
                        remove: patch.1,
                    },
                )
            })
            .collect();
        let verb = if add {
            "Labelled"
        } else {
            "Removed label from"
        };
        let apply_task = self.apply_to_accounts(jobs, cx);
        let settled = self.settle_selection(async move { Ok(apply_task.await) }, cx);
        let total = refs.len();
        let group_name = group.name;

        cx.spawn(async move |this, cx| {
            let result = settled.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                match result {
                    Ok(o) => {
                        let missing_names = s.account_names(&missing);
                        let tone = action_toast_tone(o.applied, total, &missing_names, &o.failures);

                        s.set_status_with_tone(
                            action_toast(
                                verb,
                                o.applied,
                                total,
                                o.attempted,
                                &missing_names,
                                &o.failures,
                                &group_name,
                            ),
                            tone,
                            cx,
                        );
                    }
                    Err(e) => s.fail("Action failed", e, cx),
                }

                if s.selected_refs().is_empty() {
                    s.show_label_picker = false;
                    s.focus_root(cx);
                }
            });
        })
    }

    /// Moves the selected emails to the group `key` and closes the picker.
    pub fn move_selected(&mut self, key: String, cx: &mut Context<Self>) {
        self.show_move_picker = false;
        self.focus_root(cx);
        self.move_to_group(key, cx).detach();
    }

    /// Moves each selected email to the first member of the group `key` in its own
    /// account. Accounts without a member are named in the toast, never given one;
    /// a refusing account does not stop the others.
    pub fn move_to_group(&mut self, key: String, cx: &mut Context<Self>) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        let Some((group, refs)) = self.group_selection(&key) else {
            self.busy = false;

            return Task::ready(());
        };
        let (targets, missing) =
            member_targets(&group.members, &refs, &enabled_ids(&self.backend.cfg));
        let jobs = targets
            .into_iter()
            .map(|(account, mailbox_id, ids)| (account, ids, actions::Action::Move { mailbox_id }))
            .collect();
        let apply_task = self.apply_to_accounts(jobs, cx);
        let settled = self.settle_selection(async move { Ok(apply_task.await) }, cx);
        let total = refs.len();
        let group_name = group.name;

        cx.spawn(async move |this, cx| {
            let result = settled.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                match result {
                    Ok(o) => {
                        let missing_names = s.account_names(&missing);
                        let tone = action_toast_tone(o.applied, total, &missing_names, &o.failures);

                        s.set_status_with_tone(
                            action_toast(
                                "Moved",
                                o.applied,
                                total,
                                o.attempted,
                                &missing_names,
                                &o.failures,
                                &group_name,
                            ),
                            tone,
                            cx,
                        );
                    }
                    Err(e) => s.fail("Action failed", e, cx),
                }
            });
        })
    }

    /// Files every selected email under `tray` by the user's decision and closes
    /// the picker. Without a connection for an account, its messages change on
    /// this device only.
    pub fn classify_selected(&mut self, tray: Tray, cx: &mut Context<Self>) {
        self.show_classify_picker = false;
        self.focus_root(cx);

        if self.busy {
            return;
        }

        self.busy = true;

        let refs = self.selected_refs();

        if refs.is_empty() {
            self.busy = false;

            return;
        }

        let b = self.backend.clone();
        let (refs_for_turn, b_for_turn, tray_for_turn) = (refs.clone(), b.clone(), tray.clone());
        let turn = self.in_turn(
            move |rev, this, mut cx| async move {
                let mut clients: HashMap<String, Arc<Connection>> = HashMap::new();

                for (account, _) in group_by_account(&refs_for_turn) {
                    if let Ok(task) = this.update(&mut cx, |s, cx| s.get_client(&account, cx))
                        && let Ok(Ok(Some(client))) = Ok::<_, ()>(task.await)
                    {
                        clients.insert(account, client);
                    }
                }

                let rev_ok = this
                    .read_with(&cx, |s, _| s.same_rev(rev))
                    .unwrap_or_else(|_| Err(cancelled()));

                if rev_ok.is_err() {
                    return ((0, Some(cancelled())), clients);
                }

                let done = match this.update(&mut cx, |s, cx| {
                    s.correct_refs(
                        b_for_turn,
                        clients.clone(),
                        refs_for_turn,
                        tray_for_turn,
                        cx,
                    )
                }) {
                    Ok(task) => task.await,
                    Err(_) => (0, Some(cancelled())),
                };

                (done, clients)
            },
            cx,
        );
        let settled = self.settle_selection(async move { Ok(turn.await) }, cx);

        cx.spawn(async move |this, cx| {
            let outcome = settled.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                let turn = match outcome {
                    Ok(turn) => turn,
                    Err(e) => return s.fail("Action failed", e, cx),
                };
                let (filed, first_error, clients) = match turn {
                    Ok(((filed, first_error), clients)) => (filed, first_error, clients),
                    Err(e) => (0, Some(e), HashMap::new()),
                };

                if let Some(e) = first_error {
                    return s.fail("Classify failed", e, cx);
                }

                let plural = if filed == 1 { "" } else { "s" };
                let offline =
                    !b.ui_test && refs.iter().any(|r| !clients.contains_key(&r.account_id));

                let msg = format!(
                    "Filed {filed} message{plural} under {}{}",
                    tray_label(&b.cfg, &tray),
                    if offline {
                        " (no connection: not yet sent to the server)"
                    } else {
                        ""
                    }
                );

                if offline {
                    s.set_warning(msg, cx);
                } else {
                    s.set_success(msg, cx);
                }
            });
        })
        .detach();
    }

    /// Files each of `refs` under `tray` with [`classify::correct`] and keeps the
    /// sidebar in step: the badges follow the moves and a tray folder the
    /// correction created shows up, even when a later step failed. Returns how
    /// many were filed and the first error.
    pub(crate) fn correct_refs(
        &mut self,
        b: Backend,
        clients: HashMap<String, Arc<Connection>>,
        refs: Vec<MsgRef>,
        tray: Tray,
        cx: &mut Context<Self>,
    ) -> Task<(usize, Option<Error>)> {
        let tokio = self.tokio.clone();

        cx.spawn(async move |this, cx| {
            let (mut filed, mut first_error) = (0, None);

            for r in refs {
                let cfg = b.cfg.clone();
                let store = b.store.clone();
                let clients = clients.clone();
                let tray = tray.clone();
                let step = tokio
                    .run(async move { classify::correct(&cfg, &store, &clients, &r, tray).await })
                    .await;

                match step {
                    Ok(Ok(())) => filed += 1,
                    Ok(Err(e)) => {
                        first_error.get_or_insert(e);
                    }
                    Err(e) => {
                        first_error.get_or_insert(e.into());
                    }
                }
            }

            // Moves already made count even when a later step failed.
            let _ = this.update(cx, |s, cx| s.reload_mailboxes(cx));

            (filed, first_error)
        })
    }

    /// Marks every selected email read or unread, flagged or unflagged (`action`).
    pub fn mark_selected(&mut self, action: actions::Action, cx: &mut Context<Self>) {
        let refs = self.selected_refs();

        self.mark_refs(refs, action, cx);
    }

    /// Marks explicit `refs` read or unread, flagged or unflagged (`action`)
    /// without altering focus. Marking the currently focused message unread
    /// cancels any pending `mark_read_later` timer so it cannot flip back.
    fn mark_refs(&mut self, refs: Vec<MsgRef>, action: actions::Action, cx: &mut Context<Self>) {
        if self.busy || refs.is_empty() {
            return;
        }

        if matches!(action, actions::Action::MarkUnread)
            && self.focus_ref().as_ref().is_some_and(|f| refs.contains(f))
        {
            self.read_timer_gen = self.read_timer_gen.wrapping_add(1);
        }

        self.busy = true;

        let task = self.apply_local(&refs, action, cx);

        cx.spawn(async move |this, cx| {
            let result = task.await;

            let _ = this.update(cx, |s, cx| {
                s.busy = false;

                match result {
                    Ok(_) => {
                        let mut changed = false;

                        for r in &refs {
                            changed |= s.refresh_row_in_place(r);
                        }

                        s.finish_row_refresh(changed, cx);
                    }
                    Err(e) => s.fail("Action failed", e, cx),
                }
            });
        })
        .detach();
    }

    /// Applies a hovered message-row quick action (`ToggleRead`, `ToggleFlag`,
    /// `Archive`, or `Delete`) directly to the row identified by `key` without
    /// changing focus or scheduling `mark_read_later`.
    pub fn quick_action(&mut self, key: &str, action: Action, cx: &mut Context<Self>) {
        let Some(r) = MsgRef::parse(key) else {
            return;
        };

        match action {
            Action::ToggleRead => {
                let Some(email) = self.email_summary(&r) else {
                    return;
                };
                let mark = if email.is_unread() {
                    actions::Action::MarkRead
                } else {
                    actions::Action::MarkUnread
                };

                self.mark_refs(vec![r], mark, cx);
            }
            Action::ToggleFlag => {
                let Some(email) = self.email_summary(&r) else {
                    return;
                };
                let mark = if email.is_flagged() {
                    actions::Action::Unflag
                } else {
                    actions::Action::Flag
                };

                self.mark_refs(vec![r], mark, cx);
            }
            Action::Archive => {
                self.act_on_refs(vec![r], actions::Action::Archive, cx)
                    .detach();
            }
            Action::Delete => {
                let (destroy, trash) = self.split_trash(vec![r.clone()]);

                if let Some(mut prompt) = delete_prompt(destroy.len() + trash.len(), destroy.len())
                {
                    prompt.on_accept = Accept::DeleteRefs(vec![r]);
                    self.confirm = Some(prompt);
                    cx.notify();

                    return;
                }

                self.delete_refs(vec![r], cx).detach();
            }
            _ => {}
        }
    }

    /// Toggles the selected emails' read (`read`) or flagged state: if any is unread
    /// (unflagged) they all become read (flagged), else all become unread (unflagged).
    fn toggle(&mut self, read: bool, cx: &mut Context<Self>) {
        let emails: Vec<EmailSummary> = self
            .selected_refs()
            .iter()
            .filter_map(|r| self.email_summary(r))
            .collect();

        if emails.is_empty() {
            return;
        }

        self.mark_selected(
            match read {
                true if emails.iter().any(|e| e.is_unread()) => actions::Action::MarkRead,
                true => actions::Action::MarkUnread,
                false if emails.iter().any(|e| !e.is_flagged()) => actions::Action::Flag,
                false => actions::Action::Unflag,
            },
            cx,
        );
    }

    /// Opens the composer on a reply to the selected email.
    fn start_reply(&mut self, all: bool, cx: &mut Context<Self>) -> Task<()> {
        let Some(r) = self.focus_ref() else {
            return Task::ready(());
        };
        let Ok(Some(summary)) = self.backend.store.email(&r.account_id, &r.id) else {
            return Task::ready(());
        };
        let cached = self
            .body
            .as_ref()
            .filter(|(key, _)| *key == r)
            .map(|(_, body)| Arc::clone(body));
        let fetch = cached.is_none().then(|| self.body_for(r.clone(), cx));

        cx.spawn(async move |this, cx| {
            let body = match cached {
                Some(body) => body,
                None => {
                    let Some(fetch) = fetch else {
                        return;
                    };

                    match fetch.await {
                        Ok(body) => Arc::new(body),
                        Err(e) => {
                            let _ = this.update(cx, |s, cx| {
                                s.fail("Could not load the message to reply to", e, cx);
                            });

                            return;
                        }
                    }
                }
            };

            let _ = this.update(cx, |s, cx| {
                let (me, identities, masked) = s.own_addresses(&r.account_id);

                s.open_composer(
                    compose::reply(&summary, &body, &me, all, &identities, &masked),
                    cx,
                );
            });
        })
    }

    /// `account`'s configured address, sending identities and masked emails.
    fn own_addresses(&self, account: &str) -> (String, Vec<Identity>, Vec<MaskedEmail>) {
        let me = self
            .backend
            .cfg
            .account(account)
            .map(|a| a.email.clone())
            .unwrap_or_default();
        let identities = self.identities.get(account).cloned().unwrap_or_default();
        let masked = self.masked.get(account).cloned().unwrap_or_default();

        (me, identities, masked)
    }

    /// Unsubscribes from the focused email's list (see [`unsubscribe::method`]):
    /// the one-click POST, else a composer on the mailto link, else the page in
    /// the browser. UI test mode sends and opens nothing.
    pub fn unsubscribe_focused(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(r) = self.focus_ref() else {
            return Task::ready(());
        };
        let Ok(Some(summary)) = self.backend.store.email(&r.account_id, &r.id) else {
            return Task::ready(());
        };
        let Some(offer) = self
            .body
            .as_ref()
            .filter(|(key, _)| *key == r)
            .and_then(|(_, body)| body.unsubscribe.clone())
        else {
            return Task::ready(());
        };
        let (me, identities, masked) = self.own_addresses(&r.account_id);
        let sender = summary
            .from
            .first()
            .map_or_else(String::new, |a| format::who(a).to_string());
        let ui_test = self.backend.ui_test;
        let tokio = self.tokio.clone();

        match unsubscribe::method(&offer, &summary, &me, &identities, &masked) {
            Some(Method::OneClick(url)) => {
                self.set_status(format!("Unsubscribing from {sender}…"), cx);

                cx.spawn(async move |this, cx| {
                    let done = if ui_test {
                        Ok(())
                    } else {
                        match tokio
                            .run(async move { unsubscribe::one_click(&url).await })
                            .await
                        {
                            Ok(res) => res,
                            Err(e) => Err(e.into()),
                        }
                    };

                    let _ = this.update(cx, |s, cx| match done {
                        Ok(()) => s.set_success(format!("Unsubscribed from {sender}"), cx),
                        Err(e) => s.fail("Could not unsubscribe", e, cx),
                    });
                })
            }
            Some(Method::Mail(draft)) => {
                self.open_composer(*draft, cx);

                Task::ready(())
            }
            Some(Method::Web(url)) => {
                if !ui_test {
                    cx.open_url(&url);
                }

                self.set_status("Opened the unsubscribe page in the browser", cx);

                Task::ready(())
            }
            None => Task::ready(()),
        }
    }

    /// The account a new message is written from: the selected mailbox's, else the
    /// focused message's, else the default account.
    fn compose_account(&self) -> String {
        let from_folder = match self.selected_mailbox.as_ref() {
            Some(Folder::Mailbox { account_id, .. }) => Some(account_id.clone()),
            _ => None,
        };

        from_folder
            .or_else(|| self.focus_ref().map(|r| r.account_id))
            .or_else(|| {
                self.backend
                    .cfg
                    .default_account()
                    .or(self.backend.cfg.accounts.first())
                    .map(|a| a.id.clone())
            })
            .unwrap_or_default()
    }

    /// Opens the composer on `draft`; a draft without an account gets [`Self::compose_account`].
    pub fn open_composer(&mut self, mut draft: compose::Draft, cx: &mut Context<Self>) {
        if draft.account_id.is_empty() {
            draft.account_id = self.compose_account();
        }

        self.composer_to = format::addresses_text(&draft.to);
        self.composer_cc = format::addresses_text(&draft.cc);

        if self.from_menu {
            self.from_menu = false;
            self.focus_root(cx);
        }

        self.composer_openings += 1;
        self.composer = Some(draft);
        cx.notify();
    }

    /// Discards the open draft.
    pub fn close_composer(&mut self, cx: &mut Context<Self>) {
        self.from_menu = false;
        self.composer = None;
        self.focus_root(cx);
    }

    /// Sends the open draft; `archive` also archives the email it replies to.
    pub fn send(&mut self, archive: bool, cx: &mut Context<Self>) {
        if self.from_menu {
            self.from_menu = false;
            self.focus_root(cx);
        }

        self.send_draft(archive, cx).detach();
    }

    /// Submits the open draft and runs post-send reply/archive follow-ups.
    pub(crate) fn send_draft(&mut self, archive: bool, cx: &mut Context<Self>) -> Task<()> {
        if self.busy {
            return Task::ready(());
        }

        self.busy = true;

        let Some(mut draft) = self.composer.clone() else {
            self.busy = false;

            return Task::ready(());
        };

        draft.to = compose::parse_addresses(&self.composer_to);
        draft.cc = compose::parse_addresses(&self.composer_cc);

        if draft.to.is_empty() {
            self.busy = false;
            self.set_warning("Add at least one recipient.", cx);

            return Task::ready(());
        }

        let ui_test = self.backend.ui_test;
        let send_turn = (!ui_test).then(|| {
            let cfg = self.backend.cfg.clone();
            let store = self.backend.store.clone();
            let tokio = self.tokio.clone();
            let sending = draft.clone();

            self.in_turn(
                move |rev, this, mut cx| async move {
                    let client_task = this
                        .update(&mut cx, |s, cx| s.get_client(&sending.account_id, cx))
                        .map_err(|_| cancelled())?;
                    let client = client_task
                        .await?
                        .ok_or_else(|| Error::Other("no connection".into()))?;

                    this.read_with(&cx, |s, _| s.same_rev(rev))
                        .unwrap_or_else(|_| Err(cancelled()))?;

                    tokio
                        .run(async move {
                            compose::send(&cfg, &store, &client, &sending.account_id, &sending)
                                .await
                        })
                        .await?
                },
                cx,
            )
        });

        cx.spawn(async move |this, cx| {
            let result = async {
                if let Some(turn) = send_turn {
                    let sent = turn.await.and_then(|r| r);

                    if let Err(e) = sent {
                        let _ = this.update(cx, |s, cx| s.fail("Send failed", e, cx));

                        return;
                    }
                }

                let _ = this.update(cx, |s, cx| {
                    s.composer = None;
                    s.focus_root(cx);
                    s.set_success(
                        if ui_test {
                            "Sent (UI test mode)"
                        } else {
                            "Sent"
                        },
                        cx,
                    );
                });

                let replied = replied_to(&draft);
                let cross_account = draft
                    .reply_to_account_id
                    .as_deref()
                    .is_some_and(|a| a != draft.account_id);
                let this_cb = this.clone();
                let cx_cb = cx.clone();
                let toast = finish_send(
                    replied.clone(),
                    cross_account,
                    archive,
                    async move |r: &MsgRef, action| {
                        let mut async_cx = cx_cb.clone();
                        let task = this_cb
                            .update(&mut async_cx, |s, cx| {
                                s.act_on_emails(std::slice::from_ref(r), action, cx)
                            })
                            .map_err(|_| Error::Other("window closed".into()))?;
                        let res = task.await;

                        if matches!(&res, Err(Error::Auth)) {
                            let _ = this_cb.update(&mut async_cx, |s, _| {
                                s.backend.reset_client();
                                s.cancel_prefetch();
                                s.sync_live();
                            });
                        }

                        res
                    },
                )
                .await;

                if !archive && let Some(r) = &replied {
                    let settle = this.update(cx, |s, cx| {
                        if s.refresh_row_in_place(r) {
                            cx.notify();
                        }
                        s.settle_selection(Task::ready(Ok(())), cx)
                    });

                    if let Ok(task) = settle {
                        let _ = task.await;
                    }
                }

                if toast != "Sent" {
                    let _ = this.update(cx, |s, cx| s.set_warning(toast, cx));
                }
            }
            .await;

            let () = result;
            let _ = this.update(cx, |s, _| {
                s.busy = false;
            });
        })
    }

    /// Downloads an attachment of a message of `account_id` into the downloads folder.
    pub fn save_attachment(
        &mut self,
        account_id: String,
        email_id: String,
        att: Attachment,
        cx: &mut Context<Self>,
    ) {
        if self.backend.ui_test {
            self.set_warning("Preview attachments are not available.", cx);

            return;
        }

        let tokio = self.tokio.clone();

        cx.spawn(async move |this, cx| {
            let Ok(client_task) = this.update(cx, |s, cx| s.get_client(&account_id, cx)) else {
                return;
            };
            let client = match client_task.await {
                Ok(Some(client)) => client,
                Ok(None) => return,
                Err(e) => {
                    let _ = this.update(cx, |s, cx| s.fail("Download failed", e, cx));

                    return;
                }
            };
            let dir = dirs::download_dir().unwrap_or_else(posto_core::config::data_dir);
            let saved = tokio
                .run(async move { body::save_attachment(&client, &email_id, &att, &dir).await })
                .await;

            let _ = this.update(cx, |s, cx| match saved {
                Ok(Ok(path)) => s.set_success(format!("Saved to {}", path.display()), cx),
                Ok(Err(e)) => s.fail("Download failed", e, cx),
                Err(e) => s.fail("Download failed", e.into(), cx),
            });
        })
        .detach();
    }

    /// Syncs every enabled account. Manual runs report progress; background runs
    /// only new mail and errors.
    pub fn run_sync(&mut self, manual: bool, cx: &mut Context<Self>) -> Task<()> {
        if self.backend.ui_test {
            if manual {
                self.set_status("Nothing to sync in UI test mode.", cx);

                return self.classify_pass(HashMap::new(), manual, cx);
            }

            return Task::ready(());
        }

        if self.syncing {
            return Task::ready(());
        }

        self.syncing = true;
        cx.notify();

        // A cancelled pass returns quietly: a settings change calls `sync_soon`.
        let turn = self.in_turn(
            move |_, this, mut cx| async move {
                if let Ok(task) = this.update(&mut cx, |s, cx| s.sync_pass(manual, cx)) {
                    task.await;
                }
            },
            cx,
        );

        cx.spawn(async move |this, cx| {
            let _ = turn.await;

            let _ = this.update(cx, |s, cx| {
                s.syncing = false;
                cx.notify();
            });
        })
    }

    /// The sync pass `run_sync` queues: sync, settle the accounts' stale rows from
    /// the server, then classify. Runs as a job.
    fn sync_pass(&mut self, manual: bool, cx: &mut Context<Self>) -> Task<()> {
        // Set up front so a failing server is retried once per interval, not per tick.
        self.last_sync = Some(Instant::now());

        if manual {
            self.set_status("Syncing…", cx);
        }

        // Before the clients are collected: they belong to these settings.
        let rev = self.backend.conn_rev;
        let b = self.backend.clone();
        let tokio = self.tokio.clone();
        let gate = self.gate.clone();
        let live = self.live.clone();
        #[cfg(test)]
        let sync_lock_path = self.sync_lock_path.clone();

        cx.spawn(async move |this, cx| {
            let mut clients: HashMap<String, Arc<Connection>> = HashMap::new();
            let mut unreachable: HashMap<String, String> = HashMap::new();

            let Ok(client_tasks) = this.update(cx, |s, cx| {
                b.cfg
                    .accounts_enabled()
                    .map(|a| (a.id.clone(), s.get_client(&a.id, cx)))
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            let results = futures_util::future::join_all(
                client_tasks
                    .into_iter()
                    .map(|(id, task)| async move { (id, task.await) }),
            )
            .await;

            // Whatever the lookups gave: the settings they ran under are gone, and so
            // are the clients collected so far. Nothing is sent through them.
            if this
                .read_with(cx, |s, _| s.same_rev(rev).is_err())
                .unwrap_or(true)
            {
                return;
            }

            for (id, looked_up) in results {
                match looked_up {
                    Ok(Some(client)) => {
                        clients.insert(id, client);
                    }
                    // No credentials: the pass reports it for this account.
                    Ok(None) | Err(Error::NotConfigured(_)) => {}
                    Err(e) => {
                        unreachable.insert(id, e.to_string());
                    }
                }
            }

            let cfg = b.cfg.clone();
            let store = b.store.clone();
            let connected = clients.clone();
            let result = match tokio
                .run(async move {
                    #[cfg(test)]
                    if let Some(lock_path) = sync_lock_path {
                        return sync::sync_all_with_lock(&lock_path, &cfg, &store, &clients).await;
                    }

                    sync::sync_all(&cfg, &store, &clients).await
                })
                .await
            {
                Ok(res) => res,
                Err(e) => Err(e.into()),
            };
            let mut reports = match result {
                Ok(reports) => reports,
                Err(Error::Locked(_)) => {
                    if manual {
                        let _ = this.update(cx, |s, cx| s.set_warning("Sync already running", cx));
                    }

                    return;
                }
                Err(e) => {
                    let _ = this.update(cx, |s, cx| s.fail("Sync failed", e, cx));

                    return;
                }
            };

            for r in &mut reports {
                if let Some(e) = unreachable.remove(&r.account_id) {
                    r.error = Some(e);
                }
            }

            let missing_token = reports.iter().any(|r| r.error.as_deref() == Some(NO_TOKEN));
            let auth_failed = reports
                .iter()
                .any(|r| r.error.as_deref() == Some(&Error::Auth.to_string()));

            let expected_refresh_rev = match this.update(cx, |s, cx| {
                if s.needs_token != missing_token {
                    s.needs_token = missing_token;
                    cx.notify();
                }

                if auth_failed {
                    s.backend.reset_client();
                    s.cancel_prefetch();
                    s.sync_live();
                }

                if auth_failed {
                    Some(s.backend.conn_rev)
                } else if s.same_rev(rev).is_ok() {
                    Some(rev)
                } else {
                    None
                }
            }) {
                Ok(r) => r,
                Err(_) => return,
            };

            let to_reconcile: Vec<(String, Arc<Connection>)> = match this.read_with(cx, |s, _| {
                if s.same_rev(rev).is_err() {
                    return Vec::new();
                }

                connected
                    .iter()
                    .filter(|(account, _)| !s.account_queued(account))
                    .map(|(account, client)| (account.clone(), client.clone()))
                    .collect()
            }) {
                Ok(list) => list,
                Err(_) => return,
            };

            if !to_reconcile.is_empty() {
                let store = b.store.clone();
                let gate_for_reconcile = gate.clone();
                let live_for_reconcile = live.clone();
                let outcomes = tokio
                    .run(async move {
                        futures_util::future::join_all(to_reconcile.into_iter().map(
                            |(account, client)| {
                                let store = store.clone();
                                let gate = gate_for_reconcile.clone();
                                let live = live_for_reconcile.clone();
                                let account_check = account.clone();
                                let left_alone = move |id: &str| {
                                    let Ok(l) = live.lock() else {
                                        return true;
                                    };

                                    l.conn_rev != rev || l.owed(&account_check, id)
                                };

                                Gated::new(gate, async move {
                                    (
                                        account.clone(),
                                        actions::reconcile(&store, &client, &account, left_alone)
                                            .await,
                                    )
                                })
                            },
                        ))
                        .await
                    })
                    .await;

                match outcomes {
                    Ok(results) => {
                        for (account, res) in results {
                            if let Err(e) = res {
                                tracing::warn!(
                                    account = %account,
                                    error = %e,
                                    "reconcile after sync failed"
                                );
                            }
                        }
                    }
                    Err(_) => {
                        tracing::warn!("reconcile after sync failed");
                    }
                }
            }

            // Abort before committing refreshes if settings changed while reconciling.
            let Some(refresh_rev) = expected_refresh_rev else {
                return;
            };

            if this
                .read_with(cx, |s, _| s.same_rev(refresh_rev).is_err())
                .unwrap_or(true)
            {
                return;
            }

            let Ok(reload) = this.update(cx, |s, cx| {
                s.reload_mailboxes(cx);
                s.reload_identities(cx);
                s.reload_list(cx)
            }) else {
                return;
            };

            reload.await;

            let added: usize = reports.iter().map(|r| r.emails_added).sum();
            let failed = reports
                .iter()
                .any(|r| r.error.as_deref().is_some_and(|e| e != NO_TOKEN));

            if manual || added > 0 || failed {
                let summary = sync_summary(&b.cfg, &reports);
                let any_ok = reports.iter().any(|r| r.error.is_none());
                let tone = if !failed && !missing_token {
                    StatusTone::Success
                } else if failed && !any_ok && !missing_token {
                    StatusTone::Error
                } else {
                    StatusTone::Warning
                };
                let _ = this.update(cx, |s, cx| s.set_status_with_tone(summary, tone, cx));
            }

            // The awaits above may have outlasted a settings change: `connected`
            // belongs to the old settings, and the classifier writes through it.
            if this
                .read_with(cx, |s, _| s.same_rev(rev).is_err())
                .unwrap_or(true)
            {
                return;
            }

            // The sync lock is released: new inbox mail is queued and can be classified.
            if let Ok(task) = this.update(cx, |s, cx| s.classify_pass(connected, manual, cx)) {
                task.await;
            }
        })
    }

    /// Classifies what the sync queued, when any account has classification on
    /// and a TypeSafe key exists (UI test mode: always, with [`state::FakeJev`]). A
    /// failure becomes a toast; background passes stay quiet unless something was
    /// classified or went wrong.
    fn classify_pass(
        &mut self,
        clients: HashMap<String, Arc<Connection>>,
        manual: bool,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let b = self.backend.clone();

        if !b.ui_test
            && !b
                .cfg
                .accounts_enabled()
                .any(|a| b.cfg.classify_enabled_for(a))
        {
            return Task::ready(());
        }

        let tokio = self.tokio.clone();

        cx.spawn(async move |this, cx| {
            let report = if b.ui_test {
                let (cfg, store) = (b.cfg.clone(), b.store.clone());

                match tokio
                    .run(async move { state::fake_classify_pass(&cfg, &store).await })
                    .await
                {
                    Ok(Ok(report)) => report,
                    Ok(Err(e)) => {
                        let _ = this.update(cx, |s, cx| s.fail("Classification", e, cx));

                        return;
                    }
                    Err(e) => {
                        let _ = this.update(cx, |s, cx| s.fail("Classification", e.into(), cx));

                        return;
                    }
                }
            } else {
                match Secrets::typesafe_key() {
                    Ok(Some(key)) => match JevClient::new(JEV_BASE_URL, &key, &b.cfg.classify) {
                        Ok(jev) => {
                            let Ok(task) =
                                this.update(cx, |s, cx| s.run_classifier(&b, clients, jev, cx))
                            else {
                                return;
                            };

                            task.await
                        }
                        Err(e) => {
                            let _ = this.update(cx, |s, cx| s.fail("Classification", e, cx));

                            return;
                        }
                    },
                    Ok(None) => {
                        if manual {
                            let _ = this.update(cx, |s, cx| {
                                s.set_warning(
                                    "Classification is on but no TypeSafe key is set — open Settings",
                                    cx,
                                );
                            });
                        }

                        return;
                    }
                    Err(e) => {
                        let _ = this.update(cx, |s, cx| s.fail("Classification", e, cx));

                        return;
                    }
                }
            };

            if (report.classified > 0 || report.moved > 0)
                && let Ok(reload) = this.update(cx, |s, cx| {
                    s.reload_mailboxes(cx);
                    s.reload_list(cx)
                })
            {
                reload.await;
            }

            let errors: Vec<&String> = report
                .errors
                .iter()
                .filter(|e| manual || *e != ALREADY_RUNNING)
                .collect();

            let outcome = match (report.classified, errors.first()) {
                (0, None) => None,
                (0, Some(e)) => {
                    let tone = if e.as_str() == ALREADY_RUNNING {
                        StatusTone::Warning
                    } else {
                        StatusTone::Error
                    };

                    Some((format!("Classification failed: {e}"), tone))
                }
                (n, None) => Some((
                    format!("Classified {n} ({} unsure)", report.unsure),
                    StatusTone::Success,
                )),
                (n, Some(e)) => Some((
                    format!(
                        "Classified {n} ({} unsure); {} failed, first: {e}",
                        report.unsure,
                        errors.len()
                    ),
                    StatusTone::Warning,
                )),
            };

            if let Some((msg, tone)) = outcome {
                let _ = this.update(cx, |s, cx| s.set_status_with_tone(msg, tone, cx));
            }
        })
    }

    /// Runs the classifier over the queue on a worker, so a panic or a slow
    /// network never blocks the UI.
    fn run_classifier<C: Classifier + std::marker::Send + std::marker::Sync + 'static>(
        &mut self,
        b: &Backend,
        clients: HashMap<String, Arc<Connection>>,
        classifier: C,
        cx: &mut Context<Self>,
    ) -> Task<ClassifyReport> {
        let (cfg, store) = (b.cfg.clone(), b.store.clone());
        let tokio = self.tokio.clone();

        cx.spawn(async move |_, _| {
            tokio
                .run(async move { classify::run(&cfg, &store, &clients, &classifier, None).await })
                .await
                .unwrap_or_else(|e| ClassifyReport {
                    errors: vec![format!("classifier: {e}")],
                    ..ClassifyReport::default()
                })
        })
    }

    /// Syncs whenever `refresh_minutes` (re-read each tick) have passed since the last sync.
    fn refresh_loop(&mut self, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |s, cx| {
                    let minutes = s.backend.cfg.sync.refresh_minutes;
                    let ui_test = s.backend.ui_test;
                    let interval = Duration::from_secs(u64::from(minutes) * 60);
                    let due = s.last_sync.is_none_or(|last| last.elapsed() >= interval);

                    if !ui_test && minutes > 0 && due {
                        Some(s.run_sync(false, cx))
                    } else {
                        None
                    }
                });

                match next {
                    Ok(Some(task)) => task.await,
                    Ok(None) => {}
                    Err(_) => break,
                }

                cx.background_executor().timer(TICK).await;
            }
        })
    }

    /// Makes the refresh loop sync on its next tick (after settings or token changes).
    pub fn sync_soon(&mut self, cx: &mut Context<Self>) {
        self.last_sync = None;
        cx.notify();
    }

    /// Re-registers GPUI Kit's captured base bindings followed by the active
    /// keymap's bindings.
    pub fn apply_keymap(&mut self, cx: &mut Context<Self>) {
        let kit_bindings = cx
            .try_global::<KitBindings>()
            .map(|kb| kb.0.clone())
            .unwrap_or_default();
        let app_bindings = keymap_bindings(&self.keymap, cx);

        cx.clear_key_bindings();
        cx.bind_keys(kit_bindings);
        cx.bind_keys(app_bindings);
        cx.bind_keys(crate::views::layer_bindings());
        cx.notify();
    }

    /// Stores `theme` as the active Omarchy theme and applies it onto GPUI Kit.
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = Some(theme);
        crate::theme::apply(self.theme.as_ref(), cx.window_appearance(), cx);
        cx.refresh_windows();
        cx.notify();
    }

    /// Persists resized sidebar and/or message-list widths after a divider drag
    /// completes.
    pub fn set_pane_widths(
        &mut self,
        sidebar: Option<u32>,
        list: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;

        if let Some(width) = sidebar {
            let clamped = clamp_sidebar(width);

            if clamped != self.sidebar_width {
                self.sidebar_width = clamped;
                self.backend.cfg.ui.sidebar_width = clamped;
                changed = true;
            }
        }

        if let Some(width) = list {
            let clamped = clamp_list(width);

            if clamped != self.list_width {
                self.list_width = clamped;
                self.backend.cfg.ui.list_width = clamped;
                changed = true;
            }
        }

        if changed {
            self.save_config(cx);
            cx.notify();
        }
    }
}

/// Root window view holding the [`AppState`] entity, panes, focus net, and
/// top-level action dispatch.
pub struct Shell {
    /// Central application state.
    state: Entity<AppState>,
    /// Root keyboard focus handle for the `Shell` context.
    focus: FocusHandle,
    /// Sidebar view entity, present only while `sidebar_open` is true.
    sidebar: Option<Entity<crate::views::sidebar::SidebarView>>,
    /// Virtualised message-list pane entity.
    message_list: Entity<crate::views::message_list::MessageListView>,
    /// Message reader pane entity.
    reader: Entity<crate::views::reader::ReaderView>,
    /// Settings view entity, present only while `show_settings` is true.
    settings: Option<Entity<crate::views::settings::Settings>>,
    /// Opening counter value that `settings` was built for.
    settings_opening: Option<u64>,
    /// Modal composer entity, present while `composer` is `Some`.
    composer: Option<Entity<crate::views::composer::Composer>>,
    /// Opening counter value that `composer` was built for.
    composer_opening: Option<u64>,
    /// Move picker modal entity, present while `show_move_picker` is true.
    move_picker: Option<Entity<crate::views::pickers::ListPicker>>,
    /// Label picker modal entity, present while `show_label_picker` is true.
    label_picker: Option<Entity<crate::views::pickers::ListPicker>>,
    /// Classify picker modal entity, present while `show_classify_picker` is true.
    classify_picker: Option<Entity<crate::views::pickers::ListPicker>>,
    /// Command palette modal entity, present while `show_palette` is true.
    palette: Option<Entity<crate::views::palette::CommandPalette>>,
    /// Opening counter value that `palette` was built for.
    palette_opening: Option<u64>,
    /// Confirmation modal entity, present while `confirm` is `Some`.
    confirm: Option<Entity<crate::views::confirm::ConfirmView>>,
    /// Right-click context menu entity, present while `menu` is `Some`.
    context_menu: Option<Entity<crate::views::context_menu::ContextMenuView>>,
    /// Last logical window width reported to [`AppState::set_window_width`].
    last_width: Option<f64>,
    /// Last Inbox unread count reflected in the window title.
    last_window_unread: Option<i64>,
    /// Whether the first-frame log callback has been scheduled.
    first_frame_logged: bool,
    /// Live Omarchy theme file watcher, kept alive for the window's lifetime.
    _theme_watcher: Option<theme::Watcher>,
    /// Foreground task draining theme updates from `_theme_watcher`.
    _theme_task: Option<Task<()>>,
    /// Window and entity observer subscriptions.
    _subs: Vec<Subscription>,
}

impl Shell {
    /// Builds the root shell view, wires theme and window observers, starts
    /// initial loading, and gives the shell initial keyboard focus.
    pub fn new(
        state: Entity<AppState>,
        refresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let mut subs = Vec::new();

        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));
        subs.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.sync_window_width(window, cx);
        }));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.state.read(cx).theme.is_none() {
                crate::theme::apply(None, window.appearance(), cx);
                cx.notify();
            }
        }));
        subs.push(cx.on_focus_lost(window, |this, window, cx| {
            this.focus_top(window, cx);
        }));

        let (theme_path, initial_theme, theme_applied) = {
            let s = state.read(cx);

            (s.theme_path.clone(), s.theme.clone(), s.theme_applied)
        };
        let (theme_watcher, theme_task) = if let Some(path) = theme_path {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let watcher = theme::watch_at(&path, move |t| {
                let _ = tx.send(t);
            })
            .ok()
            .flatten();
            let task = cx.spawn(async move |this, cx| {
                while let Some(t) = rx.recv().await {
                    if this
                        .update(cx, |shell, cx| {
                            shell.state.update(cx, |s, cx| s.set_theme(t, cx));
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });

            (watcher, Some(task))
        } else {
            (None, None)
        };

        if !theme_applied {
            crate::theme::apply(initial_theme.as_ref(), window.appearance(), cx);
            state.update(cx, |s, _| {
                s.theme_applied = true;
            });
        }

        let initial_width = f64::from(window.viewport_size().width.as_f32());

        state.update(cx, |s, cx| {
            s.set_window_width(initial_width, cx);
            s.start(refresh, cx).detach();
        });

        let sidebar = state.read(cx).sidebar_open.then(|| {
            cx.new(|cx| crate::views::sidebar::SidebarView::new(state.clone(), window, cx))
        });
        let message_list = cx.new(|cx| {
            crate::views::message_list::MessageListView::new(state.clone(), focus.clone(), cx)
        });
        let reader = cx.new(|cx| crate::views::reader::ReaderView::new(state.clone(), cx));

        window.focus(&focus, cx);

        Self {
            state,
            focus,
            sidebar,
            message_list,
            reader,
            settings: None,
            settings_opening: None,
            composer: None,
            composer_opening: None,
            move_picker: None,
            label_picker: None,
            classify_picker: None,
            palette: None,
            palette_opening: None,
            confirm: None,
            context_menu: None,
            last_width: Some(initial_width),
            last_window_unread: None,
            first_frame_logged: false,
            _theme_watcher: theme_watcher,
            _theme_task: theme_task,
            _subs: subs,
        }
    }

    /// Returns the central [`AppState`] entity owned by this shell.
    pub fn state(&self) -> &Entity<AppState> {
        &self.state
    }

    /// Returns the mounted Settings view entity when Settings is open.
    #[cfg(test)]
    pub fn settings(&self) -> Option<Entity<crate::views::settings::Settings>> {
        self.settings.clone()
    }

    /// Returns the mounted sidebar view entity when the sidebar is open.
    #[cfg(test)]
    pub fn sidebar(&self) -> Option<Entity<crate::views::sidebar::SidebarView>> {
        self.sidebar.clone()
    }

    /// Returns the message-list view entity owned by this shell.
    #[cfg(test)]
    pub fn message_list(&self) -> Entity<crate::views::message_list::MessageListView> {
        self.message_list.clone()
    }

    /// Returns the reader view entity owned by this shell.
    #[cfg(test)]
    pub fn reader(&self) -> Entity<crate::views::reader::ReaderView> {
        self.reader.clone()
    }

    /// Returns the mounted command palette entity when the palette is open.
    #[cfg(test)]
    pub fn palette(&self) -> Option<Entity<crate::views::palette::CommandPalette>> {
        self.palette.clone()
    }

    /// Returns the mounted confirmation dialog entity when a confirm modal is open.
    #[cfg(test)]
    pub fn confirm(&self) -> Option<Entity<crate::views::confirm::ConfirmView>> {
        self.confirm.clone()
    }

    /// Forwards the current logical window width to [`AppState::set_window_width`]
    /// whenever it changes.
    fn sync_window_width(&mut self, window: &Window, cx: &mut Context<Self>) {
        let width = f64::from(window.viewport_size().width.as_f32());

        if self.last_width != Some(width) {
            self.last_width = Some(width);
            self.state.update(cx, |s, cx| s.set_window_width(width, cx));
        }
    }

    /// True when any modal overlay or popup menu is open in [`AppState`].
    fn has_open_layer(&self, cx: &App) -> bool {
        let s = self.state.read(cx);

        s.composer.is_some()
            || s.show_move_picker
            || s.show_label_picker
            || s.show_classify_picker
            || s.show_palette
            || s.confirm.is_some()
            || s.menu.is_some()
    }

    /// Returns `(container_handle, initial_target)` for the topmost open
    /// overlay layer in stacking order, if any.
    fn topmost_layer_handles(&self, cx: &App) -> Option<(FocusHandle, FocusHandle)> {
        if let Some(menu) = &self.context_menu {
            let h = menu.read(cx).focus_handle().clone();

            return Some((h.clone(), h));
        }

        if let Some(confirm) = &self.confirm {
            let h = confirm.read(cx).focus_handle().clone();

            return Some((h.clone(), h));
        }

        if let Some(picker) = &self.classify_picker {
            let p = picker.read(cx);

            return Some((p.card_focus_handle().clone(), p.filter_focus_handle(cx)));
        }

        if let Some(picker) = &self.label_picker {
            let p = picker.read(cx);

            return Some((p.card_focus_handle().clone(), p.filter_focus_handle(cx)));
        }

        if let Some(picker) = &self.move_picker {
            let p = picker.read(cx);

            return Some((p.card_focus_handle().clone(), p.filter_focus_handle(cx)));
        }

        if let Some(composer) = &self.composer {
            let c = composer.read(cx);

            return Some((c.card_focus_handle().clone(), c.focus_target(cx)));
        }

        if self.settings.is_none()
            && let Some(palette) = &self.palette
        {
            let p = palette.read(cx);

            return Some((p.card_focus_handle().clone(), p.filter_focus_handle(cx)));
        }

        None
    }

    /// True when the composer is open and no higher overlay sits above it.
    fn composer_is_topmost(&self) -> bool {
        self.composer.is_some()
            && self.move_picker.is_none()
            && self.label_picker.is_none()
            && self.classify_picker.is_none()
            && self.confirm.is_none()
            && self.context_menu.is_none()
    }

    /// Reports whether keyboard focus currently lies inside the topmost open
    /// overlay layer, or `None` when no layer is open.
    fn topmost_layer_contains_focus(&self, window: &Window, cx: &App) -> Option<bool> {
        if self.composer_is_topmost()
            && let Some(composer) = &self.composer
        {
            return Some(composer.read(cx).contains_focus(window, cx));
        }

        self.topmost_layer_handles(cx)
            .map(|(container, _)| container.contains_focused(window, cx))
    }

    /// Focuses the topmost open layer in stacking order, or the shell root
    /// when no layer is open.
    pub fn focus_top(&self, window: &mut Window, cx: &mut App) {
        if let Some((_, target)) = self.topmost_layer_handles(cx) {
            window.focus(&target, cx);
        } else {
            window.focus(&self.focus, cx);
        }
    }

    /// True when keyboard focus currently lies inside a text input control
    /// rather than directly on the shell.
    fn in_text_field(&self, window: &Window) -> bool {
        !self.focus.is_focused(window)
            && window
                .context_stack()
                .iter()
                .any(|ctx| ctx.contains("Input"))
    }

    /// Dispatches a core shortcut [`Action`] into [`AppState::dispatch`].
    fn dispatch_action(&mut self, action: Action, window: &Window, cx: &mut Context<Self>) {
        let from_text_field = self.in_text_field(window);

        self.state
            .update(cx, |s, cx| s.dispatch(action, from_text_field, cx));
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            window.on_next_frame(|_, _| {
                tracing::info!("first frame");
            });
        }

        self.sync_window_width(window, cx);

        let (
            sidebar_open,
            show_settings,
            settings_openings,
            sidebar_width,
            list_width,
            config_error,
            needs_token,
            status,
            status_tone,
            has_composer,
            composer_openings,
            show_move_picker,
            show_label_picker,
            show_classify_picker,
            show_palette,
            palette_openings,
            has_confirm,
            has_menu,
            inbox_unread,
            enabled_accounts,
            account_scope,
        ) = {
            let s = self.state.read(cx);
            let inbox_unread = s.inbox_unread_cache;
            let enabled_accounts: Vec<(String, String)> = s
                .backend
                .cfg
                .accounts_enabled()
                .map(|a| (a.id.clone(), a.display_name().to_string()))
                .collect();

            (
                s.sidebar_open,
                s.show_settings,
                s.settings_openings,
                s.sidebar_width,
                s.list_width,
                s.backend.config_error.clone(),
                s.needs_token,
                s.status.clone(),
                s.status_tone,
                s.composer.is_some(),
                s.composer_openings,
                s.show_move_picker,
                s.show_label_picker,
                s.show_classify_picker,
                s.show_palette,
                s.palette_openings,
                s.confirm.is_some(),
                s.menu.is_some(),
                inbox_unread,
                enabled_accounts,
                s.account_scope.clone(),
            )
        };

        if self.last_window_unread != Some(inbox_unread) {
            self.last_window_unread = Some(inbox_unread);
            #[cfg(not(test))]
            window.set_window_title(&window_title(inbox_unread));
        }

        if sidebar_open {
            if self.sidebar.is_none() {
                let state = self.state.clone();

                self.sidebar =
                    Some(cx.new(|cx| crate::views::sidebar::SidebarView::new(state, window, cx)));
            }
        } else {
            self.sidebar = None;
        }

        if show_settings {
            if self.settings.is_none() || self.settings_opening != Some(settings_openings) {
                let state = self.state.clone();

                self.settings =
                    Some(cx.new(|cx| crate::views::settings::Settings::new(state, window, cx)));
                self.settings_opening = Some(settings_openings);
            }
        } else {
            self.settings = None;
            self.settings_opening = None;
        }

        if has_composer {
            if self.composer.is_none() || self.composer_opening != Some(composer_openings) {
                let state = self.state.clone();

                self.composer =
                    Some(cx.new(|cx| crate::views::composer::Composer::new(state, window, cx)));
                self.composer_opening = Some(composer_openings);
            }
        } else {
            self.composer = None;
            self.composer_opening = None;
        }

        if show_move_picker {
            if self.move_picker.is_none() {
                let state = self.state.clone();

                self.move_picker =
                    Some(cx.new(|cx| {
                        crate::views::pickers::ListPicker::move_picker(state, window, cx)
                    }));
            }
        } else {
            self.move_picker = None;
        }

        if show_label_picker {
            if self.label_picker.is_none() {
                let state = self.state.clone();

                self.label_picker =
                    Some(cx.new(|cx| {
                        crate::views::pickers::ListPicker::label_picker(state, window, cx)
                    }));
            }
        } else {
            self.label_picker = None;
        }

        if show_classify_picker {
            if self.classify_picker.is_none() {
                let state = self.state.clone();

                self.classify_picker = Some(cx.new(|cx| {
                    crate::views::pickers::ListPicker::classify_picker(state, window, cx)
                }));
            }
        } else {
            self.classify_picker = None;
        }

        if has_confirm {
            if self.confirm.is_none() {
                let state = self.state.clone();

                self.confirm =
                    Some(cx.new(|cx| crate::views::confirm::ConfirmView::new(state, window, cx)));
            }
        } else {
            self.confirm = None;
        }

        if has_menu {
            if self.context_menu.is_none() {
                let state = self.state.clone();

                self.context_menu =
                    Some(cx.new(|cx| {
                        crate::views::context_menu::ContextMenuView::new(state, window, cx)
                    }));
            }
        } else {
            self.context_menu = None;
        }

        if show_palette {
            if self.palette.is_none() || self.palette_opening != Some(palette_openings) {
                let state = self.state.clone();

                self.palette = Some(
                    cx.new(|cx| crate::views::palette::CommandPalette::new(state, window, cx)),
                );
                self.palette_opening = Some(palette_openings);
            }
        } else {
            self.palette = None;
            self.palette_opening = None;
        }

        let focus_search = sidebar_open
            && self.state.update(cx, |s, _| {
                let pending = s.focus_search;

                if pending {
                    s.focus_search = false;
                }

                pending
            });

        if focus_search {
            if !self.has_open_layer(cx)
                && let Some(sidebar) = self.sidebar.clone()
            {
                sidebar.update(cx, |s, cx| s.focus_search(window, cx));
            } else {
                self.focus_top(window, cx);
            }
        }

        let focus_request = self.state.update(cx, |s, _| s.focus_request.take());

        if let Some(target) = focus_request {
            match target.as_str() {
                "app" => self.focus_top(window, cx),
                "search" => {
                    if !self.has_open_layer(cx)
                        && let Some(sidebar) = self.sidebar.clone()
                    {
                        sidebar.update(cx, |s, cx| s.focus_search(window, cx));
                    } else {
                        self.focus_top(window, cx);
                    }
                }
                "reader-body" => {
                    if !self.has_open_layer(cx) && !show_settings {
                        let handle = self.reader.read(cx).body_focus_handle().clone();

                        window.focus(&handle, cx);
                    } else {
                        self.focus_top(window, cx);
                    }
                }
                "composer-to" | "composer-cc" | "composer-subject" | "composer-body"
                | "from-filter" => {
                    if self.composer_is_topmost()
                        && let Some(composer) = &self.composer
                        && let Some(handle) =
                            composer.read(cx).focus_handle_for(target.as_str(), cx)
                    {
                        window.focus(&handle, cx);
                    } else {
                        self.focus_top(window, cx);
                    }
                }
                other => {
                    tracing::debug!(target = other, "unknown focus target");
                }
            }
        }

        let outside_top_layer = self.topmost_layer_contains_focus(window, cx) == Some(false);

        if window.focused(cx).is_none() || outside_top_layer {
            self.focus_top(window, cx);
        }

        let state_for_banner = self.state.clone();
        let state_for_sidebar_resize = self.state.clone();
        let sidebar_view = self.sidebar.clone();
        let theme = cx.theme();
        let chrome_bg = theme.sidebar;
        let sheet_bg = theme.background;
        let sheet_border = crate::views::sheet_border_color(theme);
        let has_scope_bar = enabled_accounts.len() > 1;
        let sheet_top = if has_scope_bar {
            0.0
        } else {
            crate::views::TRAY_GAP
        };
        let main_content = if let Some(settings) = self.settings.clone() {
            div()
                .size_full()
                .pt(px(sheet_top))
                .pb(px(crate::views::TRAY_GAP))
                .pl(px(if sidebar_open {
                    0.0
                } else {
                    crate::views::TRAY_GAP
                }))
                .pr(px(crate::views::TRAY_GAP))
                .bg(chrome_bg)
                .child(
                    div()
                        .id("settings-sheet")
                        .test_support()
                        .size_full()
                        .overflow_hidden()
                        .rounded(px(crate::views::SHEET_RADIUS))
                        .bg(sheet_bg)
                        .border_1()
                        .border_color(sheet_border)
                        .child(settings),
                )
                .into_any_element()
        } else {
            let available = self.state.read(cx).mail_width(window);
            let stacked = available < crate::views::MAIL_SPLIT_MIN_WIDTH;
            let gap = crate::views::TRAY_GAP;
            let left = if sidebar_open { 0.0 } else { gap };
            let list_pane = div()
                .id("message-list")
                .test_support()
                .size_full()
                .overflow_hidden()
                .pt(px(sheet_top))
                .pl(px(left))
                .pr(px(if stacked { gap } else { gap / 2.0 }))
                .pb(px(if stacked { gap / 2.0 } else { gap }))
                .when(stacked, |pane| pane.flex_1().min_h_0())
                .bg(chrome_bg)
                .child(self.message_list.clone());
            let toolbar_view = crate::views::toolbar::render(self.state.clone(), cx);
            let right_column = div()
                .size_full()
                .pt(px(if stacked { gap / 2.0 } else { sheet_top }))
                .pb(px(gap))
                .pl(px(if stacked { left } else { gap / 2.0 }))
                .pr(px(gap))
                .when(stacked, |pane| pane.flex_1().min_h_0())
                .bg(chrome_bg)
                .child(
                    v_flex()
                        .id("reader-sheet")
                        .test_support()
                        .size_full()
                        .overflow_hidden()
                        .rounded(px(crate::views::SHEET_RADIUS))
                        .bg(crate::theme::reader_sheet_surface(theme))
                        .border_1()
                        .border_color(sheet_border)
                        .child(toolbar_view)
                        .child(self.reader.clone()),
                );

            if stacked {
                v_flex()
                    .size_full()
                    .child(list_pane)
                    .child(right_column)
                    .into_any_element()
            } else {
                let state_for_list_resize = self.state.clone();
                let max_list =
                    (available - crate::views::READER_MIN_WIDTH).min(crate::views::LIST_MAX_WIDTH);
                let visible_width = max_list.min(list_width as f32);
                // Kit remembers the measured split. Keep temporary clamps out of the saved split.
                h_resizable(("mail-panes", visible_width as usize))
                    .with_handle_appearance(crate::views::gutter_resize_handle_appearance(
                        "mail-panes",
                    ))
                    .on_resize(move |resizable, _, cx| {
                        let sizes = resizable.read(cx).sizes();
                        let list = sizes.first().map(|p| p.as_f32().round().max(0.0) as u32);

                        state_for_list_resize.update(cx, |s, cx| s.set_pane_widths(None, list, cx));
                    })
                    .child(
                        resizable_panel()
                            .size(px(visible_width))
                            .size_range(px(crate::views::LIST_MIN_WIDTH)..px(max_list))
                            .fixed()
                            .child(list_pane),
                    )
                    .child(resizable_panel().child(right_column))
                    .into_any_element()
            }
        };
        let main_pane = if has_scope_bar {
            let state_all = self.state.clone();
            let all_active = account_scope.is_none();
            let list_hover = theme.list_hover;
            let fg = theme.foreground;
            let muted_fg = theme.muted_foreground;
            let transparent = theme.transparent;
            let mut scope_bar = h_flex()
                .id("account-scope-bar")
                .test_support()
                .flex_none()
                .w_full()
                .h(px(crate::views::HEAD + crate::views::SHEET_INSET))
                .pt(px(crate::views::SHEET_INSET))
                .pl(px(if sidebar_open {
                    8.0
                } else {
                    crate::views::SHEET_INSET + 8.0
                }))
                .pr(px(8.0))
                .gap(px(4.0))
                .items_center()
                .bg(chrome_bg);

            if !sidebar_open {
                scope_bar = scope_bar.child(crate::views::sidebar::sidebar_toggle(
                    self.state.clone(),
                    cx,
                ));
            }

            let mut scopes = h_flex()
                .id("account-scopes")
                .flex_1()
                .min_w_0()
                .gap(px(4.0))
                .overflow_x_scroll()
                .child(
                    h_flex()
                        .id("scope-all")
                        .test_support()
                        .flex_none()
                        .h(px(crate::views::CONTROL))
                        .px(px(10.0))
                        .items_center()
                        .gap(px(6.0))
                        .rounded_full()
                        .text_xs()
                        .cursor_pointer()
                        .when(all_active, |this| {
                            this.bg(sheet_bg)
                                .border_1()
                                .border_color(sheet_border)
                                .font_semibold()
                                .text_color(fg)
                        })
                        .when(!all_active, |this| {
                            this.border_1()
                                .border_color(transparent)
                                .text_color(muted_fg)
                                .hover(move |s| s.bg(list_hover))
                        })
                        .on_click(move |_, _, cx| {
                            state_all.update(cx, |s, cx| s.set_account_scope(None, cx));
                        })
                        .child(crate::views::text::text("All accounts")),
                );

            let enabled_id_refs: Vec<&str> =
                enabled_accounts.iter().map(|(id, _)| id.as_str()).collect();

            for (acc_id, acc_name) in &enabled_accounts {
                let state_acc = self.state.clone();
                let active = account_scope.as_deref() == Some(acc_id.as_str());
                let dot_color = crate::views::account_color(acc_id, &enabled_id_refs, theme);
                let active_pill = crate::views::pill_colors(dot_color, sheet_bg);
                let click_id = acc_id.clone();

                scopes = scopes.child(
                    h_flex()
                        .id((
                            ElementId::from("scope-account"),
                            SharedString::from(acc_id.clone()),
                        ))
                        .test_support()
                        .flex_none()
                        .h(px(crate::views::CONTROL))
                        .px(px(10.0))
                        .items_center()
                        .gap(px(6.0))
                        .rounded_full()
                        .text_xs()
                        .cursor_pointer()
                        .when(active, |this| {
                            this.bg(active_pill.bg)
                                .border_1()
                                .border_color(active_pill.border)
                                .font_semibold()
                                .text_color(active_pill.fg)
                        })
                        .when(!active, |this| {
                            this.border_1()
                                .border_color(transparent)
                                .text_color(muted_fg)
                                .hover(move |s| s.bg(list_hover).text_color(fg))
                        })
                        .on_click(move |_, _, cx| {
                            state_acc.update(cx, |s, cx| {
                                s.set_account_scope(Some(click_id.clone()), cx);
                            });
                        })
                        .child(div().flex_none().size(px(7.0)).rounded_full().bg(dot_color))
                        .child(crate::views::text::text(acc_name.clone())),
                );
            }

            v_flex()
                .size_full()
                .overflow_hidden()
                .bg(chrome_bg)
                .child(scope_bar.child(scopes))
                .child(div().flex_1().min_h_0().w_full().child(main_content))
                .into_any_element()
        } else {
            main_content
        };
        let panes = h_resizable("panes")
            .with_handle_appearance(crate::views::gutter_resize_handle_appearance("panes"))
            .on_resize(move |resizable, _, cx| {
                let sizes = resizable.read(cx).sizes();
                let sidebar = sidebar_open
                    .then(|| sizes.first().map(|p| p.as_f32().round().max(0.0) as u32))
                    .flatten();

                state_for_sidebar_resize.update(cx, |s, cx| s.set_pane_widths(sidebar, None, cx));
            })
            .child(
                resizable_panel()
                    .visible(sidebar_open)
                    .size(px(sidebar_width as f32))
                    .size_range(
                        px(crate::views::SIDEBAR_MIN_WIDTH)..px(crate::views::SIDEBAR_MAX_WIDTH),
                    )
                    .fixed()
                    .when_some(sidebar_view, |panel, view| panel.child(view)),
            )
            .child(resizable_panel().child(main_pane));

        v_flex()
            .id("app")
            .test_support()
            .track_focus(&self.focus)
            .key_context("Shell")
            .relative()
            .size_full()
            .bg(chrome_bg)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &Next, window, cx| {
                this.dispatch_action(Action::Next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Prev, window, cx| {
                this.dispatch_action(Action::Prev, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                if !this.focus.is_focused(window) {
                    cx.propagate();

                    return;
                }

                this.dispatch_action(Action::Open, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                this.dispatch_action(Action::Back, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Archive, window, cx| {
                this.dispatch_action(Action::Archive, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Delete, window, cx| {
                this.dispatch_action(Action::Delete, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Reply, window, cx| {
                this.dispatch_action(Action::Reply, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReplyAll, window, cx| {
                this.dispatch_action(Action::ReplyAll, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Compose, window, cx| {
                this.dispatch_action(Action::Compose, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRead, window, cx| {
                this.dispatch_action(Action::ToggleRead, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFlag, window, cx| {
                this.dispatch_action(Action::ToggleFlag, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Move, window, cx| {
                this.dispatch_action(Action::Move, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.dispatch_action(Action::Search, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Sync, window, cx| {
                this.dispatch_action(Action::Sync, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Junk, window, cx| {
                this.dispatch_action(Action::Junk, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Send, window, cx| {
                this.dispatch_action(Action::Send, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.dispatch_action(Action::Escape, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendNext, window, cx| {
                this.dispatch_action(Action::ExtendNext, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendPrev, window, cx| {
                this.dispatch_action(Action::ExtendPrev, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
                this.dispatch_action(Action::SelectAll, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Classify, window, cx| {
                this.dispatch_action(Action::Classify, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Label, window, cx| {
                this.dispatch_action(Action::Label, window, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteConfirmed, window, cx| {
                this.dispatch_action(Action::DeleteConfirmed, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.dispatch_action(Action::ToggleSidebar, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                this.dispatch_action(Action::CommandPalette, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.state.update(cx, |s, cx| {
                    if s.show_settings {
                        s.show_settings = false;
                        s.focus_root(cx);
                    } else {
                        s.open_settings(cx);
                    }
                });
            }))
            .when_some(config_error, |this, err| {
                this.child(
                    h_flex()
                        .id("config-error-banner")
                        .test_support()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(12.0))
                        .py(px(6.0))
                        .px(px(12.0))
                        .bg(cx.theme().warning.opacity(0.25))
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(crate::views::text::text(format!(
                            "config.toml could not be loaded; settings are read-only until it is fixed: {err}"
                        ))),
                )
            })
            .when(needs_token, |this| {
                this.child(
                    h_flex()
                        .id("not-signed-in-banner")
                        .test_support()
                        .flex_none()
                        .w_full()
                        .items_center()
                        .gap(px(12.0))
                        .py(px(6.0))
                        .px(px(12.0))
                        .bg(cx.theme().warning.opacity(0.25))
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(crate::views::text::text("Not signed in — open Settings"))
                        .child(crate::views::text::labelled(
                            Button::new("banner-settings")
                                .small()
                                .label("Settings")
                                .on_click(move |_, _, cx| {
                                    state_for_banner.update(cx, |s, cx| s.open_settings(cx));
                                }),
                            "Settings",
                        )),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(panes))
            .when_some(self.palette.clone(), |this, palette| this.child(palette))
            .when_some(self.composer.clone(), |this, composer| this.child(composer))
            .when_some(self.move_picker.clone(), |this, picker| this.child(picker))
            .when_some(self.label_picker.clone(), |this, picker| this.child(picker))
            .when_some(self.classify_picker.clone(), |this, picker| {
                this.child(picker)
            })
            .when_some(self.confirm.clone(), |this, confirm| this.child(confirm))
            .when_some(self.context_menu.clone(), |this, menu| this.child(menu))
            .when(!status.is_empty(), |this| {
                let theme = cx.theme();
                let (tone_color, tone_icon) = match status_tone {
                    StatusTone::Info => (theme.info, IconName::Info),
                    StatusTone::Success => (theme.success, IconName::CircleCheck),
                    StatusTone::Warning => (theme.warning, IconName::TriangleAlert),
                    StatusTone::Error => (theme.danger, IconName::CircleAlert),
                };

                this.child(
                    h_flex()
                        .id("toast")
                        .test_support()
                        .relative()
                        .overflow_hidden()
                        .items_center()
                        .gap(px(8.0))
                        .absolute()
                        .right(px(crate::views::GAP))
                        .bottom(px(crate::views::GAP))
                        .py(px(8.0))
                        .pl(px(14.0))
                        .pr(px(14.0))
                        .rounded(px(crate::views::RADIUS_MD))
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_md()
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(3.0))
                                .bg(tone_color),
                        )
                        .child(Icon::new(tone_icon).size_4().text_color(tone_color))
                        .child(crate::views::text::text(status)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A mailbox of `account` for folder tests.
    fn mailbox_of(account: &str, id: &str, role: Option<&str>) -> Mailbox {
        Mailbox {
            account_id: account.into(),
            id: id.into(),
            name: id.into(),
            role: role.map(String::from),
            parent_id: None,
            sort_order: 0,
            total: 0,
            unread: 0,
        }
    }

    /// Account ids for tests.
    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// An email of account `default` in `mailboxes`.
    fn labelled(id: &str, mailboxes: &[&str]) -> EmailSummary {
        labelled_in("default", id, mailboxes)
    }

    /// An email of `account` in `mailboxes`.
    fn labelled_in(account: &str, id: &str, mailboxes: &[&str]) -> EmailSummary {
        EmailSummary {
            account_id: account.into(),
            id: id.into(),
            thread_id: format!("t-{id}"),
            received_at: "2026-10-12T10:00:00Z".into(),
            from: vec![],
            to: vec![],
            cc: vec![],
            subject: String::new(),
            preview: String::new(),
            size: 0,
            has_attachment: false,
            mailbox_ids: mailboxes.iter().map(|m| m.to_string()).collect(),
            keywords: vec![],
        }
    }

    /// Group members `(account, mailbox)` for tests.
    fn members(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, m)| (a.to_string(), m.to_string()))
            .collect()
    }

    #[test]
    fn delete_prompt_rules() {
        assert_eq!(delete_prompt(1, 0), None);

        let trash = delete_prompt(3, 0).unwrap();

        assert_eq!(trash.title, "Delete 3 messages?");
        assert_eq!(trash.body, "They will be moved to Trash.");

        let permanent = delete_prompt(1, 1).unwrap();

        assert_eq!(permanent.title, "Permanently delete 1 message?");
        assert_eq!(permanent.body, "This cannot be undone.");
        assert_eq!(permanent.accept_label, "Delete permanently");
        assert_eq!(permanent.on_accept, Accept::Action(Action::DeleteConfirmed));

        let mixed = delete_prompt(3, 2).unwrap();

        assert_eq!(mixed.title, "Permanently delete 2 messages?");
        assert_eq!(
            mixed.body,
            "2 will be deleted permanently and 1 moved to Trash."
        );
    }

    #[test]
    fn clamp_widths() {
        assert_eq!(clamp_sidebar(179), 180);
        assert_eq!(clamp_sidebar(481), 480);
        assert_eq!(clamp_sidebar(300), 300);
        assert_eq!(clamp_list(239), 240);
        assert_eq!(clamp_list(801), 800);
        assert_eq!(clamp_list(300), 300);
    }

    #[test]
    fn default_folder_is_merged_inbox_with_several_accounts() {
        let boxes = [
            mailbox_of("a", "a-arch", Some("archive")),
            mailbox_of("a", "a-in", Some("inbox")),
            mailbox_of("b", "b-in", Some("inbox")),
        ];
        let inbox = Folder::Merged {
            key: "role:inbox".into(),
        };

        assert_eq!(
            default_folder(&boxes, &ids(&["a", "b"])),
            Some(inbox.clone())
        );
        assert_eq!(
            default_folder(&boxes, &ids(&["a"])),
            Some(Folder::Mailbox {
                account_id: "a".into(),
                id: "a-in".into()
            })
        );
        assert_eq!(default_folder(&[], &ids(&["a"])), None);
        assert!(folder_exists(&inbox, &boxes, &ids(&["a", "b"])));
        assert!(folder_exists(&inbox, &boxes, &ids(&["a"])));
        assert!(!folder_exists(
            &Folder::Merged {
                key: "name:nope".into()
            },
            &boxes,
            &ids(&["a", "b"])
        ));
        assert!(!folder_exists(
            &Folder::Mailbox {
                account_id: "b".into(),
                id: "a-in".into()
            },
            &boxes,
            &ids(&["a", "b"])
        ));
    }

    #[test]
    fn sync_summary_names_each_account() {
        let mut cfg = Config::default();

        cfg.accounts[0].name = "Home".into();
        cfg.add_account(Account::new("work", "w@x.io")).unwrap();

        let report = |id: &str, added: usize, error: Option<&str>| sync::SyncReport {
            account_id: id.into(),
            emails_added: added,
            error: error.map(String::from),
            ..Default::default()
        };

        assert_eq!(
            sync_summary(&cfg, &[report("default", 3, None)]),
            "Synced: 3 new, 0 updated, 0 removed"
        );
        assert_eq!(
            sync_summary(&cfg, &[report("default", 0, Some(NO_TOKEN))]),
            "Not signed in — open Settings"
        );
        assert_eq!(
            sync_summary(
                &cfg,
                &[
                    report("default", 2, None),
                    report("work", 0, Some("auth rejected"))
                ]
            ),
            "Synced — Home: 2 new, 0 updated, 0 removed; w@x.io: failed: auth rejected"
        );
    }

    #[test]
    fn replied_to_names_the_original_account() {
        let mut draft = compose::Draft {
            account_id: "work".into(),
            reply_to_email_id: Some("e1".into()),
            reply_to_account_id: Some("default".into()),
            ..Default::default()
        };

        assert_eq!(replied_to(&draft), Some(MsgRef::new("default", "e1")));

        draft.reply_to_account_id = None;

        assert_eq!(replied_to(&draft), Some(MsgRef::new("work", "e1")));

        draft.reply_to_email_id = None;

        assert_eq!(replied_to(&draft), None);
    }

    #[tokio::test]
    async fn finish_send_archives_after_a_failed_mark_and_reports_it() {
        let calls = RefCell::new(Vec::new());
        let act = async |r: &MsgRef, action: actions::Action| {
            calls.borrow_mut().push((r.clone(), action.clone()));

            match action {
                actions::Action::MarkAnswered => Err(Error::Other("x".into())),
                _ => Ok(()),
            }
        };
        let original = MsgRef::new("default", "e1");

        let toast = finish_send(Some(original.clone()), true, true, act).await;

        assert_eq!(toast, "Sent, but marking the original answered failed");
        assert_eq!(
            *calls.borrow(),
            [
                (original.clone(), actions::Action::MarkAnswered),
                (original.clone(), actions::Action::Archive),
            ]
        );

        calls.borrow_mut().clear();

        let toast = finish_send(Some(original.clone()), false, false, act).await;

        assert_eq!(toast, "Sent");
        assert!(calls.borrow().is_empty());

        let ok = async |r: &MsgRef, action: actions::Action| {
            calls.borrow_mut().push((r.clone(), action));
            Ok(())
        };
        let toast = finish_send(Some(original.clone()), true, false, ok).await;

        assert_eq!(toast, "Sent");
        assert_eq!(
            *calls.borrow(),
            [(original.clone(), actions::Action::MarkAnswered)]
        );
    }

    #[test]
    fn label_state_and_removable() {
        let (e1, e2, e3) = (
            labelled("e1", &["inbox", "promos"]),
            labelled("e2", &["promos"]),
            labelled("e3", &["inbox"]),
        );
        let promos = members(&[("default", "promos")]);
        let inbox = members(&[("default", "inbox")]);

        assert_eq!(label_state(&[&e1, &e2], &promos), LabelState::All);
        assert_eq!(label_state(&[&e1, &e3], &promos), LabelState::Some);
        assert_eq!(label_state(&[&e3], &promos), LabelState::None);
        assert_eq!(label_state(&[], &promos), LabelState::None);
        assert!(!label_removable(&[&e1, &e2], &promos));
        assert!(!label_removable(&[&e1, &e3], &inbox));
        assert!(label_removable(&[&e1], &promos));
    }

    #[test]
    fn label_state_intent_and_removable_use_each_accounts_members() {
        let group = members(&[("a", "a-l1"), ("a", "a-l2"), ("b", "b-l")]);
        let a1 = labelled_in("a", "1", &["a-l2", "a-in"]);
        let b2 = labelled_in("b", "2", &["b-l"]);
        let b3 = labelled_in("b", "3", &["b-in"]);
        let c4 = labelled_in("c", "4", &["b-l"]);

        assert_eq!(label_state(&[&a1, &b2], &group), LabelState::All);
        assert_eq!(label_state(&[&a1, &b2, &b3], &group), LabelState::Some);
        assert_eq!(label_state(&[&c4], &group), LabelState::None);
        assert_eq!(label_intent(&[&a1, &b2, &b3], &group), Some(true));
        assert_eq!(label_intent(&[&a1, &b2], &group), Some(false));
        assert_eq!(label_intent(&[&a1, &c4], &group), Some(false));
        assert_eq!(label_intent(&[&c4], &group), None);
        assert!(!label_removable(&[&a1, &b2], &group));
        assert!(label_removable(&[&a1], &group));
        assert!(label_removable(&[&b3], &group));
    }

    #[test]
    fn member_targets_split_by_account() {
        let group = members(&[("a", "a-r1"), ("a", "a-r2"), ("b", "b-r")]);
        let refs = [
            MsgRef::new("c", "1"),
            MsgRef::new("b", "2"),
            MsgRef::new("a", "3"),
            MsgRef::new("a", "4"),
            MsgRef::new("d", "5"),
        ];
        let (targets, missing) = member_targets(&group, &refs, &ids(&["a", "b", "d", "c"]));

        assert_eq!(
            targets,
            [
                ("b".to_string(), "b-r".to_string(), ids(&["2"])),
                ("a".to_string(), "a-r1".to_string(), ids(&["3", "4"])),
            ]
        );
        assert_eq!(missing, ids(&["d", "c"]));
    }

    #[test]
    fn action_toast_covers_partial_missing_and_failed() {
        let refused = "not available for this account: moving to a label on Proton accounts";
        let names = |list: &[&str]| ids(list);
        let fail = |account: &str, text: &str| vec![(account.to_string(), text.to_string())];

        assert_eq!(
            action_toast("Moved", 5, 5, 5, &[], &[], "Receipts"),
            "Moved 5 messages"
        );
        assert_eq!(
            action_toast("Moved", 1, 1, 1, &[], &[], "X"),
            "Moved 1 message"
        );
        assert_eq!(
            action_toast("Moved", 3, 5, 5, &[], &[], "R"),
            "Moved 3 of 5 messages"
        );
        assert_eq!(
            action_toast("Moved", 0, 5, 5, &[], &[], "R"),
            "Moved 0 of 5 messages"
        );
        assert_eq!(
            action_toast("Moved", 3, 5, 3, &names(&["Work"]), &[], "Receipts"),
            "Moved 3 of 5 messages; no \"Receipts\" in Work"
        );
        assert_eq!(
            action_toast(
                "Labelled",
                0,
                2,
                0,
                &names(&["Work", "Proton"]),
                &[],
                "Receipts"
            ),
            "No \"Receipts\" in Work, Proton"
        );
        assert_eq!(
            action_toast("Moved", 0, 2, 0, &names(&["Work"]), &[], "Receipts"),
            "No \"Receipts\" in Work"
        );
        assert_eq!(
            action_toast("Moved", 0, 2, 1, &names(&["Work"]), &[], "Receipts"),
            "Moved 0 of 2 messages; no \"Receipts\" in Work"
        );
        assert_eq!(
            action_toast("Moved", 1, 2, 2, &[], &fail("Proton", refused), "Receipts"),
            format!("Moved 1 of 2 messages; Proton: {refused}")
        );
        assert_eq!(
            action_toast(
                "Moved",
                0,
                3,
                2,
                &names(&["Home"]),
                &fail("Proton", "boom"),
                "R"
            ),
            "Moved 0 of 3 messages; no \"R\" in Home; Proton: boom"
        );
    }

    #[test]
    fn sidebar_rows_list_groups_then_expanded_members() {
        let boxed = |account: &str,
                     id: &str,
                     name: &str,
                     role: Option<&str>,
                     parent: Option<&str>,
                     order,
                     unread| Mailbox {
            name: name.into(),
            parent_id: parent.map(String::from),
            sort_order: order,
            unread,
            ..mailbox_of(account, id, role)
        };
        let boxes = [
            boxed("a", "a-in", "Inbox", Some("inbox"), None, 0, 2),
            boxed("b", "b-in", "Inbox", Some("inbox"), None, 0, 3),
            boxed("a", "a-r1", "Receipts", None, None, 0, 0),
            boxed("a", "a-r2", "Receipts", None, Some("a-in"), 1, 0),
            boxed("b", "b-r", "Receipts", None, None, 0, 0),
        ];
        let accounts = [
            ("a".to_string(), "Home".to_string()),
            ("b".to_string(), "Work".to_string()),
        ];
        let groups = mailbox_groups(&boxes, &ids(&["a", "b"]));
        let rows = sidebar_rows(&groups, &BTreeSet::new(), &accounts, &boxes);

        assert_eq!(
            rows,
            [
                SidebarRow::Group {
                    key: "role:inbox".into(),
                    name: "Inbox".into(),
                    role: Some("inbox".into()),
                    unread: 5,
                    expanded: false,
                },
                SidebarRow::Group {
                    key: "name:receipts".into(),
                    name: "Receipts".into(),
                    role: None,
                    unread: 0,
                    expanded: false,
                },
            ]
        );

        let open = BTreeSet::from(["name:receipts".to_string()]);
        let rows = sidebar_rows(&groups, &open, &accounts, &boxes);
        let member = |account: &str, id: &str, label: &str| SidebarRow::Member {
            folder: Folder::Mailbox {
                account_id: account.into(),
                id: id.into(),
            },
            label: label.into(),
            unread: 0,
        };

        assert_eq!(rows.len(), 5);
        assert!(
            matches!(&rows[1], SidebarRow::Group { key, expanded: true, .. } if key == "name:receipts")
        );
        assert_eq!(
            rows[2..],
            [
                member("a", "a-r1", "Home › Receipts"),
                member("a", "a-r2", "Home › Inbox / Receipts"),
                member("b", "b-r", "Work"),
            ]
        );
    }

    #[test]
    fn next_prefetch_target_handles_empty_last_and_middle() {
        let e1 = labelled("e1", &["in"]);
        let e2 = labelled("e2", &["in"]);
        let r1 = e1.msg_ref();
        let r2 = e2.msg_ref();
        let missing = MsgRef::new("default", "missing");

        assert_eq!(next_prefetch_target(&[], Some(&r1)), None);
        assert_eq!(next_prefetch_target(&[e1.clone(), e2.clone()], None), None);
        assert_eq!(
            next_prefetch_target(&[e1.clone(), e2.clone()], Some(&missing)),
            None
        );
        assert_eq!(
            next_prefetch_target(&[e1.clone(), e2.clone()], Some(&r2)),
            None
        );
        assert_eq!(next_prefetch_target(&[e1, e2], Some(&r1)), Some(r2));
    }

    #[test]
    fn window_title_and_inbox_unread_rules() {
        let mb = |account: &str, id: &str, role: Option<&str>, unread: i64| Mailbox {
            unread,
            ..mailbox_of(account, id, role)
        };

        // 0 enabled accounts -> 0 even when mailboxes have unread counts.
        let boxes = [
            mb("a", "a-in1", Some("inbox"), 2),
            mb("a", "a-in2", Some("inbox"), 1),
            mb("a", "a-neg", Some("inbox"), -3),
            mb("a", "a-arch", Some("archive"), 5),
            mb("b", "b-in", Some("inbox"), 4),
            mb("disabled", "d-in", Some("inbox"), 9),
            mb("unlisted", "u-in", Some("inbox"), 8),
        ];

        assert_eq!(inbox_unread_count(&boxes, &[]), 0);
        assert_eq!(
            inbox_unread_count(&[mb("disabled", "d-in", Some("inbox"), 9)], &ids(&["a"])),
            0
        );
        assert_eq!(
            inbox_unread_count(&[mb("unlisted", "u-in", Some("inbox"), 8)], &ids(&["a"])),
            0
        );
        assert_eq!(
            inbox_unread_count(&[mb("a", "a-neg", Some("inbox"), -5)], &ids(&["a"])),
            0
        );

        // Two inbox-role mailboxes in `a` (2 + 1 = 3, negative clamped to 0)
        // + second enabled account `b` inbox (4) = 7; archive (5), disabled (9), unlisted (8) excluded.
        assert_eq!(inbox_unread_count(&boxes, &ids(&["a", "b"])), 7);

        assert_eq!(window_title(0), "Posto");
        assert_eq!(window_title(-2), "Posto");
        assert_eq!(window_title(7), "(7) Posto");
    }

    #[test]
    fn confirm_destructive_and_outcome_toast_tone() {
        let confirm = |on_accept: Accept| Confirm {
            title: "Confirm".into(),
            body: "Body".into(),
            accept_label: "OK".into(),
            on_accept,
        };

        assert!(
            confirm(Accept::Empty(Folder::Merged {
                key: "role:trash".into(),
            }))
            .is_destructive()
        );
        assert!(confirm(Accept::Action(Action::Delete)).is_destructive());
        assert!(confirm(Accept::Action(Action::DeleteConfirmed)).is_destructive());
        assert!(confirm(Accept::Action(Action::Junk)).is_destructive());
        assert!(!confirm(Accept::Action(Action::Archive)).is_destructive());

        // Outcome-driven toast tone ignores user-controlled names like "sent" or "error".
        assert_eq!(action_toast_tone(5, 5, &[], &[]), StatusTone::Success);
        assert_eq!(action_toast_tone(0, 0, &[], &[]), StatusTone::Info);
        assert_eq!(
            action_toast_tone(0, 2, &ids(&["Work"]), &[]),
            StatusTone::Warning
        );
        assert_eq!(
            action_toast_tone(0, 2, &ids(&["sent", "error"]), &[]),
            StatusTone::Warning
        );
        assert_eq!(
            action_toast_tone(1, 2, &[], &[("Work".to_string(), "refused".to_string())]),
            StatusTone::Warning
        );
        assert_eq!(
            action_toast_tone(
                0,
                2,
                &[],
                &[("sent".to_string(), "sent successfully".to_string())]
            ),
            StatusTone::Error
        );
        assert_eq!(
            action_toast_tone(
                0,
                3,
                &ids(&["sent"]),
                &[("Work".to_string(), "refused".to_string())]
            ),
            StatusTone::Error
        );
    }
}
