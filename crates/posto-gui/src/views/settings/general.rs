//! General page: accounts (provider, credentials, sender, endpoint) and refresh.

use std::future::Future;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputContentType, InputState};
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IndexPath, Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Task, Window, div, px,
};
use posto_core::Error;
use posto_core::config::{Account, Config, ProtonSecret, Provider, Secrets};
use posto_core::gmail::{self, GoogleClient};
use posto_core::proton::{self, Login};

use crate::app::AppState;
use crate::views::input::{Ownership, ValueSync, observe_value};
use crate::views::text;

use super::{SelectOption, SettingsDraft, error_line, hint, section_heading};

/// The first `account-N` id (N from 2) that no account of `cfg` uses.
fn fresh_id(cfg: &Config) -> String {
    (2..)
        .map(|n| format!("account-{n}"))
        .find(|id| cfg.account(id).is_none())
        .unwrap_or_default()
}

/// Edits the selected account of the draft; a stale index is ignored.
fn edit(draft: &Entity<SettingsDraft>, at: usize, cx: &mut App, f: impl FnOnce(&mut Account)) {
    draft.update(cx, |d, cx| {
        if let Some(account) = d.cfg.accounts.get_mut(at) {
            f(account);
            cx.notify();
        }
    });
}

/// The provider as the user knows it.
fn provider_label(provider: Provider) -> &'static str {
    match provider {
        Provider::Jmap => "Fastmail (JMAP)",
        Provider::Proton => "Proton Mail",
        Provider::Gmail => "Gmail",
    }
}

/// Provider dropdown options in display order.
fn provider_options() -> Vec<SelectOption> {
    vec![
        SelectOption::new("jmap", provider_label(Provider::Jmap)),
        SelectOption::new("proton", provider_label(Provider::Proton)),
        SelectOption::new("gmail", provider_label(Provider::Gmail)),
    ]
}

/// Maps `provider` to its index in [`provider_options`].
fn provider_index(provider: Provider) -> IndexPath {
    let row = match provider {
        Provider::Jmap => 0,
        Provider::Proton => 1,
        Provider::Gmail => 2,
    };

    IndexPath::default().row(row)
}

/// A checked Proton sign-in, ready to run.
pub(crate) struct Job {
    /// Proton app version header value.
    pub(crate) version: String,
    /// Login password.
    pub(crate) password: String,
    /// Optional 2FA code.
    pub(crate) totp: Option<String>,
    /// Optional separate mailbox password.
    pub(crate) mailbox: Option<String>,
    /// Monotonic attempt counter identifying this sign-in.
    pub(crate) attempt: u32,
}

/// The Proton sign-in panel and the sign-in it may have running.
///
/// `attempt` numbers sign-ins: it is bumped when one starts and whenever the
/// panel is closed or the selected account changes, so a login that returns
/// after that finds its number stale and stores nothing.
pub(crate) struct SignIn {
    /// Whether the inline Proton sign-in panel is open.
    pub(crate) open: bool,
    /// Password currently typed in the panel.
    pub(crate) password: String,
    /// Two-factor code currently typed in the panel.
    pub(crate) totp: String,
    /// Whether the separate mailbox password field is enabled.
    pub(crate) separate: bool,
    /// Separate mailbox password currently typed in the panel.
    pub(crate) mailbox: String,
    /// Error shown below the sign-in panel.
    pub(crate) error: Option<String>,
    /// True while a Proton sign-in network call is running.
    pub(crate) busy: bool,
    /// Monotonic counter invalidating stale sign-ins.
    pub(crate) attempt: u32,
    /// Bumped after a stored login, to re-read the signed-in state.
    pub(crate) rev: u32,
    /// Running foreground task bridged to Tokio; dropped on reset/close.
    pub(crate) task: Option<Task<()>>,
}

/// Target account and entities updated when a sign-in completes.
pub(crate) struct SignInTarget<'a> {
    /// Central application state.
    pub(crate) state: &'a Entity<AppState>,
    /// Shared settings draft.
    pub(crate) draft: &'a Entity<SettingsDraft>,
    /// Local account slug being signed in.
    pub(crate) id: &'a str,
}

impl SignIn {
    /// Creates an empty, closed [`SignIn`] state.
    pub(crate) fn new() -> SignIn {
        SignIn {
            open: false,
            password: String::new(),
            totp: String::new(),
            separate: false,
            mailbox: String::new(),
            error: None,
            busy: false,
            attempt: 0,
            rev: 0,
            task: None,
        }
    }

    /// Closes the panel, forgets what was typed and discards a pending sign-in.
    pub(crate) fn reset(&mut self) {
        self.attempt += 1;
        self.open = false;
        self.busy = false;
        self.error = None;
        self.task = None;
        self.clear_inputs();
    }

    /// Opens the empty panel, or closes it.
    pub(crate) fn toggle(&mut self) {
        let was_open = self.open;

        self.reset();
        self.open = !was_open;
    }

    /// Empties both password buffers.
    pub(crate) fn clear_passwords(&mut self) {
        self.password.clear();
        self.mailbox.clear();
    }

    /// Empties every typed sign-in field.
    pub(crate) fn clear_inputs(&mut self) {
        self.clear_passwords();
        self.totp.clear();
        self.separate = false;
    }

    /// Checks what is typed and, when a login can run, numbers it and marks
    /// the panel busy. A refusal shows its error with the panel left open and
    /// both passwords cleared.
    pub(crate) fn prepare(&mut self, version: Option<String>) -> Option<Job> {
        match self.preflight(version) {
            Ok(job) => {
                self.attempt += 1;
                self.busy = true;
                self.error = None;

                Some(Job {
                    attempt: self.attempt,
                    ..job
                })
            }
            Err(e) => {
                self.clear_passwords();
                self.error = Some(e.into());
                None
            }
        }
    }

    /// Validates the typed sign-in fields without mutating panel state.
    fn preflight(&self, version: Option<String>) -> std::result::Result<Job, &'static str> {
        let password = self.password.clone();

        if password.is_empty() {
            return Err("Enter the password");
        }

        let version = version.ok_or("Set [proton] app_version in config.toml first")?;

        Ok(Job {
            version,
            password,
            totp: Some(self.totp.trim().to_string()).filter(|t| !t.is_empty()),
            mailbox: self
                .separate
                .then(|| self.mailbox.clone())
                .filter(|m| !m.is_empty()),
            attempt: 0,
        })
    }

    /// Lands the result of login number `attempt`: stores the login through
    /// `store` and shows it, or shows the error. Does nothing when the
    /// attempt was discarded meanwhile.
    pub(crate) fn finish(
        &mut self,
        target: SignInTarget<'_>,
        attempt: u32,
        result: posto_core::Result<Login>,
        store: impl FnOnce(&str, &ProtonSecret) -> posto_core::Result<u64>,
        cx: &mut App,
    ) {
        if self.attempt != attempt {
            return;
        }

        self.busy = false;
        self.task = None;
        self.clear_inputs();

        match result.and_then(|login| {
            let Login {
                session,
                mailbox_password,
                email,
            } = login;

            store(
                target.id,
                &ProtonSecret {
                    session,
                    mailbox_password,
                    generation: 0,
                },
            )
            .map(|_| email)
        }) {
            Ok(email) => self.signed_in(target.state, target.draft, target.id, &email, cx),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    /// After the login was stored: closes the panel, then runs the shared ending.
    fn signed_in(
        &mut self,
        state: &Entity<AppState>,
        draft: &Entity<SettingsDraft>,
        id: &str,
        email: &str,
        cx: &mut App,
    ) {
        self.open = false;
        self.error = None;
        self.rev += 1;
        finish_sign_in(state, draft, id, email, cx);
    }
}

/// The ending every sign-in shares once its credential is stored: clears the
/// missing-token banner, fills an empty sender address (draft and backend,
/// saved when the config file is writable), drops old connections and starts
/// a sync.
pub(crate) fn finish_sign_in(
    state: &Entity<AppState>,
    draft: &Entity<SettingsDraft>,
    id: &str,
    email: &str,
    cx: &mut App,
) {
    if !email.is_empty() {
        draft.update(cx, |d, cx| {
            if let Some(a) = d.cfg.accounts.iter_mut().find(|a| a.id == id)
                && a.email.trim().is_empty()
            {
                a.email = email.to_string();
                d.email_fill_rev += 1;
                cx.notify();
            }
        });
    }

    state.update(cx, |s, cx| {
        s.needs_token = false;

        let filled = !email.is_empty()
            && s.backend
                .cfg
                .accounts
                .iter_mut()
                .find(|a| a.id == id)
                .is_some_and(|a| {
                    let empty = a.email.is_empty();

                    if empty {
                        a.email = email.to_string();
                    }

                    empty
                });
        let save_error = if filled && !s.backend.ui_test && s.backend.config_error.is_none() {
            s.backend.cfg.save().err()
        } else {
            None
        };
        let name = s
            .backend
            .cfg
            .account(id)
            .map_or(id, Account::display_name)
            .to_string();

        s.reset_clients(cx);

        match save_error {
            Some(e) => s.set_status(format!("Signed in, but config.toml was not saved: {e}"), cx),
            None => s.set_status(format!("Signed in to {name}"), cx),
        }

        s.sync_soon(cx);
    });
}

/// Opens `url` in the user's browser. A failure is ignored: the panel shows
/// the address too.
pub fn open_browser(url: &str) {
    let child = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();

    if let Ok(mut child) = child {
        // Reaps the child so it does not stay a zombie.
        std::thread::spawn(move || child.wait());
    }
}

/// The Google sign-in panel and the sign-in it may have running.
///
/// `attempt` numbers sign-ins like [`SignIn`]'s does; `task` holds the running
/// login so Cancel drops its future and with it the loopback listener.
pub(crate) struct GoogleSignIn {
    /// True while a Google OAuth loopback sign-in is in progress.
    pub(crate) busy: bool,
    /// The consent address, once the login has built it.
    pub(crate) url: Option<String>,
    /// Error shown below the sign-in panel.
    pub(crate) error: Option<String>,
    /// Monotonic counter invalidating stale sign-ins.
    pub(crate) attempt: u32,
    /// Bumped after a stored login, to re-read the signed-in state.
    pub(crate) rev: u32,
    /// Foreground task driving the bridged login; dropping cancels the Tokio task.
    pub(crate) task: Option<Task<()>>,
}

impl GoogleSignIn {
    /// Creates an idle [`GoogleSignIn`] state.
    pub(crate) fn new() -> GoogleSignIn {
        GoogleSignIn {
            busy: false,
            url: None,
            error: None,
            attempt: 0,
            rev: 0,
            task: None,
        }
    }

    /// Discards a running sign-in: its result will be stale and its future is
    /// dropped.
    pub(crate) fn cancel(&mut self) {
        self.attempt += 1;
        self.busy = false;
        self.url = None;
        self.error = None;
        self.task = None;
    }

    /// Lands the result of login number `attempt`: stores the refresh token
    /// through `store` and finishes the sign-in, or shows the error. Does
    /// nothing when the attempt was discarded meanwhile.
    pub(crate) fn finish(
        &mut self,
        target: SignInTarget<'_>,
        attempt: u32,
        result: posto_core::Result<gmail::Login>,
        store: impl FnOnce(&str, &str) -> posto_core::Result<()>,
        cx: &mut App,
    ) {
        if self.attempt != attempt {
            return;
        }

        self.busy = false;
        self.url = None;
        self.task = None;

        let still_gmail = target
            .state
            .read(cx)
            .backend
            .cfg
            .account(target.id)
            .is_some_and(|a| a.provider == Provider::Gmail);

        if !still_gmail {
            self.error = Some("The account changed during sign-in; nothing was stored.".into());

            return;
        }

        match result.and_then(|login| store(target.id, &login.refresh_token).map(|_| login.email)) {
            Ok(email) => {
                self.error = None;
                self.rev += 1;
                finish_sign_in(target.state, target.draft, target.id, &email, cx);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }
}

/// One conditional input entity with its sync handle and subscriptions.
type OwnedInput = (Entity<InputState>, ValueSync, Vec<Subscription>);

/// General settings page entity.
pub struct GeneralPage {
    /// Central application state.
    state: Entity<AppState>,
    /// Shared settings draft.
    draft: Entity<SettingsDraft>,
    /// Index of the selected account in `draft.cfg.accounts`.
    selected: usize,
    /// Generation bumped whenever account form fields are rebuilt.
    field_gen: u64,
    /// Whether the inline JMAP API token panel is open.
    token_open: bool,
    /// Unsaved JMAP API token typed in the inline field.
    token_value: String,
    /// Transient masked input for the JMAP token; dropped when closed.
    token_input: Option<OwnedInput>,
    /// Bumped after storing a JMAP token to re-read credential state.
    token_rev: u32,
    /// Error from saving the JMAP token.
    token_error: Option<String>,
    /// Whether the inline account-removal confirmation is shown.
    confirm_remove: bool,
    /// Proton sign-in panel state.
    sign_in: SignIn,
    /// Generation bumped whenever the Proton sign-in panel is opened, reset, or closed.
    proton_panel_gen: u64,
    /// Generation bumped whenever the Proton mailbox-password input is created or dropped.
    proton_mailbox_gen: u64,
    /// Transient masked password input for Proton sign-in.
    proton_password_input: Option<OwnedInput>,
    /// Transient TOTP input for Proton sign-in.
    proton_totp_input: Option<OwnedInput>,
    /// Transient masked mailbox-password input for Proton sign-in.
    proton_mailbox_input: Option<OwnedInput>,
    /// Google OAuth sign-in panel state.
    google: GoogleSignIn,
    /// Transient read-only input displaying the Google consent URL.
    google_url_input: Option<Entity<InputState>>,
    /// Display name input for the selected account.
    name_input: Option<(Entity<InputState>, ValueSync)>,
    /// Sender email input for the selected account.
    email_input: Option<(Entity<InputState>, ValueSync)>,
    /// Proton username input (present only for Proton accounts).
    username_input: Option<(Entity<InputState>, ValueSync)>,
    /// JMAP session URL input (present only for JMAP accounts).
    session_url_input: Option<(Entity<InputState>, ValueSync)>,
    /// Account slug input (present only for unsaved accounts).
    id_input: Option<(Entity<InputState>, ValueSync)>,
    /// Provider select (present only for unsaved accounts).
    provider_select: Option<Entity<SelectState<Vec<SelectOption>>>>,
    /// Subscriptions owned by the current account's fields.
    account_subs: Vec<Subscription>,
    /// Background refresh interval input.
    refresh_input: Entity<InputState>,
    /// Last `email_fill_rev` observed from `draft`.
    last_email_fill_rev: u64,
    /// Persistent subscriptions on `draft`, `state`, and `refresh_input`.
    _subs: Vec<Subscription>,
}

impl GeneralPage {
    /// Creates a [`GeneralPage`] bound to `state` and `draft`.
    pub(crate) fn new(
        state: Entity<AppState>,
        draft: Entity<SettingsDraft>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (refresh_minutes, email_fill_rev) = {
            let d = draft.read(cx);

            (d.cfg.sync.refresh_minutes, d.email_fill_rev)
        };
        let refresh_input =
            cx.new(|cx| InputState::new(window, cx).default_value(refresh_minutes.to_string()));
        let mut subs = Vec::new();
        let (_refresh_sync, refresh_subs) = observe_value(
            &refresh_input,
            window,
            cx,
            |_, _| Ownership::Current,
            |this: &mut Self, value, _, cx| {
                if let Ok(n) = value.trim().parse::<u32>() {
                    this.draft.update(cx, |d, cx| {
                        d.cfg.sync.refresh_minutes = n;
                        cx.notify();
                    });
                }
            },
        );
        subs.extend(refresh_subs);
        subs.push(cx.observe_in(&draft, window, |this, draft, window, cx| {
            let fill_rev = draft.read(cx).email_fill_rev;

            if fill_rev != this.last_email_fill_rev {
                this.last_email_fill_rev = fill_rev;
                let email = {
                    let d = draft.read(cx);
                    let at = this.selected.min(d.cfg.accounts.len().saturating_sub(1));

                    d.cfg.accounts.get(at).map(|a| a.email.clone())
                };

                if let (Some(email), Some((input, sync))) = (email, &this.email_input) {
                    sync.set_value(input, email, window, cx);
                }
            }

            cx.notify();
        }));
        subs.push(cx.observe(&state, |_, _, cx| cx.notify()));

        let mut page = Self {
            state,
            draft,
            selected: 0,
            field_gen: 0,
            token_open: false,
            token_value: String::new(),
            token_input: None,
            token_rev: 0,
            token_error: None,
            confirm_remove: false,
            sign_in: SignIn::new(),
            proton_panel_gen: 0,
            proton_mailbox_gen: 0,
            proton_password_input: None,
            proton_totp_input: None,
            proton_mailbox_input: None,
            google: GoogleSignIn::new(),
            google_url_input: None,
            name_input: None,
            email_input: None,
            username_input: None,
            session_url_input: None,
            id_input: None,
            provider_select: None,
            account_subs: Vec::new(),
            refresh_input,
            last_email_fill_rev: email_fill_rev,
            _subs: subs,
        };

        page.rebuild_account_fields(window, cx);
        page
    }

    /// Clamps `self.selected` to the current account list length.
    fn current_index(&self, cx: &App) -> usize {
        let len = self.draft.read(cx).cfg.accounts.len();

        self.selected.min(len.saturating_sub(1))
    }

    /// Rebuilds the per-account input entities for the selected account so
    /// conditional fields exist only while visible and carry fresh values.
    fn rebuild_account_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.field_gen += 1;
        let gen_id = self.field_gen;
        let at = self.current_index(cx);
        let account = self.draft.read(cx).cfg.accounts.get(at).cloned();

        self.account_subs.clear();
        self.name_input = None;
        self.email_input = None;
        self.username_input = None;
        self.session_url_input = None;
        self.id_input = None;
        self.provider_select = None;

        let Some(account) = account else {
            return;
        };
        let saved = self
            .state
            .read(cx)
            .backend
            .cfg
            .account(&account.id)
            .is_some();
        let proton = account.provider == Provider::Proton;
        let gmail = account.provider == Provider::Gmail;

        let name_input = cx.new(|cx| InputState::new(window, cx).default_value(account.name));
        let (name_sync, name_subs) = observe_value(
            &name_input,
            window,
            cx,
            move |this: &mut Self, _| {
                if this.field_gen == gen_id {
                    Ownership::Current
                } else {
                    Ownership::Stale
                }
            },
            move |this: &mut Self, value, _, cx| edit(&this.draft, at, cx, |a| a.name = value),
        );
        self.account_subs.extend(name_subs);
        self.name_input = Some((name_input, name_sync));

        let email_input = cx.new(|cx| InputState::new(window, cx).default_value(account.email));
        let (email_sync, email_subs) = observe_value(
            &email_input,
            window,
            cx,
            move |this: &mut Self, _| {
                if this.field_gen == gen_id {
                    Ownership::Current
                } else {
                    Ownership::Stale
                }
            },
            move |this: &mut Self, value, _, cx| edit(&this.draft, at, cx, |a| a.email = value),
        );
        self.account_subs.extend(email_subs);
        self.email_input = Some((email_input, email_sync));

        if proton {
            let username_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("login name; empty = the email address")
                    .default_value(account.username)
            });
            let (sync, subs) = observe_value(
                &username_input,
                window,
                cx,
                move |this: &mut Self, _| {
                    if this.field_gen == gen_id {
                        Ownership::Current
                    } else {
                        Ownership::Stale
                    }
                },
                move |this: &mut Self, value, _, cx| {
                    edit(&this.draft, at, cx, |a| a.username = value);
                },
            );
            self.account_subs.extend(subs);
            self.username_input = Some((username_input, sync));
        } else if !gmail {
            let session_url_input =
                cx.new(|cx| InputState::new(window, cx).default_value(account.session_url));
            let (sync, subs) = observe_value(
                &session_url_input,
                window,
                cx,
                move |this: &mut Self, _| {
                    if this.field_gen == gen_id {
                        Ownership::Current
                    } else {
                        Ownership::Stale
                    }
                },
                move |this: &mut Self, value, _, cx| {
                    edit(&this.draft, at, cx, |a| a.session_url = value);
                },
            );
            self.account_subs.extend(subs);
            self.session_url_input = Some((session_url_input, sync));
        }

        if !saved {
            let id_input = cx.new(|cx| InputState::new(window, cx).default_value(account.id));
            let (sync, subs) = observe_value(
                &id_input,
                window,
                cx,
                move |this: &mut Self, _| {
                    if this.field_gen == gen_id {
                        Ownership::Current
                    } else {
                        Ownership::Stale
                    }
                },
                move |this: &mut Self, value, _, cx| edit(&this.draft, at, cx, |a| a.id = value),
            );
            self.account_subs.extend(subs);
            self.id_input = Some((id_input, sync));

            let provider_select = cx.new(|cx| {
                SelectState::new(
                    provider_options(),
                    Some(provider_index(account.provider)),
                    window,
                    cx,
                )
            });
            let sub = cx.subscribe_in(
                &provider_select,
                window,
                move |this, _, event: &SelectEvent<Vec<SelectOption>>, window, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        let next = match value.as_ref() {
                            "proton" => Provider::Proton,
                            "gmail" => Provider::Gmail,
                            _ => Provider::Jmap,
                        };

                        edit(&this.draft, at, cx, |a| {
                            a.provider = next;
                            a.session_url = Account::default().session_url;
                        });
                        this.rebuild_account_fields(window, cx);
                        cx.notify();
                    }
                },
            );

            self.account_subs.push(sub);
            self.provider_select = Some(provider_select);
        }
    }

    /// Resets transient credential panels and rebuilds fields for the newly selected account.
    fn select_account(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        self.close_token_panel();
        self.reset_proton_panel();
        self.cancel_google();
        self.confirm_remove = false;
        self.rebuild_account_fields(window, cx);
        cx.notify();
    }

    /// Appends a new JMAP account to the draft and selects it.
    fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_index = self.draft.update(cx, |d, cx| {
            let id = fresh_id(&d.cfg);

            d.cfg.accounts.push(Account::new(&id, ""));
            cx.notify();

            d.cfg.accounts.len() - 1
        });

        self.select_account(next_index, window, cx);
    }

    /// Removes the selected account from the draft when more than one exists.
    fn remove_selected_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.current_index(cx);

        self.draft.update(cx, |d, cx| {
            if at < d.cfg.accounts.len() && d.cfg.accounts.len() > 1 {
                d.cfg.accounts.remove(at);
                cx.notify();
            }
        });
        self.select_account(0, window, cx);
    }

    /// Closes the inline JMAP token input and drops its entity.
    fn close_token_panel(&mut self) {
        self.token_open = false;
        self.token_input = None;
    }

    /// Toggles the inline JMAP API token panel, focusing the input when opened.
    fn toggle_token_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token_open {
            self.close_token_panel();
        } else {
            self.token_open = true;
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste API token")
                    .masked(true)
                    .default_value(self.token_value.clone())
            });
            let (sync, subs) = observe_value(
                &input,
                window,
                cx,
                |this: &mut Self, _| {
                    if this.token_open {
                        Ownership::Current
                    } else {
                        Ownership::Stale
                    }
                },
                |this: &mut Self, value, _, cx| {
                    this.token_value = value;
                    cx.notify();
                },
            );

            input.update(cx, |state, cx| state.focus(window, cx));
            self.token_input = Some((input, sync, subs));
        }

        cx.notify();
    }

    /// Stores the entered JMAP token in `secrets.toml` (skipped in UI test mode).
    fn save_token(&mut self, id: &str, cx: &mut Context<Self>) {
        let token = self.token_value.trim().to_string();

        if token.is_empty() {
            self.token_error = Some("Enter a token first".into());
            cx.notify();

            return;
        }

        if self.state.read(cx).backend.ui_test {
            self.state.update(cx, |s, cx| {
                s.set_status("UI test mode: the token is not stored.", cx);
            });
            self.close_token_panel();
            self.token_value.clear();
            cx.notify();

            return;
        }

        match Secrets::set_token(id, &token) {
            Ok(()) => {
                self.token_rev += 1;
                self.token_error = None;
                self.close_token_panel();
                self.token_value.clear();
                self.state.update(cx, |s, cx| {
                    s.needs_token = false;
                    s.reset_clients(cx);
                    s.sync_soon(cx);
                });
            }
            Err(e) => {
                self.token_error = Some(e.to_string());
            }
        }

        cx.notify();
    }

    /// Resets the Proton sign-in panel and drops its input entities.
    fn reset_proton_panel(&mut self) {
        self.sign_in.reset();
        self.proton_panel_gen += 1;
        self.proton_mailbox_gen += 1;
        self.proton_password_input = None;
        self.proton_totp_input = None;
        self.proton_mailbox_input = None;
    }

    /// Toggles the Proton sign-in panel and builds or drops its fields.
    fn toggle_proton_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sign_in.toggle();
        self.proton_panel_gen += 1;
        self.proton_mailbox_gen += 1;
        self.proton_password_input = None;
        self.proton_totp_input = None;
        self.proton_mailbox_input = None;

        if self.sign_in.open {
            let panel_gen = self.proton_panel_gen;
            let password = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Password")
                    .masked(true)
            });
            let (pw_sync, pw_subs) = observe_value(
                &password,
                window,
                cx,
                move |this: &mut Self, _| {
                    if !this.sign_in.open || this.proton_panel_gen != panel_gen {
                        Ownership::Stale
                    } else {
                        Ownership::Current
                    }
                },
                |this: &mut Self, value, _, cx| {
                    this.sign_in.password = value;
                    cx.notify();
                },
            );

            password.update(cx, |state, cx| state.focus(window, cx));
            self.proton_password_input = Some((password, pw_sync, pw_subs));

            let totp = cx
                .new(|cx| InputState::new(window, cx).placeholder("Two-factor code (if enabled)"));
            let (totp_sync, totp_subs) = observe_value(
                &totp,
                window,
                cx,
                move |this: &mut Self, _| {
                    if !this.sign_in.open || this.proton_panel_gen != panel_gen {
                        Ownership::Stale
                    } else {
                        Ownership::Current
                    }
                },
                |this: &mut Self, value, _, cx| {
                    this.sign_in.totp = value;
                    cx.notify();
                },
            );
            self.proton_totp_input = Some((totp, totp_sync, totp_subs));
        }

        cx.notify();
    }

    /// Toggles the separate Proton mailbox-password checkbox and creates or drops its field.
    fn set_proton_separate(&mut self, separate: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.sign_in.separate = separate;

        if separate && self.sign_in.open {
            if self.proton_mailbox_input.is_none() {
                self.proton_mailbox_gen += 1;
                let mailbox_gen = self.proton_mailbox_gen;
                let mailbox = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("Mailbox password")
                        .masked(true)
                        .default_value(self.sign_in.mailbox.clone())
                });
                let (sync, subs) = observe_value(
                    &mailbox,
                    window,
                    cx,
                    move |this: &mut Self, _| {
                        if !this.sign_in.open
                            || !this.sign_in.separate
                            || this.proton_mailbox_gen != mailbox_gen
                        {
                            Ownership::Stale
                        } else {
                            Ownership::Current
                        }
                    },
                    |this: &mut Self, value, _, cx| {
                        this.sign_in.mailbox = value;
                        cx.notify();
                    },
                );

                self.proton_mailbox_input = Some((mailbox, sync, subs));
            }
        } else {
            self.proton_mailbox_gen += 1;
            self.proton_mailbox_input = None;
        }

        cx.notify();
    }

    /// Syncs the cleared Proton password buffers into any mounted password inputs.
    fn sync_proton_inputs(&mut self, window: &mut Window, cx: &mut App) {
        if let Some((input, sync, _)) = &self.proton_password_input {
            sync.set_value(input, self.sign_in.password.clone(), window, cx);
        }

        if let Some((input, sync, _)) = &self.proton_mailbox_input {
            sync.set_value(input, self.sign_in.mailbox.clone(), window, cx);
        }

        if let Some((input, sync, _)) = &self.proton_totp_input {
            sync.set_value(input, self.sign_in.totp.clone(), window, cx);
        }

        if !self.sign_in.open {
            self.proton_panel_gen += 1;
            self.proton_mailbox_gen += 1;
            self.proton_password_input = None;
            self.proton_totp_input = None;
            self.proton_mailbox_input = None;
        } else if !self.sign_in.separate {
            self.proton_mailbox_gen += 1;
            self.proton_mailbox_input = None;
        }
    }

    /// Runs [`SignIn::prepare`] and mirrors cleared passwords into the mounted inputs.
    pub(crate) fn prepare_proton(
        &mut self,
        version: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Job> {
        let job = self.sign_in.prepare(version);

        if job.is_none() {
            self.sync_proton_inputs(window, cx);
        }

        cx.notify();
        job
    }

    /// Applies a completed Proton login result to the panel and mirrors cleared
    /// fields into any mounted inputs.
    pub(crate) fn finish_proton(
        &mut self,
        account_id: &str,
        attempt: u32,
        result: posto_core::Result<Login>,
        store: impl FnOnce(&str, &ProtonSecret) -> posto_core::Result<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        let draft = self.draft.clone();

        self.sign_in.finish(
            SignInTarget {
                state: &state,
                draft: &draft,
                id: account_id,
            },
            attempt,
            result,
            store,
            cx,
        );
        self.sync_proton_inputs(window, cx);
        cx.notify();
    }

    /// Starts a Proton sign-in for `account` over the Tokio bridge.
    fn start_proton(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        if self.sign_in.busy {
            return;
        }

        if self.state.read(cx).backend.ui_test {
            self.state.update(cx, |s, cx| {
                s.set_status("UI test mode: nothing is stored.", cx);
            });
            self.reset_proton_panel();
            cx.notify();

            return;
        }

        let version = self.state.read(cx).backend.cfg.proton_app_version();
        let Some(job) = self.prepare_proton(version, window, cx) else {
            return;
        };
        let tokio = self.state.read(cx).tokio.clone();
        let login_name = account.login_name().to_string();
        let account_id = account.id.clone();
        let attempt = job.attempt;
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = match tokio
                .run(async move {
                    proton::login(
                        &job.version,
                        &login_name,
                        &job.password,
                        job.totp.as_deref(),
                        job.mailbox.as_deref(),
                    )
                    .await
                })
                .await
            {
                Ok(res) => res,
                Err(panicked) => Err(Error::from(panicked)),
            };

            let _ = this.update_in(cx, |page, window, cx| {
                page.finish_proton(
                    &account_id,
                    attempt,
                    result,
                    Secrets::set_proton,
                    window,
                    cx,
                );
            });
        });

        self.sign_in.task = Some(task);
        cx.notify();
    }

    /// Cancels any running Google sign-in and drops its read-only URL input.
    pub(crate) fn cancel_google(&mut self) {
        self.google.cancel();
        self.google_url_input = None;
    }

    /// Creates or updates the read-only input displaying the Google consent URL.
    fn sync_google_url_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.google.url {
            Some(url) => {
                let url = url.clone();

                match &self.google_url_input {
                    Some(input) => {
                        input.update(cx, |state, cx| {
                            if state.value().as_str() != url {
                                state.set_value(url, window, cx);
                            }
                        });
                    }
                    None => {
                        let input = cx.new(|cx| InputState::new(window, cx).default_value(url));

                        self.google_url_input = Some(input);
                    }
                }
            }
            None => {
                self.google_url_input = None;
            }
        }
    }

    /// Starts a Google sign-in for the saved Gmail account `id`.
    fn start_google(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.google.busy {
            return;
        }

        // The saved account, not the draft: an unsaved edit must not choose
        // the Google account.
        let saved = self.state.read(cx).backend.cfg.account(id).cloned();
        let Some(saved) = saved.filter(|a| a.provider == Provider::Gmail) else {
            return;
        };

        if self.state.read(cx).backend.ui_test {
            self.state.update(cx, |s, cx| {
                s.set_status("UI test mode: nothing is stored.", cx);
            });

            return;
        }

        let client = match GoogleClient::load(&posto_core::config::google_client_path()) {
            Ok(client) => client,
            Err(e) => {
                self.google.error = Some(e.to_string());
                cx.notify();

                return;
            }
        };
        let email = saved.email.clone();

        self.start_google_with(
            &saved.id,
            move |open| async move { gmail::login(&client, &email, open).await },
            Secrets::set_gmail,
            window,
            cx,
        );
    }

    /// Runs a Google sign-in attempt using `run_login` on the Tokio bridge and
    /// `store` to persist the resulting refresh token.
    pub(crate) fn start_google_with<F, Fut>(
        &mut self,
        id: &str,
        run_login: F,
        store: impl FnOnce(&str, &str) -> posto_core::Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(Box<dyn FnOnce(&str) + Send>) -> Fut + Send + 'static,
        Fut: Future<Output = posto_core::Result<gmail::Login>> + Send + 'static,
    {
        self.google.attempt += 1;
        self.google.busy = true;
        self.google.error = None;
        self.google.url = None;
        self.google_url_input = None;

        let attempt = self.google.attempt;
        let id = id.to_string();
        let (tokio, browser_opener) = {
            let s = self.state.read(cx);

            (s.tokio.clone(), s.browser_opener.clone())
        };
        let (url_tx, url_rx) = tokio::sync::oneshot::channel::<String>();
        let url_task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(u) = url_rx.await {
                let _ = this.update_in(cx, |page, window, cx| {
                    if page.google.attempt == attempt && page.google.busy {
                        page.google.url = Some(u);
                        page.sync_google_url_input(window, cx);
                        cx.notify();
                    }
                });
            }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let _url_task = url_task;
            let open: Box<dyn FnOnce(&str) + Send> = Box::new(move |u: &str| {
                let _ = url_tx.send(u.to_string());
                browser_opener(u);
            });
            let result = match tokio.run(run_login(open)).await {
                Ok(res) => res,
                Err(panicked) => Err(Error::from(panicked)),
            };

            let _ = this.update_in(cx, |page, window, cx| {
                let state = page.state.clone();
                let draft = page.draft.clone();

                page.google.finish(
                    SignInTarget {
                        state: &state,
                        draft: &draft,
                        id: &id,
                    },
                    attempt,
                    result,
                    store,
                    cx,
                );
                page.sync_google_url_input(window, cx);
                cx.notify();
            });
        });

        self.google.task = Some(task);
        cx.notify();
    }

    /// Returns the mounted Proton password [`InputState`] for tests.
    #[cfg(test)]
    pub(crate) fn proton_password_state(&self) -> Option<Entity<InputState>> {
        self.proton_password_input
            .as_ref()
            .map(|(input, _, _)| input.clone())
    }

    /// Returns the mounted Proton separate mailbox-password [`InputState`] for tests.
    #[cfg(test)]
    pub(crate) fn proton_mailbox_state(&self) -> Option<Entity<InputState>> {
        self.proton_mailbox_input
            .as_ref()
            .map(|(input, _, _)| input.clone())
    }

    /// Returns the Proton [`SignIn`] state for tests.
    #[cfg(test)]
    pub(crate) fn sign_in(&self) -> &SignIn {
        &self.sign_in
    }

    /// Returns the [`GoogleSignIn`] state for tests.
    #[cfg(test)]
    pub(crate) fn google(&self) -> &GoogleSignIn {
        &self.google
    }

    /// Returns a mutable reference to the [`GoogleSignIn`] state for tests.
    #[cfg(test)]
    pub(crate) fn google_mut(&mut self) -> &mut GoogleSignIn {
        &mut self.google
    }
}

impl Render for GeneralPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = (self.token_rev, self.sign_in.rev, self.google.rev);
        let cfg = self.draft.read(cx).cfg.clone();
        let at = self.selected.min(cfg.accounts.len().saturating_sub(1));
        let Some(account) = cfg.accounts.get(at).cloned() else {
            return div().into_any_element();
        };
        let (ui_test, saved, token_set, signed_in, google_signed_in) = {
            let b = &self.state.read(cx).backend;
            let saved = b.cfg.account(&account.id).is_some();
            let token_set = !b.ui_test
                && saved
                && Secrets::token_for(&b.cfg, &account.id)
                    .ok()
                    .flatten()
                    .is_some();
            let signed_in =
                !b.ui_test && saved && matches!(Secrets::proton(&account.id), Ok(Some(_)));
            let google_signed_in =
                !b.ui_test && saved && matches!(Secrets::gmail(&account.id), Ok(Some(_)));

            (b.ui_test, saved, token_set, signed_in, google_signed_in)
        };
        let _ = ui_test;
        let proton = account.provider == Provider::Proton;
        let gmail = account.provider == Provider::Gmail;
        let removable = cfg.accounts.len() > 1;
        let account_buttons: Vec<_> = cfg
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let label = if a.enabled {
                    a.display_name().to_string()
                } else {
                    format!("{} (off)", a.display_name())
                };

                Button::new(("account-item", i))
                    .ghost()
                    .small()
                    .w_full()
                    .selected(i == at)
                    .accessibility_label(label.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .child(text::text(label)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_account(i, window, cx);
                    }))
            })
            .collect();
        let draft_for_enable = self.draft.clone();
        let email_hint = if proton {
            "Replies and drafts use the Proton address matching this address."
        } else if gmail {
            "Replies and drafts use the Gmail send-as address matching this address. Empty: filled in at sign-in."
        } else {
            "Replies and drafts use the Fastmail identity matching this address."
        };
        let unsaved_hint = if proton {
            "Lower-case letters, digits and '-'. Save the settings, then sign in."
        } else if gmail {
            "Lower-case letters, digits and '-'. Save the settings, then sign in with Google."
        } else {
            "Lower-case letters, digits and '-'. Save the settings, then set the token."
        };
        let account_for_proton = account.clone();
        let id_for_google = account.id.clone();
        let id_for_token = account.id.clone();
        let remove_confirm_label = format!("Remove {} and its cached mail", account.display_name());

        v_flex()
            .w_full()
            .gap(px(12.0))
            .child(section_heading("Accounts", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px(16.0))
                    .child(
                        v_flex()
                            .flex_none()
                            .w(px(160.0))
                            .gap(px(4.0))
                            .children(account_buttons)
                            .child(text::labelled(
                                Button::new("add-account")
                                    .ghost()
                                    .small()
                                    .w_full()
                                    .label("+ Add account")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_account(window, cx);
                                    })),
                                "+ Add account",
                            )),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(10.0))
                            .when_some(self.name_input.as_ref().map(|(i, _)| i.clone()), |this, input| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(div().w(px(130.0)).flex_none().child(text::text("Name")))
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Input::new(&input)
                                                    .id("account-name")
                                                    .aria_label("Name")
                                                    .small(),
                                            ),
                                        ),
                                )
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(div().w(px(130.0)).flex_none().child(text::text("Provider")))
                                    .child(if saved {
                                        div()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(provider_label(account.provider)))
                                            .into_any_element()
                                    } else if let Some(select) = &self.provider_select {
                                        div()
                                            .w(px(200.0))
                                            .child(
                                                Select::new(select)
                                                    .id("account-provider")
                                                    .small()
                                                    .accessibility_label("Provider"),
                                            )
                                            .into_any_element()
                                    } else {
                                        div().into_any_element()
                                    }),
                            )
                            .when_some(self.email_input.as_ref().map(|(i, _)| i.clone()), |this, input| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .w(px(130.0))
                                                .flex_none()
                                                .child(text::text("Sender Email")),
                                        )
                                        .child(
                                            div().flex_1().min_w_0().child(
                                                Input::new(&input)
                                                    .id("account-email")
                                                    .aria_label("Sender Email")
                                                    .small(),
                                            ),
                                        ),
                                )
                            })
                            .child(hint(email_hint, cx))
                            .when_some(
                                proton
                                    .then(|| self.username_input.as_ref().map(|(i, _)| i.clone()))
                                    .flatten(),
                                |this, input| {
                                    this.child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .w(px(130.0))
                                                    .flex_none()
                                                    .child(text::text("Username")),
                                            )
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(&input)
                                                        .id("account-username")
                                                        .aria_label("Username")
                                                        .small(),
                                                ),
                                            ),
                                    )
                                },
                            )
                            .when_some(
                                (!proton && !gmail)
                                    .then(|| self.session_url_input.as_ref().map(|(i, _)| i.clone()))
                                    .flatten(),
                                |this, input| {
                                    this.child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .w(px(130.0))
                                                    .flex_none()
                                                    .child(text::text("Session URL")),
                                            )
                                            .child(
                                                div().flex_1().min_w_0().child(
                                                    Input::new(&input)
                                                        .id("account-session-url")
                                                        .aria_label("Session URL")
                                                        .small(),
                                                ),
                                            ),
                                    )
                                },
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .w(px(130.0))
                                            .flex_none()
                                            .child(text::text("Account id")),
                                    )
                                    .child(if saved {
                                        div()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(account.id.clone()))
                                            .into_any_element()
                                    } else if let Some((input, _)) = &self.id_input {
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                Input::new(input)
                                                    .id("account-id")
                                                    .aria_label("Account id")
                                                    .small(),
                                            )
                                            .into_any_element()
                                    } else {
                                        div().into_any_element()
                                    }),
                            )
                            .when(!saved, |this| this.child(hint(unsaved_hint, cx)))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(
                                        div().w(px(130.0)).flex_none().child(text::text("Enabled")),
                                    )
                                    .child(
                                        Checkbox::new("account-enabled")
                                            .checked(account.enabled)
                                            .accessibility_label("Enabled")
                                            .on_change(move |checked, _, cx| {
                                                let checked = *checked;

                                                edit(&draft_for_enable, at, cx, |a| {
                                                    a.enabled = checked;
                                                });
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(text::text(
                                                "Disabled accounts are not synced or shown.",
                                            )),
                                    ),
                            )
                            .when(proton, |this| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .w(px(130.0))
                                                .flex_none()
                                                .child(text::text("Proton sign-in")),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(text::text(if signed_in {
                                                    "Signed in"
                                                } else {
                                                    "Not signed in"
                                                })),
                                        )
                                        .child(text::labelled(
                                            Button::new("proton-sign-in-toggle")
                                                .small()
                                                .disabled(!saved)
                                                .label("Sign in…")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.toggle_proton_panel(window, cx);
                                                })),
                                            "Sign in…",
                                        )),
                                )
                                .when(self.sign_in.open && saved, |this| {
                                    this.when_some(
                                        self.proton_password_input
                                            .as_ref()
                                            .map(|(i, _, _)| i.clone()),
                                        |this, input| {
                                            this.child(
                                                Input::new(&input)
                                                    .id("proton-password")
                                                    .aria_label("Password")
                                                    .content_type(InputContentType::Password)
                                                    .small(),
                                            )
                                        },
                                    )
                                    .when_some(
                                        self.proton_totp_input
                                            .as_ref()
                                            .map(|(i, _, _)| i.clone()),
                                        |this, input| {
                                            this.child(
                                                Input::new(&input)
                                                    .id("proton-totp")
                                                    .aria_label("Two-factor code (if enabled)")
                                                    .small(),
                                            )
                                        },
                                    )
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap(px(12.0))
                                            .child(text::text("Separate mailbox password"))
                                            .child(
                                                Checkbox::new("proton-separate")
                                                    .checked(self.sign_in.separate)
                                                    .accessibility_label(
                                                        "Separate mailbox password",
                                                    )
                                                    .on_change(cx.listener(
                                                        |this, checked: &bool, window, cx| {
                                                            this.set_proton_separate(
                                                                *checked, window, cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                                    .when_some(
                                        self.sign_in
                                            .separate
                                            .then(|| {
                                                self.proton_mailbox_input
                                                    .as_ref()
                                                    .map(|(i, _, _)| i.clone())
                                            })
                                            .flatten(),
                                        |this, input| {
                                            this.child(
                                                Input::new(&input)
                                                    .id("proton-mailbox-password")
                                                    .aria_label("Mailbox password")
                                                    .content_type(InputContentType::Password)
                                                    .small(),
                                            )
                                        },
                                    )
                                    .child(
                                        h_flex().child(text::labelled(
                                            Button::new("proton-sign-in-submit")
                                                .small()
                                                .disabled(self.sign_in.busy)
                                                .label("Sign in")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.start_proton(
                                                        account_for_proton.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                            "Sign in",
                                        )),
                                    )
                                })
                                .when_some(self.sign_in.error.clone(), |this, e| {
                                    this.child(error_line(e, cx))
                                })
                                .child(hint(
                                    "Posto stores the session and the mailbox password in secrets.toml (mode 0600).",
                                    cx,
                                ))
                            })
                            .when(!proton && gmail, |this| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .w(px(130.0))
                                                .flex_none()
                                                .child(text::text("Google sign-in")),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(text::text(if google_signed_in {
                                                    "Signed in"
                                                } else {
                                                    "Not signed in"
                                                })),
                                        )
                                        .child(text::labelled(
                                            Button::new("google-sign-in-start")
                                                .small()
                                                .disabled(!saved || self.google.busy)
                                                .label("Sign in with Google…")
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.start_google(&id_for_google, window, cx);
                                                })),
                                            "Sign in with Google…",
                                        )),
                                )
                                .when(self.google.busy, |this| {
                                    this.child(hint(
                                        "Finish signing in in your browser. If it did not open, open this address:",
                                        cx,
                                    ))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .gap(px(8.0))
                                            .when_some(
                                                self.google_url_input.clone(),
                                                |row, input| {
                                                    row.child(
                                                        div().flex_1().min_w_0().child(
                                                            Input::new(&input)
                                                                .id("google-sign-in-url")
                                                                .aria_label("Google sign-in URL")
                                                                .readonly(true)
                                                                .small(),
                                                        ),
                                                    )
                                                },
                                            )
                                            .child(text::labelled(
                                                Button::new("google-sign-in-cancel")
                                                    .small()
                                                    .label("Cancel")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.cancel_google();
                                                        cx.notify();
                                                    })),
                                                "Cancel",
                                            )),
                                    )
                                })
                                .when_some(self.google.error.clone(), |this, e| {
                                    this.child(error_line(e, cx))
                                })
                                .child(hint(
                                    "Posto stores the refresh token in secrets.toml (mode 0600).",
                                    cx,
                                ))
                            })
                            .when(!proton && !gmail, |this| {
                                this.child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(12.0))
                                        .child(
                                            div()
                                                .w(px(130.0))
                                                .flex_none()
                                                .child(text::text("Fastmail API token")),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(text::text(if token_set {
                                                    "Token configured"
                                                } else {
                                                    "No token configured"
                                                })),
                                        )
                                        .child(text::labelled(
                                            Button::new("jmap-set-token")
                                                .small()
                                                .disabled(!saved)
                                                .label("Set Token…")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.toggle_token_panel(window, cx);
                                                })),
                                            "Set Token…",
                                        )),
                                )
                                .when_some(
                                    (self.token_open && saved)
                                        .then(|| self.token_input.as_ref().map(|(i, _, _)| i.clone()))
                                        .flatten(),
                                    |this, input| {
                                        this.child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .gap(px(8.0))
                                                .child(
                                                    div().flex_1().min_w_0().child(
                                                        Input::new(&input)
                                                            .id("jmap-token-input")
                                                            .aria_label("Fastmail API token")
                                                            .content_type(
                                                                InputContentType::Password,
                                                            )
                                                            .small(),
                                                    ),
                                                )
                                                .child(text::labelled(
                                                    Button::new("jmap-token-save")
                                                        .small()
                                                        .label("Save")
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.save_token(&id_for_token, cx);
                                                            },
                                                        )),
                                                    "Save",
                                                )),
                                        )
                                    },
                                )
                                .when_some(self.token_error.clone(), |this, e| {
                                    this.child(error_line(e, cx))
                                })
                                .child(hint(
                                    "Stored in secrets.toml in the Posto data folder (mode 0600).",
                                    cx,
                                ))
                            })
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(8.0))
                                    .when(self.confirm_remove, |this| {
                                        this.child(text::labelled(
                                            Button::new("account-remove-confirm")
                                                .danger()
                                                .small()
                                                .label(remove_confirm_label.clone())
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.remove_selected_account(window, cx);
                                                })),
                                            remove_confirm_label,
                                        ))
                                        .child(text::labelled(
                                            Button::new("account-remove-cancel")
                                                .small()
                                                .label("Cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.confirm_remove = false;
                                                    cx.notify();
                                                })),
                                            "Cancel",
                                        ))
                                    })
                                    .when(!self.confirm_remove, |this| {
                                        let mut btn = Button::new("account-remove")
                                            .small()
                                            .disabled(!removable)
                                            .label("Remove Account…")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.confirm_remove = true;
                                                cx.notify();
                                            }));

                                        if !removable {
                                            btn = btn.tooltip("The last account cannot be removed");
                                        }

                                        this.child(text::labelled(btn, "Remove Account…"))
                                    }),
                            ),
                    ),
            )
            .child(section_heading("Refresh", cx))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(130.0))
                            .flex_none()
                            .child(text::text("Refresh every")),
                    )
                    .child(
                        div().w(px(100.0)).child(
                            Input::new(&self.refresh_input)
                                .id("refresh-minutes")
                                .aria_label("Refresh every")
                                .small(),
                        ),
                    )
                    .child(text::text("minutes")),
            )
            .child(hint("Set to 0 to disable background refresh.", cx))
            .into_any_element()
    }
}
