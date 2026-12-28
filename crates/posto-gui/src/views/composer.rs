//! Compose and reply modal overlay: sender picker with masked-email groups,
//! recipient and subject fields, multi-line body editor, live Markdown preview,
//! and send controls.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::base::text::TextView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, Modifiers, MouseButton, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window, div, px,
};
use posto_core::compose::{self, Draft};
use posto_core::config::Config;
use posto_core::provider::{Identity, MaskedEmail};
use posto_core::shortcuts::Action;
use posto_core::store::Address;

use crate::app::AppState;
use crate::keymap;
use crate::views::input::{Ownership, compact_input, observe_value};
use crate::views::{
    COMPOSER_MAX_HEIGHT, COMPOSER_MAX_WIDTH, CONTROL, RADIUS_LG, RADIUS_SM, ROW, text,
};

gpui_kit::actions!(posto_composer, [ComposerFocusNext, ComposerFocusPrev]);

/// Fixed key bindings for keeping `Tab` and `Shift+Tab` inside the composer
/// card rather than inserting indentation inside the message body.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("tab", ComposerFocusNext, Some("ComposerBody > Input")),
        KeyBinding::new("shift-tab", ComposerFocusPrev, Some("ComposerBody > Input")),
    ]
}

/// The row shown when the masked-email filter matches nothing.
const NO_MATCH: &str = "No matching masked emails";

/// Edits the open draft on `state` and notifies observers.
fn edit(state: &Entity<AppState>, cx: &mut App, f: impl FnOnce(&mut Draft)) {
    state.update(cx, |s, cx| {
        if let Some(draft) = s.composer.as_mut() {
            f(draft);
            cx.notify();
        }
    });
}

/// A sending identity of one account, as a From option.
#[derive(Clone, PartialEq)]
struct FromOption {
    /// Local account slug.
    account_id: String,
    /// Provider sending identity.
    identity: Identity,
    /// What the option shows.
    label: String,
}

impl FromOption {
    /// The row key of the option: `<account>/<email>` (account ids hold no slash).
    fn value(&self) -> String {
        format!("{}/{}", self.account_id, self.identity.email)
    }
}

/// The masked addresses one account offers, under its parent identity.
#[derive(Clone, Debug, PartialEq)]
struct MaskedGroup {
    /// Local account slug.
    account_id: String,
    /// Index into the options of the identity the group sits under.
    parent: usize,
    /// The account's masked emails minus any whose address is an identity of
    /// the same account, in cache order.
    list: Vec<MaskedEmail>,
}

/// What the draft's From resolves to.
#[derive(Clone, Debug, PartialEq)]
enum Resolved {
    /// `options[index]`.
    Identity(usize),
    /// `groups[group].list[index]`.
    Masked {
        /// Index into the masked groups slice.
        group: usize,
        /// Index into `groups[group].list`.
        index: usize,
    },
}

impl Resolved {
    /// The id of the account the resolved sender belongs to.
    fn account<'a>(&self, options: &'a [FromOption], groups: &'a [MaskedGroup]) -> &'a str {
        match self {
            Resolved::Identity(i) => &options[*i].account_id,
            Resolved::Masked { group, .. } => &groups[*group].account_id,
        }
    }
}

/// One row of the From menu, in display order.
#[derive(Clone, Debug, PartialEq)]
enum MenuRow {
    /// `options[index]`.
    Identity(usize),
    /// The disclosure row of `groups[group]`.
    Group {
        /// Index into the masked groups slice.
        group: usize,
        /// Whether this group is expanded.
        open: bool,
    },
    /// The filter input of the open group.
    Filter {
        /// Index into the masked groups slice.
        group: usize,
    },
    /// `groups[group].list[index]`.
    Masked {
        /// Index into the masked groups slice.
        group: usize,
        /// Index into `groups[group].list`.
        index: usize,
    },
    /// The open group's filter matches nothing.
    NoMatch {
        /// Index into the masked groups slice.
        group: usize,
    },
}

/// The From choices: the identities of every enabled account, replies included
/// (a reply may go out from any account).
fn from_options_for(cfg: &Config, identities: &BTreeMap<String, Vec<Identity>>) -> Vec<FromOption> {
    let several = cfg.accounts_enabled().count() > 1;

    cfg.accounts_enabled()
        .flat_map(|a| {
            identities
                .get(&a.id)
                .into_iter()
                .flatten()
                .map(|i| FromOption {
                    account_id: a.id.clone(),
                    identity: i.clone(),
                    label: if several {
                        format!("{} <{}> — {}", i.name, i.email, a.display_name())
                    } else {
                        format!("{} <{}>", i.name, i.email)
                    },
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// One group per enabled account that has masked emails and an identity to sit
/// under: the identity of the account's configured address, else its first.
/// Masked emails that duplicate one of the account's identities are left out.
fn masked_groups(
    cfg: &Config,
    options: &[FromOption],
    masked: &BTreeMap<String, Vec<MaskedEmail>>,
) -> Vec<MaskedGroup> {
    cfg.accounts_enabled()
        .filter_map(|a| {
            let own = |o: &&FromOption| o.account_id == a.id;
            let parent = options
                .iter()
                .position(|o| own(&o) && o.identity.email.eq_ignore_ascii_case(&a.email))
                .or_else(|| options.iter().position(|o| own(&o)))?;
            let list: Vec<MaskedEmail> = masked
                .get(&a.id)?
                .iter()
                .filter(|m| {
                    !options
                        .iter()
                        .filter(own)
                        .any(|o| o.identity.email.eq_ignore_ascii_case(&m.email))
                })
                .cloned()
                .collect();

            (!list.is_empty()).then(|| MaskedGroup {
                account_id: a.id.clone(),
                parent,
                list,
            })
        })
        .collect()
}

/// The options and masked groups produced from `cfg` and the cached identities
/// and masked emails.
fn from_model(
    cfg: &Config,
    identities: &BTreeMap<String, Vec<Identity>>,
    masked: &BTreeMap<String, Vec<MaskedEmail>>,
) -> (Vec<FromOption>, Vec<MaskedGroup>) {
    let options = from_options_for(cfg, identities);
    let groups = masked_groups(cfg, &options, masked);

    (options, groups)
}

/// The indexes of the entries whose description, domain or address contains the
/// trimmed `query`, ignoring case; an empty query keeps everything.
fn filter_masked(list: &[MaskedEmail], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();

    list.iter()
        .enumerate()
        .filter(|(_, m)| {
            [&m.description, &m.for_domain, &m.email]
                .iter()
                .any(|field| field.to_lowercase().contains(&query))
        })
        .map(|(i, _)| i)
        .collect()
}

/// What the draft's From resolves to. With a `from`: the draft account's
/// identity, then its masked entry, then the same for each other enabled
/// account in config order. Without one: the same default `compose::send`
/// applies (the account's own address, else its first identity).
fn resolve_from(
    cfg: &Config,
    options: &[FromOption],
    groups: &[MaskedGroup],
    draft: &Draft,
) -> Option<Resolved> {
    let Some(from) = &draft.from else {
        let own_email = cfg
            .account(&draft.account_id)
            .map_or("", |a| a.email.as_str());
        let own = || {
            options
                .iter()
                .enumerate()
                .filter(|(_, o)| o.account_id == draft.account_id)
        };

        return own()
            .find(|(_, o)| o.identity.email.eq_ignore_ascii_case(own_email))
            .or_else(|| own().next())
            .map(|(i, _)| Resolved::Identity(i));
    };
    let identity_of = |account: &str| {
        options
            .iter()
            .position(|o| {
                o.account_id == account && o.identity.email.eq_ignore_ascii_case(&from.email)
            })
            .map(Resolved::Identity)
    };
    let masked_of = |account: &str| {
        let (group, g) = groups
            .iter()
            .enumerate()
            .find(|(_, g)| g.account_id == account)?;
        let index = g
            .list
            .iter()
            .position(|m| m.email.eq_ignore_ascii_case(&from.email))?;

        Some(Resolved::Masked { group, index })
    };

    identity_of(&draft.account_id)
        .or_else(|| masked_of(&draft.account_id))
        .or_else(|| {
            cfg.accounts_enabled()
                .filter(|a| a.id != draft.account_id)
                .find_map(|a| identity_of(&a.id).or_else(|| masked_of(&a.id)))
        })
}

/// What a masked address is called: its description, else its domain, else the
/// address.
fn masked_label(m: &MaskedEmail) -> &str {
    [&m.description, &m.for_domain]
        .into_iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or(&m.email)
}

/// The text of the From button.
fn from_label(
    cfg: &Config,
    options: &[FromOption],
    groups: &[MaskedGroup],
    resolved: Option<&Resolved>,
    draft: &Draft,
) -> String {
    match resolved {
        Some(Resolved::Identity(i)) => options[*i].label.clone(),
        Some(Resolved::Masked { group, index }) => {
            let g = &groups[*group];
            let m = &g.list[*index];
            let label = format!("{} <{}>", masked_label(m), m.email);

            match cfg.account(&g.account_id) {
                Some(a) if cfg.accounts_enabled().count() > 1 => {
                    format!("{label} — {}", a.display_name())
                }
                _ => label,
            }
        }
        None => draft
            .from
            .as_ref()
            .map_or_else(|| "Default Fastmail address".into(), |f| f.email.clone()),
    }
}

/// The menu's rows: every identity, with the account's masked group directly
/// under its parent identity; the `open` group adds its filter and the entries
/// that match `query`.
fn menu_rows(
    options: &[FromOption],
    groups: &[MaskedGroup],
    open: Option<usize>,
    query: &str,
) -> Vec<MenuRow> {
    let mut rows = Vec::new();

    for i in 0..options.len() {
        rows.push(MenuRow::Identity(i));

        for (group, g) in groups.iter().enumerate().filter(|(_, g)| g.parent == i) {
            let is_open = open == Some(group);

            rows.push(MenuRow::Group {
                group,
                open: is_open,
            });

            if !is_open {
                continue;
            }

            rows.push(MenuRow::Filter { group });

            let shown = filter_masked(&g.list, query);

            if shown.is_empty() {
                rows.push(MenuRow::NoMatch { group });
            }

            rows.extend(
                shown
                    .into_iter()
                    .map(|index| MenuRow::Masked { group, index }),
            );
        }
    }

    rows
}

/// Whether Enter in the filter picks the first match: plain Enter only, so
/// chords with a modifier (`ctrl+enter` sends) reach the shortcut policy.
fn picks_first_match(key: &str, modifiers: Modifiers) -> bool {
    key == "enter" && !(modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift)
}

/// Sends from `o`, an identity of its account.
fn pick_identity(state: &Entity<AppState>, cx: &mut App, o: &FromOption) {
    edit(state, cx, |d| {
        d.account_id = o.account_id.clone();
        d.from = Some(Address {
            name: (!o.identity.name.is_empty()).then(|| o.identity.name.clone()),
            email: o.identity.email.clone(),
        });
    });
}

/// Sends from the masked address `m` of `account`, with no display name.
fn pick_masked(state: &Entity<AppState>, cx: &mut App, account: &str, m: &MaskedEmail) {
    edit(state, cx, |d| {
        d.account_id = account.to_string();
        d.from = Some(Address {
            name: None,
            email: m.email.clone(),
        });
    });
}

/// Which persistent composer text field last held keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposerField {
    /// Recipients `To` field.
    To,
    /// Carbon-copy `Cc` field.
    Cc,
    /// Message subject field.
    Subject,
    /// Multi-line message body editor.
    Body,
}

/// Modal composer view entity created once per composer opening and dropped
/// when [`AppState::composer`] becomes `None`.
pub struct Composer {
    /// Central application state.
    state: Entity<AppState>,
    /// Opening generation captured from [`AppState::composer_openings`].
    opening: u64,
    /// Focus handle for the composer card and its focus trap.
    card_focus: FocusHandle,
    /// Single-line `To` input state.
    to: Entity<InputState>,
    /// Single-line `Cc` input state.
    cc: Entity<InputState>,
    /// Single-line `Subject` input state.
    subject: Entity<InputState>,
    /// Multi-line message body textarea state.
    body: Entity<TextareaState>,
    /// Initial focus target for this opening (`Body` for replies, else `To`).
    initial_field: ComposerField,
    /// Most recently focused composer text field, restored when transient UI closes.
    last_field: Option<ComposerField>,
    /// Account id of the currently expanded masked-email group in the From menu.
    masked_open: Option<String>,
    /// Current filter text inside the open masked-email group.
    masked_query: String,
    /// Transient filter input for the open masked-email group; dropped when closed.
    from_filter: Option<Entity<InputState>>,
    /// Account id that `from_filter` was created for.
    from_filter_account: Option<String>,
    /// Subscriptions owned by the current `from_filter` entity.
    from_filter_subs: Vec<Subscription>,
    /// Body text for which `preview_html` was rendered.
    preview_source: Option<String>,
    /// Cached HTML produced by [`compose::render_markdown`].
    preview_html: String,
    /// Subscriptions on `state` and the four composer text fields.
    _subs: Vec<Subscription>,
}

impl Composer {
    /// Creates a new [`Composer`] initialised once from the open draft and
    /// gives focus to the body for replies or `To` for new drafts.
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (opening, initial_to, initial_cc, draft) = {
            let s = state.read(cx);

            (
                s.composer_openings,
                s.composer_to.clone(),
                s.composer_cc.clone(),
                s.composer.clone().unwrap_or_default(),
            )
        };
        let initial_subject = draft.subject.clone();
        let initial_body = draft.body.clone();
        let focus_body = !draft.to.is_empty();
        let initial_field = if focus_body {
            ComposerField::Body
        } else {
            ComposerField::To
        };

        let card_focus = cx.focus_handle();
        let to = cx.new(|cx| InputState::new(window, cx).default_value(initial_to));
        let cc = cx.new(|cx| InputState::new(window, cx).default_value(initial_cc));
        let subject = cx.new(|cx| InputState::new(window, cx).default_value(initial_subject));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .default_value(initial_body.clone())
        });

        let mut subs = Vec::new();

        let (_to_sync, to_subs) = observe_value(
            &to,
            window,
            cx,
            move |this: &mut Self, cx| this.field_ownership(cx),
            |this: &mut Self, value, _, cx| {
                this.state.update(cx, |s, cx| {
                    s.composer_to = value;
                    cx.notify();
                });
            },
        );
        subs.extend(to_subs);

        let (_cc_sync, cc_subs) = observe_value(
            &cc,
            window,
            cx,
            move |this: &mut Self, cx| this.field_ownership(cx),
            |this: &mut Self, value, _, cx| {
                this.state.update(cx, |s, cx| {
                    s.composer_cc = value;
                    cx.notify();
                });
            },
        );
        subs.extend(cc_subs);

        let (_subject_sync, subject_subs) = observe_value(
            &subject,
            window,
            cx,
            move |this: &mut Self, cx| this.field_ownership(cx),
            |this: &mut Self, value, _, cx| {
                edit(&this.state, cx, |d| d.subject = value);
            },
        );
        subs.extend(subject_subs);

        let last_body = Rc::new(RefCell::new(initial_body));
        let last_body_sub = Rc::clone(&last_body);

        subs.push(cx.subscribe_in(
            &body,
            window,
            move |this, body, event: &InputEvent, _, cx| match event {
                InputEvent::Change => this.forward_body(&last_body_sub, body, cx),
                InputEvent::Focus => {
                    this.last_field = Some(ComposerField::Body);
                }
                _ => {}
            },
        ));
        subs.push(cx.observe_in(&body, window, move |this, body, _, cx| {
            this.forward_body(&last_body, &body, cx);
        }));

        subs.push(
            cx.subscribe_in(&to, window, |this, _, event: &InputEvent, _, _| {
                if matches!(event, InputEvent::Focus) {
                    this.last_field = Some(ComposerField::To);
                }
            }),
        );
        subs.push(
            cx.subscribe_in(&cc, window, |this, _, event: &InputEvent, _, _| {
                if matches!(event, InputEvent::Focus) {
                    this.last_field = Some(ComposerField::Cc);
                }
            }),
        );
        subs.push(
            cx.subscribe_in(&subject, window, |this, _, event: &InputEvent, _, _| {
                if matches!(event, InputEvent::Focus) {
                    this.last_field = Some(ComposerField::Subject);
                }
            }),
        );

        subs.push(cx.observe_in(&state, window, |this, _, window, cx| {
            this.sync_from_state(window, cx);
            cx.notify();
        }));

        if focus_body {
            body.update(cx, |b, cx| b.focus(window, cx));
        } else {
            to.update(cx, |t, cx| t.focus(window, cx));
        }

        let mut view = Self {
            state,
            opening,
            card_focus,
            to,
            cc,
            subject,
            body,
            initial_field,
            last_field: None,
            masked_open: None,
            masked_query: String::new(),
            from_filter: None,
            from_filter_account: None,
            from_filter_subs: Vec::new(),
            preview_source: None,
            preview_html: String::new(),
            _subs: subs,
        };

        view.sync_from_state(window, cx);
        view
    }

    /// Returns the focus handle for the composer card container.
    pub fn card_focus_handle(&self) -> &FocusHandle {
        &self.card_focus
    }

    /// Returns the focus handle for the last focused composer field, or the
    /// initial field (`Body` for replies, `To` otherwise).
    pub fn focus_target(&self, cx: &App) -> FocusHandle {
        self.field_focus_handle(self.last_field.unwrap_or(self.initial_field), cx)
    }

    /// True when keyboard focus currently lies anywhere inside the composer,
    /// including a freshly mounted filter input or field before its first paint.
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.card_focus.contains_focused(window, cx)
            || self
                .from_filter
                .as_ref()
                .is_some_and(|f| f.read(cx).focus_handle(cx).is_focused(window))
            || self.to.read(cx).focus_handle(cx).is_focused(window)
            || self.cc.read(cx).focus_handle(cx).is_focused(window)
            || self.subject.read(cx).focus_handle(cx).is_focused(window)
            || self.body.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Resolves an explicit focus target element id inside the composer.
    pub fn focus_handle_for(&self, id: &str, cx: &App) -> Option<FocusHandle> {
        match id {
            "composer-to" => Some(self.to.read(cx).focus_handle(cx)),
            "composer-cc" => Some(self.cc.read(cx).focus_handle(cx)),
            "composer-subject" => Some(self.subject.read(cx).focus_handle(cx)),
            "composer-body" => Some(self.body.read(cx).focus_handle(cx)),
            "from-filter" => self
                .from_filter
                .as_ref()
                .map(|f| f.read(cx).focus_handle(cx)),
            _ => None,
        }
    }

    /// Focus handle for one of the four persistent composer text fields.
    fn field_focus_handle(&self, field: ComposerField, cx: &App) -> FocusHandle {
        match field {
            ComposerField::To => self.to.read(cx).focus_handle(cx),
            ComposerField::Cc => self.cc.read(cx).focus_handle(cx),
            ComposerField::Subject => self.subject.read(cx).focus_handle(cx),
            ComposerField::Body => self.body.read(cx).focus_handle(cx),
        }
    }

    /// Ownership check for composer fields: current while this opening is still active.
    fn field_ownership(&self, cx: &App) -> Ownership {
        let s = self.state.read(cx);

        if s.composer.is_some() && s.composer_openings == self.opening {
            Ownership::Current
        } else {
            Ownership::Stale
        }
    }

    /// Forwards body text changes (committed or IME-composed) into the open draft.
    fn forward_body(
        &mut self,
        last: &Rc<RefCell<String>>,
        body: &Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.field_ownership(cx), Ownership::Current) {
            return;
        }

        let value = body.read(cx).value().to_string();

        if *last.borrow() != value {
            *last.borrow_mut() = value.clone();
            edit(&self.state, cx, |d| d.body = value);
        }
    }

    /// Synchronises the draft's sending account with the resolved From identity
    /// and closes the From menu or open masked group when its identities vanish.
    fn sync_from_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (draft_opt, from_menu, options, groups) = {
            let s = self.state.read(cx);
            let (options, groups) = from_model(&s.backend.cfg, &s.identities, &s.masked);

            (s.composer.clone(), s.from_menu, options, groups)
        };

        let Some(draft) = draft_opt else {
            self.clear_from_filter();

            return;
        };

        let resolved_account = {
            let cfg = &self.state.read(cx).backend.cfg;

            resolve_from(cfg, &options, &groups, &draft)
                .map(|r| r.account(&options, &groups).to_string())
        };

        if let Some(account) = resolved_account.filter(|a| *a != draft.account_id) {
            edit(&self.state, cx, |d| d.account_id = account);
        }

        let accounts: Vec<&str> = groups.iter().map(|g| g.account_id.as_str()).collect();
        let menu_gone = options.is_empty() && from_menu;
        let group_gone = self
            .masked_open
            .as_deref()
            .is_some_and(|a| !accounts.contains(&a));

        if menu_gone || group_gone {
            self.clear_from_filter();
            self.state.update(cx, |s, cx| {
                if menu_gone {
                    s.from_menu = false;
                }

                s.focus_root(cx);
            });

            return;
        }

        if !from_menu {
            self.clear_from_filter();

            return;
        }

        if let Some(account) = self.masked_open.clone() {
            self.ensure_from_filter(account, window, cx);
        } else {
            self.drop_from_filter_input();
        }
    }

    /// Clears the open masked-email group, its query, and its filter entity.
    fn clear_from_filter(&mut self) {
        self.masked_open = None;
        self.masked_query.clear();
        self.drop_from_filter_input();
    }

    /// Drops the transient masked-email filter input and its subscriptions.
    fn drop_from_filter_input(&mut self) {
        self.from_filter = None;
        self.from_filter_account = None;
        self.from_filter_subs.clear();
    }

    /// Ensures `from_filter` exists for `account` and holds keyboard focus.
    fn ensure_from_filter(&mut self, account: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.from_filter.is_some() && self.from_filter_account.as_deref() == Some(&account) {
            return;
        }

        self.masked_query.clear();

        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter masked emails"));
        let (_sync, mut subs) = observe_value(
            &filter,
            window,
            cx,
            |this: &mut Self, cx| this.field_ownership(cx),
            |this: &mut Self, value, _, cx| {
                this.masked_query = value;
                cx.notify();
            },
        );

        subs.push(
            cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::PressEnter { secondary, shift } = event {
                    let mods = Modifiers {
                        control: *secondary,
                        shift: *shift,
                        ..Modifiers::none()
                    };

                    if picks_first_match("enter", mods) {
                        this.pick_first_masked(cx);
                    }
                }
            }),
        );

        filter.update(cx, |input, cx| input.focus(window, cx));

        self.from_filter = Some(filter);
        self.from_filter_account = Some(account);
        self.from_filter_subs = subs;
    }

    /// Closes the From menu, drops the filter input, and restores focus to the composer.
    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.clear_from_filter();
        self.state.update(cx, |s, cx| {
            s.from_menu = false;
            s.focus_root(cx);
        });
    }

    /// Picks the first matching masked email in the currently open group, if any.
    fn pick_first_masked(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.masked_open.clone() else {
            return;
        };
        let first = {
            let s = self.state.read(cx);
            let (_, groups) = from_model(&s.backend.cfg, &s.identities, &s.masked);
            let group = groups.iter().find(|g| g.account_id == account);

            group.and_then(|g| {
                filter_masked(&g.list, &self.masked_query)
                    .first()
                    .map(|&idx| g.list[idx].clone())
            })
        };

        if let Some(m) = first {
            pick_masked(&self.state, cx, &account, &m);
            self.close_menu(cx);
        }
    }

    /// Moves focus forward or backward inside the composer card's focus trap.
    fn advance_focus_in_card(&self, forward: bool, window: &mut Window, cx: &mut App) {
        let step: fn(&mut Window, &mut App) = if forward {
            Window::focus_next
        } else {
            Window::focus_prev
        };

        step(window, cx);

        let mut visited = Vec::new();

        while !self.card_focus.contains_focused(window, cx) {
            let focused = window.focused(cx);

            if visited.contains(&focused) {
                self.card_focus.focus(window, cx);

                break;
            }

            visited.push(focused);
            step(window, cx);
        }
    }

    /// Renders the dropdown menu listing identities and expandable masked-email groups.
    fn render_from_menu(
        &self,
        options: &[FromOption],
        groups: &[MaskedGroup],
        resolved: Option<&Resolved>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open_group = self
            .masked_open
            .as_deref()
            .and_then(|a| groups.iter().position(|g| g.account_id == a));
        let rows = menu_rows(options, groups, open_group, &self.masked_query);
        let items: Vec<_> = rows
            .into_iter()
            .filter_map(|row| match row {
                MenuRow::Identity(i) => {
                    let o = options[i].clone();
                    let current = resolved == Some(&Resolved::Identity(i));
                    let row_key = SharedString::from(o.value());

                    Some(
                        h_flex()
                            .id((ElementId::from("from-id"), row_key))
                            .test_support()
                            .w_full()
                            .items_center()
                            .gap(px(8.0))
                            .flex_none()
                            .h(px(ROW))
                            .px(px(8.0))
                            .rounded(px(RADIUS_SM))
                            .cursor_pointer()
                            .when(current, |this| this.bg(cx.theme().list_active))
                            .when(!current, |this| {
                                this.hover(|style| style.bg(cx.theme().list_hover))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                pick_identity(&this.state, cx, &o);
                                this.close_menu(cx);
                            }))
                            .child(if current {
                                Icon::new(IconName::Check).size_4().into_any_element()
                            } else {
                                div().flex_none().w(px(16.0)).into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(text::text(options[i].label.clone())),
                            )
                            .into_any_element(),
                    )
                }
                MenuRow::Group { group, open } => {
                    let g = &groups[group];
                    let account = g.account_id.clone();
                    let count = format!("({})", g.list.len());
                    let chevron = if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };

                    Some(
                        h_flex()
                            .id((
                                ElementId::from("from-group"),
                                SharedString::from(account.clone()),
                            ))
                            .test_support()
                            .w_full()
                            .items_center()
                            .gap(px(8.0))
                            .flex_none()
                            .h(px(ROW))
                            .px(px(8.0))
                            .rounded(px(RADIUS_SM))
                            .cursor_pointer()
                            .hover(|style| style.bg(cx.theme().list_hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();

                                let was_open = this.masked_open.as_deref() == Some(&account);

                                this.masked_query.clear();

                                if was_open {
                                    this.clear_from_filter();
                                    this.state.update(cx, |s, cx| s.focus_root(cx));
                                } else {
                                    this.masked_open = Some(account.clone());
                                    this.ensure_from_filter(account.clone(), window, cx);
                                }

                                cx.notify();
                            }))
                            .child(div().flex_none().w(px(16.0)))
                            .child(div().flex_1().min_w_0().child(text::text("Masked emails")))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(text::text(count)),
                            )
                            .child(Icon::new(chevron).size_4())
                            .into_any_element(),
                    )
                }
                MenuRow::Filter { .. } => self.from_filter.as_ref().map(|filter| {
                    div()
                        .id("from-filter-row")
                        .w_full()
                        .px(px(8.0))
                        .py(px(4.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(compact_input(filter).id("from-filter"))
                        .into_any_element()
                }),
                MenuRow::Masked { group, index } => {
                    let account = groups[group].account_id.clone();
                    let m = groups[group].list[index].clone();
                    let current = resolved == Some(&Resolved::Masked { group, index });
                    let label = masked_label(&m).to_string();
                    let email = m.email.clone();
                    let show_email = label != email;
                    let disabled = m.state == "disabled";
                    let row_key = SharedString::from(format!("{account}/{email}"));

                    Some(
                        h_flex()
                            .id((ElementId::from("from-masked"), row_key))
                            .test_support()
                            .w_full()
                            .items_center()
                            .gap(px(8.0))
                            .flex_none()
                            .h(px(ROW))
                            .pr(px(8.0))
                            .pl(px(32.0))
                            .rounded(px(RADIUS_SM))
                            .cursor_pointer()
                            .when(current, |this| this.bg(cx.theme().list_active))
                            .when(!current, |this| {
                                this.hover(|style| style.bg(cx.theme().list_hover))
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                pick_masked(&this.state, cx, &account, &m);
                                this.close_menu(cx);
                            }))
                            .child(if current {
                                Icon::new(IconName::Check).size_4().into_any_element()
                            } else {
                                div().flex_none().w(px(16.0)).into_any_element()
                            })
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(text::text(label)),
                            )
                            .when(show_email, |this| {
                                this.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(text::text(email)),
                                )
                            })
                            .when(disabled, |this| {
                                this.child(Tag::secondary().small().child(text::text("disabled")))
                            })
                            .into_any_element(),
                    )
                }
                MenuRow::NoMatch { group } => Some(
                    div()
                        .id(("from-nomatch", group))
                        .test_support()
                        .w_full()
                        .py(px(6.0))
                        .px(px(24.0))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(text::text(NO_MATCH))
                        .into_any_element(),
                ),
            })
            .collect();

        v_flex()
            .id("from-menu")
            .test_support()
            .occlude()
            .absolute()
            .top(px(76.0))
            .left(px(80.0))
            .right(px(16.0))
            .max_h(px(220.0))
            .overflow_y_scroll()
            .p(px(4.0))
            .gap(px(2.0))
            .rounded(px(RADIUS_SM))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .children(items)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (draft, from_menu, status, options, groups, resolved, from) = {
            let s = self.state.read(cx);
            let draft = s.composer.clone().unwrap_or_default();
            let (options, groups) = from_model(&s.backend.cfg, &s.identities, &s.masked);
            let resolved = resolve_from(&s.backend.cfg, &options, &groups, &draft);
            let from = from_label(&s.backend.cfg, &options, &groups, resolved.as_ref(), &draft);

            (
                draft,
                s.from_menu,
                s.status.clone(),
                options,
                groups,
                resolved,
                from,
            )
        };

        if !from_menu && (self.masked_open.is_some() || self.from_filter.is_some()) {
            self.clear_from_filter();
        } else if from_menu
            && let Some(account) = self.masked_open.clone()
            && self.from_filter_account.as_deref() != Some(&account)
        {
            self.ensure_from_filter(account, window, cx);
        }

        if draft.markdown && self.preview_source.as_deref() != Some(draft.body.as_str()) {
            self.preview_html = compose::render_markdown(&draft.body);
            self.preview_source = Some(draft.body.clone());
        }

        let resolved_group = match &resolved {
            Some(Resolved::Masked { group, .. }) => Some(groups[*group].account_id.clone()),
            _ => None,
        };
        let state_for_markdown = self.state.clone();
        let state_for_close = self.state.clone();
        let state_for_send = self.state.clone();
        let state_for_send_archive = self.state.clone();

        let field_label = |label: &'static str, cx: &App| {
            div()
                .flex_none()
                .w(px(64.0))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text::text(label))
        };

        let from_control = if options.is_empty() {
            div()
                .flex_1()
                .min_w_0()
                .text_color(cx.theme().foreground)
                .child(text::text(from))
                .into_any_element()
        } else {
            let resolved_group_for_click = resolved_group.clone();

            div()
                .flex_1()
                .min_w_0()
                .child(
                    Button::new("from-button")
                        .small()
                        .h(px(CONTROL))
                        .w_full()
                        .accessibility_label(from.clone())
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(text::text(from)),
                                )
                                .child(Icon::new(IconName::ChevronDown).size_4()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();

                            if this.state.read(cx).from_menu {
                                this.close_menu(cx);

                                return;
                            }

                            this.masked_open = resolved_group_for_click.clone();
                            this.masked_query.clear();

                            if let Some(account) = resolved_group_for_click.clone() {
                                this.ensure_from_filter(account, window, cx);
                            } else {
                                this.drop_from_filter_input();
                            }

                            this.state.update(cx, |s, cx| {
                                s.from_menu = true;
                                cx.notify();
                            });
                        })),
                )
                .into_any_element()
        };

        let body_area = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(12.0))
            .child(
                div()
                    .id("composer-body")
                    .test_support()
                    .key_context("ComposerBody")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .on_action(cx.listener(|this, _: &ComposerFocusNext, window, cx| {
                        this.advance_focus_in_card(true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ComposerFocusPrev, window, cx| {
                        this.advance_focus_in_card(false, window, cx);
                    }))
                    .child(
                        Textarea::new(&self.body)
                            .accessibility_id("composer-body")
                            .aria_label("Message body")
                            .h_full()
                            .w_full(),
                    ),
            )
            .when(draft.markdown, |this| {
                this.child(
                    div()
                        .id("composer-preview")
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .h_full()
                        .overflow_y_scroll()
                        .p(px(12.0))
                        .rounded(px(RADIUS_SM))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background)
                        .child(
                            TextView::html("composer-preview-html", self.preview_html.clone())
                                .selectable(true)
                                .image_source(crate::views::reader::mail_image_source)
                                .on_link_click(|_, _, _, _| {}),
                        ),
                )
            });

        let foot = h_flex()
            .flex_wrap()
            .justify_end()
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(8.0))
            .child(text::labelled(
                Switch::new("composer-markdown")
                    .small()
                    .checked(draft.markdown)
                    .label("Markdown")
                    .on_change(move |checked, _, cx| {
                        let checked = *checked;

                        edit(&state_for_markdown, cx, |d| d.markdown = checked);
                    }),
                "Markdown",
            ))
            .child(
                div()
                    .id("composer-status")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when(!status.is_empty(), |this| this.child(text::text(status))),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.0))
                    .child(text::labelled(
                        Button::new("composer-close")
                            .small()
                            .h(px(CONTROL))
                            .label("Close")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                state_for_close.update(cx, |s, cx| s.close_composer(cx));
                            }),
                        "Close",
                    ))
                    .child(text::labelled(
                        Button::new("composer-send")
                            .primary()
                            .small()
                            .h(px(CONTROL))
                            .label("Send")
                            .tooltip(keymap::action_tip(
                                &self.state.read(cx).keymap,
                                Action::Send,
                                "Send",
                            ))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                state_for_send.update(cx, |s, cx| s.send(false, cx));
                            }),
                        "Send",
                    ))
                    .child(text::labelled(
                        Button::new("composer-send-archive")
                            .small()
                            .h(px(CONTROL))
                            .label("Send and archive")
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                state_for_send_archive.update(cx, |s, cx| s.send(true, cx));
                            }),
                        "Send and archive",
                    )),
            );

        let card = v_flex()
            .id("composer")
            .test_support()
            .key_context("Composer")
            .relative()
            .w(px(COMPOSER_MAX_WIDTH))
            .max_w_full()
            .h(px(COMPOSER_MAX_HEIGHT))
            .max_h_full()
            .p(px(16.0))
            .gap(px(8.0))
            .rounded(px(RADIUS_LG))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("composer-title")
                    .test_support()
                    .flex_none()
                    .min_h(px(20.0))
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(text::text(draft.subject)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_label("From:", cx))
                    .child(from_control),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_label("To:", cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(compact_input(&self.to).id("composer-to").aria_label("To")),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_label("Cc:", cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(compact_input(&self.cc).id("composer-cc").aria_label("Cc")),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_label("Subject:", cx))
                    .child(
                        div().flex_1().min_w_0().child(
                            compact_input(&self.subject)
                                .id("composer-subject")
                                .aria_label("Subject"),
                        ),
                    ),
            )
            .child(body_area)
            .child(foot)
            .when(from_menu && !options.is_empty(), |this| {
                this.child(
                    div()
                        .id("from-scrim")
                        .test_support()
                        .occlude()
                        .absolute()
                        .inset_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_menu(cx);
                        })),
                )
                .child(self.render_from_menu(
                    &options,
                    &groups,
                    resolved.as_ref(),
                    cx,
                ))
            })
            .focus_trap("composer", &self.card_focus);

        div()
            .id("composer-scrim")
            .test_support()
            .occlude()
            .absolute()
            .inset_0()
            .p(px(24.0))
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().overlay)
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();

                if this.state.read(cx).from_menu {
                    this.close_menu(cx);
                }
            }))
            .child(card)
    }
}

#[cfg(test)]
mod tests {
    use posto_core::config::Account;

    use super::*;

    fn identity(name: &str, email: &str) -> Identity {
        Identity {
            id: email.into(),
            name: name.into(),
            email: email.into(),
        }
    }

    #[test]
    fn reply_offers_every_account() {
        let mut cfg = Config::default();

        cfg.add_account(Account::new("work", "w@x.io")).unwrap();

        let identities = BTreeMap::from([
            ("default".to_string(), vec![identity("Home", "h@x.io")]),
            ("work".to_string(), vec![identity("Work", "w@x.io")]),
        ]);
        let options = from_options_for(&cfg, &identities);
        let accounts: Vec<_> = cfg.accounts_enabled().collect();

        assert_eq!(options.len(), 2);

        for (o, a) in options.iter().zip(&accounts) {
            assert_eq!(o.account_id, a.id);
            assert!(
                o.label.ends_with(&format!(" — {}", a.display_name())),
                "{}",
                o.label
            );
        }

        let single = from_options_for(&Config::default(), &identities);

        assert_eq!(single.len(), 1);
        assert!(!single[0].label.contains(" — "), "{}", single[0].label);
    }

    #[test]
    fn from_of_another_account_is_selected() {
        let options = |accounts: &[(&str, &str)]| {
            accounts
                .iter()
                .map(|(account, email)| FromOption {
                    account_id: account.to_string(),
                    identity: identity("N", email),
                    label: String::new(),
                })
                .collect::<Vec<_>>()
        };
        let config = |default: &str, work: &str| {
            let mut cfg = Config::default();

            cfg.accounts[0].email = default.into();
            cfg.add_account(Account::new("work", work)).unwrap();

            cfg
        };
        let from = |email: &str| {
            Some(Address {
                name: None,
                email: email.into(),
            })
        };
        let draft = |account: &str, email: &str| Draft {
            account_id: account.into(),
            from: from(email),
            ..Draft::default()
        };
        let pick = |cfg: &Config, options: &[FromOption], draft: &Draft| {
            resolve_from(cfg, options, &[], draft).map(|r| match r {
                Resolved::Identity(i) => options[i].value(),
                Resolved::Masked { .. } => unreachable!("no masked groups"),
            })
        };
        let cfg = config("h@x.io", "w@x.io");
        let two = options(&[("default", "h@x.io"), ("work", "w@x.io")]);

        // The addressed identity belongs to the other account.
        assert_eq!(
            pick(&cfg, &two, &draft("default", "W@X.io")).as_deref(),
            Some("work/w@x.io")
        );
        assert_eq!(
            pick(&cfg, &two, &draft("work", "h@x.io")).as_deref(),
            Some("default/h@x.io")
        );

        // The draft's own account wins when both have the address.
        let shared = options(&[("default", "s@x.io"), ("work", "s@x.io")]);

        assert_eq!(
            pick(&cfg, &shared, &draft("work", "s@x.io")).as_deref(),
            Some("work/s@x.io")
        );

        // Without a From: the account's own address, else its first identity.
        let own = Draft {
            account_id: "work".into(),
            ..Draft::default()
        };

        assert_eq!(pick(&cfg, &two, &own).as_deref(), Some("work/w@x.io"));
        assert_eq!(
            pick(&config("h@x.io", "other@x.io"), &two, &own).as_deref(),
            Some("work/w@x.io")
        );
    }

    fn masked(id: &str, email: &str, description: &str, domain: &str, state: &str) -> MaskedEmail {
        MaskedEmail {
            id: id.into(),
            email: email.into(),
            description: description.into(),
            for_domain: domain.into(),
            state: state.into(),
            last_message_at: None,
        }
    }

    /// The pure-model fixture: `default` and `work` enabled, `off` disabled.
    struct Model {
        cfg: Config,
        masked: BTreeMap<String, Vec<MaskedEmail>>,
        options: Vec<FromOption>,
        groups: Vec<MaskedGroup>,
    }

    /// `default` has two identities (Home second, on purpose) and four masked
    /// emails, one of which duplicates Home; `work` has one of each; `off` is
    /// disabled; `ghost` is not in the config. `work_identity` false leaves
    /// `work` without identities.
    fn model(work_identity: bool) -> Model {
        let mut cfg = Config::default();

        cfg.accounts[0].email = "h@x.io".into();
        cfg.accounts[0].name = "Home".into();
        cfg.add_account(Account::new("work", "w@x.io")).unwrap();
        cfg.add_account(Account::new("off", "o@x.io")).unwrap();
        cfg.accounts[2].enabled = false;

        let identities = BTreeMap::from([
            (
                "default".to_string(),
                vec![identity("Other", "o2@x.io"), identity("Home", "h@x.io")],
            ),
            (
                "work".to_string(),
                if work_identity {
                    vec![identity("Work", "w@x.io")]
                } else {
                    vec![]
                },
            ),
            ("off".to_string(), vec![identity("Off", "o@x.io")]),
        ]);
        let masked = BTreeMap::from([
            (
                "default".to_string(),
                vec![
                    masked("m1", "m1@x.io", "Shop", "https://shop.example", "enabled"),
                    masked("m2", "m2@x.io", "", "", "disabled"),
                    masked("m3", "m3@x.io", "Forum", "", "enabled"),
                    masked("dup", "h@x.io", "Dup", "", "enabled"),
                ],
            ),
            (
                "work".to_string(),
                vec![masked("w1", "w1@x.io", "Work shop", "", "enabled")],
            ),
            (
                "off".to_string(),
                vec![masked("o1", "o1@x.io", "Hidden", "", "enabled")],
            ),
            (
                "ghost".to_string(),
                vec![masked("g1", "g1@x.io", "Ghost", "", "enabled")],
            ),
        ]);
        let options = from_options_for(&cfg, &identities);
        let groups = masked_groups(&cfg, &options, &masked);

        Model {
            cfg,
            masked,
            options,
            groups,
        }
    }

    #[test]
    fn masked_groups_follow_the_account_address() {
        let m = model(true);
        let summary = |groups: &[MaskedGroup]| {
            groups
                .iter()
                .map(|g| {
                    (
                        g.account_id.clone(),
                        g.parent,
                        g.list.iter().map(|e| e.id.clone()).collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };

        // Options: Other (0), Home (1), Work (2); the group follows Home, not Other.
        assert_eq!(
            summary(&m.groups),
            [
                (
                    "default".to_string(),
                    1,
                    vec!["m1".into(), "m2".into(), "m3".into()]
                ),
                ("work".to_string(), 2, vec!["w1".into()]),
            ]
        );

        let bare = model(false);

        assert_eq!(
            summary(&bare.groups),
            [(
                "default".to_string(),
                1,
                vec!["m1".into(), "m2".into(), "m3".into()]
            )]
        );
    }

    #[test]
    fn masked_rows_sit_under_the_account_address() {
        let m = model(true);
        let rows = |open, query| menu_rows(&m.options, &m.groups, open, query);
        let masked_rows = |indexes: &[usize]| {
            indexes
                .iter()
                .map(|&index| MenuRow::Masked { group: 0, index })
                .collect::<Vec<_>>()
        };
        let under = |mut head: Vec<MenuRow>, middle: Vec<MenuRow>| {
            head.extend(middle);
            head.extend([
                MenuRow::Identity(2),
                MenuRow::Group {
                    group: 1,
                    open: false,
                },
            ]);

            head
        };
        let top = vec![MenuRow::Identity(0), MenuRow::Identity(1)];
        let open = |mut rest: Vec<MenuRow>| {
            let mut v = vec![
                MenuRow::Group {
                    group: 0,
                    open: true,
                },
                MenuRow::Filter { group: 0 },
            ];

            v.append(&mut rest);

            v
        };

        assert_eq!(
            rows(None, ""),
            [
                MenuRow::Identity(0),
                MenuRow::Identity(1),
                MenuRow::Group {
                    group: 0,
                    open: false
                },
                MenuRow::Identity(2),
                MenuRow::Group {
                    group: 1,
                    open: false
                },
            ]
        );
        assert_eq!(
            rows(Some(0), ""),
            under(top.clone(), open(masked_rows(&[0, 1, 2])))
        );
        assert_eq!(
            rows(Some(0), "FORUM"),
            under(top.clone(), open(masked_rows(&[2])))
        );
        assert_eq!(
            rows(Some(0), "zzz"),
            under(top, open(vec![MenuRow::NoMatch { group: 0 }]))
        );
    }

    #[test]
    fn masked_filter_matches_description_domain_and_email() {
        let list = &model(true).groups[0].list;

        assert_eq!(filter_masked(list, "shop.example"), [0]);
        assert_eq!(filter_masked(list, "m2@"), [1]);
        assert_eq!(filter_masked(list, "  "), [0, 1, 2]);
    }

    #[test]
    fn resolve_from_prefers_the_draft_account() {
        let m = model(true);
        let draft = |from: Option<&str>| Draft {
            account_id: "default".into(),
            from: from.map(|email| Address {
                name: None,
                email: email.into(),
            }),
            ..Draft::default()
        };
        let resolve =
            |from: Option<&str>| resolve_from(&m.cfg, &m.options, &m.groups, &draft(from));

        assert_eq!(
            resolve(Some("M1@x.io")),
            Some(Resolved::Masked { group: 0, index: 0 })
        );
        // An identity wins over the masked duplicate, which is not offered.
        assert_eq!(resolve(Some("h@x.io")), Some(Resolved::Identity(1)));
        assert_eq!(
            resolve(Some("w1@x.io")),
            Some(Resolved::Masked { group: 1, index: 0 })
        );
        assert_eq!(resolve(Some("o@x.io")), None);
        assert_eq!(resolve(Some("g1@x.io")), None);
        assert_eq!(resolve(None), Some(Resolved::Identity(1)));

        // Masked in `default`, an identity of `work`: the draft's account wins.
        let mut shared = m.masked.clone();

        shared
            .get_mut("default")
            .unwrap()
            .push(masked("sh", "w@x.io", "Shared", "", "enabled"));

        let groups = masked_groups(&m.cfg, &m.options, &shared);

        assert_eq!(
            resolve_from(&m.cfg, &m.options, &groups, &draft(Some("w@x.io"))),
            Some(Resolved::Masked { group: 0, index: 3 })
        );
    }

    #[test]
    fn from_label_shows_a_masked_from() {
        let m = model(true);
        let draft = |from: Option<&str>| Draft {
            account_id: "default".into(),
            from: from.map(|email| Address {
                name: None,
                email: email.into(),
            }),
            ..Draft::default()
        };
        let label = |cfg: &Config, r: Option<Resolved>, d: &Draft| {
            from_label(cfg, &m.options, &m.groups, r.as_ref(), d)
        };
        let shop = Some(Resolved::Masked { group: 0, index: 0 });
        let plain = draft(None);

        assert_eq!(label(&m.cfg, shop.clone(), &plain), "Shop <m1@x.io> — Home");

        let mut one = m.cfg.clone();

        one.accounts[1].enabled = false;

        assert_eq!(label(&one, shop, &plain), "Shop <m1@x.io>");
        assert_eq!(
            label(&one, Some(Resolved::Masked { group: 0, index: 1 }), &plain),
            "m2@x.io <m2@x.io>"
        );
        assert_eq!(label(&m.cfg, None, &draft(Some("z@x.io"))), "z@x.io");
        assert_eq!(label(&m.cfg, None, &plain), "Default Fastmail address");
    }

    #[test]
    fn only_plain_enter_picks_a_masked_address() {
        assert!(picks_first_match("enter", Modifiers::none()));

        for held in [
            Modifiers::control(),
            Modifiers::shift(),
            Modifiers::alt(),
            Modifiers::command(),
        ] {
            assert!(!picks_first_match("enter", held), "{held:?}");
        }

        assert!(!picks_first_match("escape", Modifiers::none()));
    }
}
