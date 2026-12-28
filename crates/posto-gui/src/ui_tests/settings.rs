//! Headless UI tests for Settings: navigation, save/shortcuts re-binding,
//! Escape handling, masked passwords, Reading/Shortcuts field replacements,
//! accessibility labels, and Proton/Google sign-in flows.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::test::{ElementSnapshot, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Role, SharedString, TestAppContext,
};
use posto_core::Error;
use posto_core::config::{Account, Config};
use posto_core::gmail::{self, Endpoints, GoogleClient};
use posto_core::proton::Login;
use posto_core::shortcuts::Action;
use posto_core::store::{Address, EmailSummary, Store};
use tokio::net::TcpStream;
use wiremock::MockServer;

use crate::app::{AppState, Shell};
use crate::state::Backend;
use crate::ui_tests::{WAIT, backend_with, drive, in_app, runtime, setup, texts_in, value_of};
use crate::views::settings::general::{GeneralPage, GoogleSignIn, SignIn, SignInTarget};
use crate::views::settings::{Settings, SettingsDraft};

/// Opens a UI-test shell seeded with fixture messages.
fn seeded_ui_test(
    cfg: Config,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppState>, Vec<String>) {
    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    posto_core::fixtures::seed(&ui.store).unwrap();

    let (window, state) = setup(ui, cx);
    let order = cx.read(|cx| state.read(cx).list_order());

    assert!(order.len() >= 2, "fixture inbox must list at least 2 rows");

    (window, state, order)
}

/// Renders one frame after draining queued foreground tasks.
fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Returns the mounted [`Settings`] view entity from `window`, if open.
fn settings_entity(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<Settings> {
    cx.update_window(window, |_, window, cx| {
        let shell = Root::read(window, cx)
            .view()
            .clone()
            .downcast::<Shell>()
            .expect("window root view is Shell");

        shell.read(cx).settings().expect("Settings view is mounted")
    })
    .unwrap()
}

/// Returns the mounted [`GeneralPage`] view entity from `window`.
fn general_entity(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<GeneralPage> {
    let settings = settings_entity(cx, window);

    cx.read(|cx| {
        settings
            .read(cx)
            .general_page()
            .expect("GeneralPage is mounted")
    })
}

/// Builds a headless window over an empty backend whose single account is
/// `account` and whose `config_error` prevents any disk config write.
fn rendered_with(
    account: Account,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppState>, Entity<SettingsDraft>) {
    let mut cfg = Config::default();

    cfg.accounts[0] = account;

    let backend = Backend {
        store: Arc::new(Store::open_memory().unwrap()),
        clients: HashMap::new(),
        cfg: cfg.clone(),
        ui_test: true,
        conn_rev: 0,
        config_error: Some("test: never write config.toml".into()),
    };
    let (window, state) = setup(backend, cx);
    let draft = cx.update(|cx| cx.new(|_| SettingsDraft::new(cfg)));

    (window, state, draft)
}

/// Builds a headless window over the Proton account `pm` (no sender address).
fn rendered(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppState>, Entity<SettingsDraft>) {
    rendered_with(Account::proton("pm", ""), cx)
}

/// A Proton [`SignIn`] with both password fields and a TOTP code typed.
fn typed() -> SignIn {
    let mut s = SignIn::new();

    s.open = true;
    s.totp = "123456".to_string();
    s.separate = true;
    s.password = "pw".into();
    s.mailbox = "mb".into();
    s
}

/// Sample successful Proton login payload.
fn login() -> posto_core::Result<Login> {
    Ok(Login {
        session: "{}".into(),
        mailbox_password: "mb".into(),
        email: "me@proton.example".into(),
    })
}

/// A [`GoogleSignIn`] in progress at attempt 1 with a consent URL shown.
fn google_busy() -> GoogleSignIn {
    let mut g = GoogleSignIn::new();

    g.busy = true;
    g.url = Some("https://accounts.example/consent".to_string());
    g.attempt = 1;
    g
}

/// Sample successful Google login payload.
fn google_login() -> posto_core::Result<gmail::Login> {
    Ok(gmail::Login {
        refresh_token: "rt".into(),
        email: "me@gmail.com".into(),
    })
}

/// Runs `GoogleSignIn::finish` with a `store` closure that records its arguments.
fn google_finish(
    g: &mut GoogleSignIn,
    state: &Entity<AppState>,
    draft: &Entity<SettingsDraft>,
    attempt: u32,
    result: posto_core::Result<gmail::Login>,
    cx: &mut TestAppContext,
) -> Vec<(String, String)> {
    let stored = RefCell::new(Vec::new());

    cx.update(|cx| {
        g.finish(
            SignInTarget {
                state,
                draft,
                id: "gm",
            },
            attempt,
            result,
            |id, token| {
                stored
                    .borrow_mut()
                    .push((id.to_string(), token.to_string()));
                Ok(())
            },
            cx,
        );
    });

    stored.into_inner()
}

/// Element id of a Settings navigation tab button.
fn tab_id(label: &'static str) -> ElementId {
    (ElementId::from("settings-tab"), SharedString::from(label)).into()
}

#[gpui_kit::test]
fn settings_navigation_fits_the_sheet_and_exposes_the_selected_page(cx: &mut TestAppContext) {
    use gpui_kit::{px, size};

    let (window, state, _) = seeded_ui_test(Config::default(), cx);
    in_app(cx, &state, |s, cx| s.open_settings(cx));
    for width in [1400.0, 554.0, 375.0] {
        cx.simulate_window_resize(window, size(px(width), px(800.0)));
        settle(cx, window);
        cx.update_window(window, |_, window, cx| {
            assert_eq!(window.viewport_size().width, px(width));
            window.render_frame(cx);
            let nav = window.find("settings-nav").bounds();
            let page = window.find("settings-page").bounds();
            let heading = window.find("settings-heading").bounds();
            let general = window.find(tab_id("General"));
            assert_eq!(general.checked(), Some(true));
            assert_eq!(general.bounds().left(), nav.left() + px(8.0));
            assert_eq!(general.bounds().top(), nav.top() + px(8.0));
            assert_eq!(heading.left(), page.left() + px(16.0));
            assert_eq!(heading.top(), page.top() + px(16.0));
            if width == 375.0 {
                assert_eq!(nav.bottom(), page.top());
            } else {
                assert_eq!(nav.size.width, px(180.0));
                assert_eq!(nav.right(), page.left());
                assert_eq!(
                    window.find(tab_id("Reading")).bounds().top(),
                    general.bounds().bottom() + px(2.0)
                );
            }
            for tab in crate::views::settings::Page::ALL {
                let button = window.find(tab_id(tab.label()));
                assert_eq!(button.label(), Some(tab.label()));
                let bounds = button.bounds();
                assert_eq!(bounds.size.height, px(32.0));
                assert!(
                    bounds.right() <= nav.right() && bounds.bottom() <= nav.bottom(),
                    "{bounds:?} outside {nav:?}"
                );
            }
            let name = window.find("account-name").bounds();
            assert!(
                name.size.width >= px(100.0) && name.right() <= page.right(),
                "{name:?} outside {page:?}"
            );
            let save = window.find("settings-save").bounds();
            let close = window.find("settings-close").bounds();
            assert_eq!(save.size.height, px(28.0));
            assert_eq!(close.size.height, px(28.0));
            assert_eq!(close.right() + px(8.0), save.left());
            assert_eq!(
                save.right() + px(16.0),
                window.find("settings-footer").bounds().right()
            );
        })
        .unwrap();
    }
    cx.update_window(window, |_, window, cx| {
        for (tab, id) in [
            ("General", "jmap-set-token"),
            ("Reading", "reading-remote-content"),
            ("Classification", "classify-set-key"),
            ("Appearance", "appearance-reset-columns"),
        ] {
            window.click(tab_id(tab), cx);
            window.render_frame(cx);
            let control = window.find(id).bounds();
            let page = window.find("settings-page").bounds();
            assert!(
                control.right() <= page.right() - px(16.0),
                "{tab}: {control:?} outside {page:?}"
            );
        }
        window.click(tab_id("Shortcuts"), cx);
        window.render_frame(cx);
        assert_eq!(window.find(tab_id("Shortcuts")).checked(), Some(true));
        assert_eq!(window.find(tab_id("General")).checked(), Some(false));
        assert!(
            window.find(shortcut_id("archive")).bounds().right()
                <= window.find("settings-page").bounds().right()
        );
    })
    .unwrap();
}

/// Element id of a Shortcuts input row for `action_name`.
fn shortcut_id(action_name: &'static str) -> ElementId {
    (
        ElementId::from("shortcut-input"),
        SharedString::from(action_name),
    )
        .into()
}

/// Reads the accessibility snapshot of the composer body textarea.
fn composer_body_snapshot(cx: &mut TestAppContext, window: AnyWindowHandle) -> ElementSnapshot {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("composer-body").find_by_label("Message body")
    })
    .unwrap()
}

// ── Ported general sign-in tests ────────────────────────────────────────────

#[gpui_kit::test]
fn a_refused_sign_in_clears_both_passwords(cx: &mut TestAppContext) {
    let (_window, _state, _draft) = rendered(cx);
    let mut s = typed();

    // No app version: refused before any login can run.
    assert!(s.prepare(None).is_none());
    assert_eq!(
        s.error.as_deref(),
        Some("Set [proton] app_version in config.toml first")
    );
    assert_eq!(
        (s.password.clone(), s.mailbox.clone()),
        (String::new(), String::new())
    );
    assert_eq!((s.open, s.busy, s.attempt), (true, false, 0));
    assert_eq!(s.totp, "123456");

    // No password, but a mailbox password typed.
    s.mailbox = "mb".into();

    assert!(s.prepare(Some("v".into())).is_none());
    assert_eq!(s.error.as_deref(), Some("Enter the password"));
    assert_eq!(
        (s.password.clone(), s.mailbox.clone()),
        (String::new(), String::new())
    );
    assert!(s.open);
}

#[gpui_kit::test]
fn a_stale_login_stores_nothing_and_changes_no_ui(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered(cx);
    let mut s = typed();
    let job = s.prepare(Some("v".into())).unwrap();

    assert!(job.attempt > 0 && s.busy);

    // The account selection changes while the login runs; the panel is opened
    // again for the next account.
    s.reset();
    s.open = true;
    s.password = "next".into();
    in_app(cx, &state, |app, cx| {
        app.needs_token = true;
        cx.notify();
    });

    for result in [login(), Err(Error::Auth)] {
        let stored = Cell::new(false);

        cx.update(|cx| {
            s.finish(
                SignInTarget {
                    state: &state,
                    draft: &draft,
                    id: "pm",
                },
                job.attempt,
                result,
                |_, _| {
                    stored.set(true);
                    Ok(1)
                },
                cx,
            );
        });

        assert!(!stored.get(), "a stale login was stored");
    }

    assert_eq!((s.open, s.busy, s.rev), (true, false, 0));
    assert_eq!(s.password, "next");
    assert_eq!(s.error, None);
    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.accounts[0].email.clone()),
        ""
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).backend.cfg.accounts[0].email.clone()),
        ""
    );
    assert_eq!(cx.read(|cx| state.read(cx).backend.conn_rev), 0);
    assert_eq!(cx.read(|cx| state.read(cx).status.clone()), "");
    assert!(cx.read(|cx| state.read(cx).needs_token));
}

#[gpui_kit::test]
fn a_current_login_is_stored_and_shown(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered(cx);
    let mut s = typed();
    let job = s.prepare(Some("v".into())).unwrap();
    let stored = Cell::new(None);

    in_app(cx, &state, |app, cx| {
        app.needs_token = true;
        cx.notify();
    });

    cx.update(|cx| {
        s.finish(
            SignInTarget {
                state: &state,
                draft: &draft,
                id: "pm",
            },
            job.attempt,
            login(),
            |id, secret| {
                stored.set(Some((id.to_string(), secret.mailbox_password.clone())));
                Ok(1)
            },
            cx,
        );
    });

    assert_eq!(stored.take(), Some(("pm".to_string(), "mb".to_string())));
    assert_eq!((s.open, s.busy, s.rev), (false, false, 1));
    assert_eq!(
        (s.password.clone(), s.mailbox.clone()),
        (String::new(), String::new())
    );
    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.accounts[0].email.clone()),
        "me@proton.example"
    );
    assert_eq!(cx.read(|cx| state.read(cx).backend.conn_rev), 1);
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Signed in to me@proton.example"
    );
    assert!(!cx.read(|cx| state.read(cx).needs_token));
}

#[gpui_kit::test]
fn a_google_sign_in_stores_the_token_and_fills_the_sender(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered_with(Account::gmail("gm", ""), cx);
    let mut g = google_busy();

    in_app(cx, &state, |app, cx| {
        app.needs_token = true;
        cx.notify();
    });

    let stored = google_finish(&mut g, &state, &draft, 1, google_login(), cx);

    assert_eq!(stored, vec![("gm".to_string(), "rt".to_string())]);
    assert_eq!(
        (g.busy, g.url.clone(), g.error.clone()),
        (false, None, None)
    );
    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.accounts[0].email.clone()),
        "me@gmail.com"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).backend.cfg.accounts[0].email.clone()),
        "me@gmail.com"
    );
    assert!(!cx.read(|cx| state.read(cx).needs_token));
    assert_eq!(g.rev, 1);
}

#[gpui_kit::test]
fn a_failed_google_sign_in_shows_its_error(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered_with(Account::gmail("gm", ""), cx);
    let mut g = google_busy();
    let stored = google_finish(
        &mut g,
        &state,
        &draft,
        1,
        Err(Error::Other("Google sign-in timed out".into())),
        cx,
    );

    assert!(stored.is_empty());
    assert!(!g.busy);
    assert!(g.error.as_deref().is_some_and(|e| e.contains("timed out")));
}

#[gpui_kit::test]
fn a_stale_google_sign_in_is_ignored(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered_with(Account::gmail("gm", ""), cx);
    let mut g = google_busy();

    g.attempt = 2;

    assert!(google_finish(&mut g, &state, &draft, 1, google_login(), cx).is_empty());
    assert!(g.busy);
    assert_eq!(g.error, None);
    assert_eq!(g.rev, 0);
}

#[gpui_kit::test]
fn cancel_discards_a_running_google_sign_in(cx: &mut TestAppContext) {
    struct DropSentinel(Arc<AtomicBool>);

    impl Drop for DropSentinel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    cx.executor().allow_parking();

    let server = runtime().block_on(MockServer::start());
    let mut cfg = Config::default();

    cfg.accounts[0] = Account::gmail("gm", "me@gmail.com");

    let backend = Backend {
        store: Arc::new(Store::open_memory().unwrap()),
        clients: HashMap::new(),
        cfg,
        ui_test: true,
        conn_rev: 0,
        config_error: None,
    };
    let (window, state) = setup(backend, cx);
    let recorded_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let urls_for_open = Arc::clone(&recorded_urls);

    in_app(cx, &state, move |s, cx| {
        s.browser_opener = Arc::new(move |url| {
            urls_for_open.lock().unwrap().push(url.to_string());
        });
        s.open_settings(cx);
    });
    settle(cx, window);

    let general = general_entity(cx, window);
    let dropped = Arc::new(AtomicBool::new(false));
    let sentinel = DropSentinel(Arc::clone(&dropped));
    let stored = Arc::new(AtomicBool::new(false));
    let stored_cb = Arc::clone(&stored);
    let endpoints = Endpoints {
        auth: format!("{}/authorize", server.uri()),
        token: format!("{}/token", server.uri()),
        api: format!("{}/api", server.uri()),
        retry_base: Duration::from_millis(1),
    };
    let client = GoogleClient {
        client_id: "cid".into(),
        client_secret: "csec".into(),
    };

    cx.update_window(window, |_, window, cx| {
        general.update(cx, |page, cx| {
            page.start_google_with(
                "gm",
                move |open| async move {
                    let _sentinel = sentinel;

                    gmail::login_with(
                        &endpoints,
                        &client,
                        "me@gmail.com",
                        Duration::from_secs(30),
                        open,
                    )
                    .await
                },
                move |_, _| {
                    stored_cb.store(true, Ordering::SeqCst);
                    Ok(())
                },
                window,
                cx,
            );
        });
    })
    .unwrap();

    // Wait until the loopback listener has bound and handed its URL to the opener.
    let deadline = Instant::now() + WAIT;

    while recorded_urls.lock().unwrap().is_empty() && Instant::now() < deadline {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }

    let consent_url = recorded_urls
        .lock()
        .unwrap()
        .first()
        .cloned()
        .expect("google sign-in emitted consent URL");
    let parsed_url = reqwest::Url::parse(&consent_url).expect("valid consent URL");
    let redirect = parsed_url
        .query_pairs()
        .find_map(|(k, v)| (k == "redirect_uri").then(|| v.into_owned()))
        .expect("redirect_uri query param");
    let redirect_url = reqwest::Url::parse(&redirect).expect("valid redirect URL");
    let port = redirect_url.port().expect("loopback port");

    assert!(!dropped.load(Ordering::SeqCst));

    // Cancel via the Cancel button in the Google sign-in panel.
    cx.update_window(window, |_, window, cx| {
        window.click("google-sign-in-cancel", cx);
    })
    .unwrap();
    settle(cx, window);

    // Wait for the aborted Tokio task to run its drop sentinel.
    let deadline = Instant::now() + WAIT;

    while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        dropped.load(Ordering::SeqCst),
        "the login future drop sentinel did not run after Cancel"
    );
    assert!(
        !stored.load(Ordering::SeqCst),
        "cancelled login must not call store"
    );

    // The loopback port must refuse new connections now that the listener dropped.
    let refused =
        runtime().block_on(async { TcpStream::connect(("127.0.0.1", port)).await.is_err() });

    assert!(
        refused,
        "loopback port 127.0.0.1:{port} still accepted a connection after Cancel"
    );

    let (busy, url, error, attempt, has_task) = cx.read(|cx| {
        let g = general.read(cx).google();

        (
            g.busy,
            g.url.clone(),
            g.error.clone(),
            g.attempt,
            g.task.is_some(),
        )
    });

    assert_eq!((busy, url, error), (false, None, None));
    assert_eq!(attempt, 2);
    assert!(!has_task);

    // A stale result arriving for attempt 1 stores nothing and leaves busy false.
    let settings = settings_entity(cx, window);
    let draft = cx.read(|cx| settings.read(cx).draft().clone());
    let late_stored = Cell::new(false);

    cx.update(|cx| {
        general.update(cx, |page, cx| {
            page.google_mut().finish(
                SignInTarget {
                    state: &state,
                    draft: &draft,
                    id: "gm",
                },
                1,
                google_login(),
                |_, _| {
                    late_stored.set(true);
                    Ok(())
                },
                cx,
            );
        });
    });

    assert!(!late_stored.get());
    assert!(!cx.read(|cx| general.read(cx).google().busy));
}

#[gpui_kit::test]
fn a_google_sign_in_for_a_removed_account_stores_nothing(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered_with(Account::gmail("other", ""), cx);
    let mut g = google_busy();

    assert!(google_finish(&mut g, &state, &draft, 1, google_login(), cx).is_empty());
    assert!(!g.busy);
    assert!(
        g.error
            .as_deref()
            .is_some_and(|e| e.contains("nothing was stored"))
    );
}

#[gpui_kit::test]
fn a_refused_store_shows_its_error(cx: &mut TestAppContext) {
    let (_window, state, draft) = rendered_with(Account::gmail("gm", ""), cx);
    let mut g = google_busy();

    in_app(cx, &state, |app, cx| {
        app.needs_token = true;
        cx.notify();
    });

    cx.update(|cx| {
        g.finish(
            SignInTarget {
                state: &state,
                draft: &draft,
                id: "gm",
            },
            1,
            google_login(),
            |_, _| Err(Error::Other("disk full".into())),
            cx,
        );
    });

    assert!(g.error.as_deref().is_some_and(|e| e.contains("disk full")));
    assert!(cx.read(|cx| state.read(cx).needs_token));
    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.accounts[0].email.clone()),
        ""
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).backend.cfg.accounts[0].email.clone()),
        ""
    );
    assert!(!g.busy);
    assert_eq!(g.rev, 0);
}

// ── New Settings UI tests ───────────────────────────────────────────────────

#[gpui_kit::test]
fn escape_closes_settings(cx: &mut TestAppContext) {
    let (window, _state, _order) = seeded_ui_test(Config::default(), cx);

    // 1. Open Settings via the sidebar footer button, then press Escape.
    cx.update_window(window, |_, window, cx| {
        window.click("open-settings", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("settings").is_some());
        assert!(window.try_find("message-list").is_none());
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("settings").is_none(),
            "Escape should close Settings opened by the footer button"
        );
        assert!(window.try_find("message-list").is_some());
    })
    .unwrap();

    // 2. Open Settings again, focus a Settings text field, then press Escape.
    cx.update_window(window, |_, window, cx| {
        window.click("open-settings", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("account-name", cx);
        assert_eq!(window.find("account-name").focused(), Some(true));
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(
            window.try_find("settings").is_none(),
            "Escape should close Settings when focus is inside a Settings text field"
        );
        assert!(window.try_find("message-list").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn save_applies_a_new_shortcut_at_once(cx: &mut TestAppContext) {
    let (window, state, order) = seeded_ui_test(Config::default(), cx);
    let first = order[0].clone();

    // Open Settings, change `archive` to `x`, Save, then open Settings and Save again.
    cx.update_window(window, |_, window, cx| {
        window.click("open-settings", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Shortcuts"), cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(shortcut_id("archive"), cx);
        window.press("secondary-a", cx);
        window.input("x", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("settings-save", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("settings").is_none());
        window.click("open-settings", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("settings-save", cx);
    })
    .unwrap();
    settle(cx, window);

    // Focus the first row; `e` must not archive it, `x` must archive it.
    cx.update_window(window, |_, window, cx| {
        assert_eq!(window.find("app").focused(), Some(true));
        window.press("j", cx);
    })
    .unwrap();
    settle(cx, window);
    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(first.clone())
    );

    cx.update_window(window, |_, window, cx| {
        window.press("e", cx);
    })
    .unwrap();
    settle(cx, window);
    assert!(
        cx.read(|cx| state.read(cx).list_order().contains(&first)),
        "old default `e` should no longer archive"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("x", cx);
    })
    .unwrap();
    drive(cx, window, &state, |s| !s.list_order().contains(&first));

    // Kit's own text bindings must still work in a new composer.
    cx.update_window(window, |_, window, cx| {
        window.press("c", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("composer-body", cx);
        window.input("a", cx);
        window.press("enter", cx);
        window.input("b", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(
        composer_body_snapshot(cx, window)
            .value()
            .unwrap_or_default(),
        "a\nb"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("secondary-a", cx);
        window.input("c", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(
        composer_body_snapshot(cx, window)
            .value()
            .unwrap_or_default(),
        "c"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("tab", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_ne!(composer_body_snapshot(cx, window).focused(), Some(true));
}

#[gpui_kit::test]
fn a_password_field_is_masked_and_cleared_after_a_refused_sign_in(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.accounts[0] = Account::proton("pm", "me@proton.example");

    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    let (window, state) = setup(ui, cx);

    in_app(cx, &state, |s, cx| s.open_settings(cx));
    settle(cx, window);

    // Open Proton sign-in panel and enable separate mailbox password.
    cx.update_window(window, |_, window, cx| {
        window.click("proton-sign-in-toggle", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("proton-separate", cx);
    })
    .unwrap();
    settle(cx, window);

    // Type into both password fields.
    cx.update_window(window, |_, window, cx| {
        window.click("proton-password", cx);
        window.input("pw", cx);
        window.click("proton-mailbox-password", cx);
        window.input("mb", cx);
    })
    .unwrap();
    settle(cx, window);

    let general = general_entity(cx, window);

    // Accessibility values are hidden for masked password inputs while InputState holds the text.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        let pw = window.find("proton-password");
        let mb = window.find("proton-mailbox-password");

        assert_eq!(
            pw.value(),
            None,
            "password accessibility value must be hidden"
        );
        assert_eq!(
            mb.value(),
            None,
            "mailbox password accessibility value must be hidden"
        );
    })
    .unwrap();

    let (pw_state, mb_state) = cx.read(|cx| {
        let g = general.read(cx);

        (
            g.proton_password_state().expect("password state mounted"),
            g.proton_mailbox_state().expect("mailbox state mounted"),
        )
    });

    assert!(
        cx.read(|cx| pw_state.read(cx).presentation().is_masked()),
        "password InputState must be visually masked"
    );
    assert!(
        cx.read(|cx| mb_state.read(cx).presentation().is_masked()),
        "mailbox password InputState must be visually masked"
    );
    assert_eq!(cx.read(|cx| pw_state.read(cx).value().to_string()), "pw");
    assert_eq!(cx.read(|cx| mb_state.read(cx).value().to_string()), "mb");

    // First preflight refusal: missing Proton app_version.
    cx.update_window(window, |_, window, cx| {
        let prepared = general.update(cx, |page, cx| page.prepare_proton(None, window, cx));

        assert!(prepared.is_none());
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(cx.read(|cx| pw_state.read(cx).value().to_string()), "");
    assert_eq!(cx.read(|cx| mb_state.read(cx).value().to_string()), "");
    assert_eq!(
        cx.read(|cx| {
            let s = general.read(cx).sign_in();

            (s.password.clone(), s.mailbox.clone(), s.error.clone())
        }),
        (
            String::new(),
            String::new(),
            Some("Set [proton] app_version in config.toml first".into()),
        )
    );
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("proton-password").is_some());
        assert!(window.try_find("proton-mailbox-password").is_some());
    })
    .unwrap();

    // Type only the mailbox password, then trigger the second preflight refusal.
    cx.update_window(window, |_, window, cx| {
        window.click("proton-mailbox-password", cx);
        window.input("mb", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(cx.read(|cx| mb_state.read(cx).value().to_string()), "mb");

    cx.update_window(window, |_, window, cx| {
        let prepared = general.update(cx, |page, cx| {
            page.prepare_proton(Some("v".into()), window, cx)
        });

        assert!(prepared.is_none());
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(cx.read(|cx| pw_state.read(cx).value().to_string()), "");
    assert_eq!(cx.read(|cx| mb_state.read(cx).value().to_string()), "");
    assert_eq!(
        cx.read(|cx| {
            let s = general.read(cx).sign_in();

            (s.password.clone(), s.mailbox.clone(), s.error.clone())
        }),
        (
            String::new(),
            String::new(),
            Some("Enter the password".into()),
        )
    );

    // Failure-then-retry: a failed login attempt keeps the mounted password and
    // TOTP inputs connected so the user can type a fresh pair and retry.
    cx.update_window(window, |_, window, cx| {
        window.click("proton-password", cx);
        window.input("pw2", cx);
    })
    .unwrap();
    settle(cx, window);

    let attempt = cx
        .update_window(window, |_, window, cx| {
            general
                .update(cx, |page, cx| {
                    page.prepare_proton(Some("v".into()), window, cx)
                })
                .expect("valid password and version must produce a login job")
                .attempt
        })
        .unwrap();

    cx.update_window(window, |_, window, cx| {
        general.update(cx, |page, cx| {
            page.finish_proton(
                "pm",
                attempt,
                Err(Error::Auth),
                |_, _| unreachable!("failed login must not store"),
                window,
                cx,
            );
        });
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| general.read(cx).sign_in().open));
    assert_eq!(cx.read(|cx| pw_state.read(cx).value().to_string()), "");

    cx.update_window(window, |_, window, cx| {
        window.click("proton-password", cx);
        window.input("pw3", cx);
        window.click("proton-totp", cx);
        window.input("654321", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(cx.read(|cx| pw_state.read(cx).value().to_string()), "pw3");
    assert_eq!(value_of(cx, window, "proton-totp"), "654321");
    assert_eq!(
        cx.read(|cx| {
            let s = general.read(cx).sign_in();

            (s.password.clone(), s.totp.clone())
        }),
        ("pw3".to_string(), "654321".to_string())
    );
}

#[gpui_kit::test]
fn a_sign_in_browser_request_reaches_only_the_recorder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let server = runtime().block_on(MockServer::start());
    let mut cfg = Config::default();

    cfg.accounts[0] = Account::gmail("gm", "me@gmail.com");

    let backend = Backend {
        store: Arc::new(Store::open_memory().unwrap()),
        clients: HashMap::new(),
        cfg,
        ui_test: true,
        conn_rev: 0,
        config_error: None,
    };
    let (window, state) = setup(backend, cx);
    let recorded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_cb = Arc::clone(&recorded);

    in_app(cx, &state, move |s, cx| {
        s.browser_opener = Arc::new(move |url| {
            recorded_cb.lock().unwrap().push(url.to_string());
        });
        s.open_settings(cx);
    });
    settle(cx, window);

    let general = general_entity(cx, window);
    let expected_prefix = format!("{}/authorize", server.uri());
    let endpoints = Endpoints {
        auth: expected_prefix.clone(),
        token: format!("{}/token", server.uri()),
        api: format!("{}/api", server.uri()),
        retry_base: Duration::from_millis(1),
    };
    let client = GoogleClient {
        client_id: "cid".into(),
        client_secret: "csec".into(),
    };

    cx.update_window(window, |_, window, cx| {
        general.update(cx, |page, cx| {
            page.start_google_with(
                "gm",
                move |open| async move {
                    gmail::login_with(
                        &endpoints,
                        &client,
                        "me@gmail.com",
                        Duration::from_secs(30),
                        open,
                    )
                    .await
                },
                |_, _| Ok(()),
                window,
                cx,
            );
        });
    })
    .unwrap();

    let deadline = Instant::now() + WAIT;

    while Instant::now() < deadline {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        if !recorded.lock().unwrap().is_empty()
            && cx.read(|cx| general.read(cx).google().url.is_some())
        {
            break;
        }

        std::thread::sleep(Duration::from_millis(5));
    }

    let urls = recorded.lock().unwrap().clone();

    assert_eq!(
        urls.len(),
        1,
        "expected exactly 1 recorded browser URL: {urls:?}"
    );
    assert!(
        urls[0].starts_with(&expected_prefix),
        "recorded URL {} did not start with {}",
        urls[0],
        expected_prefix
    );
    assert_eq!(value_of(cx, window, "google-sign-in-url"), urls[0]);

    // Cancel so the loopback listener stops cleanly.
    cx.update_window(window, |_, window, cx| {
        window.click("google-sign-in-cancel", cx);
    })
    .unwrap();
    settle(cx, window);
}

#[gpui_kit::test]
fn add_buttons_clear_their_fields(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded_ui_test(Config::default(), cx);

    in_app(cx, &state, |s, cx| s.open_settings(cx));
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Reading"), cx);
    })
    .unwrap();
    settle(cx, window);

    let settings = settings_entity(cx, window);
    let draft = cx.read(|cx| settings.read(cx).draft().clone());

    // Trusted sender: type, stay focused, click Add.
    cx.update_window(window, |_, window, cx| {
        window.click("reading-trusted-input", cx);
        window.input("x@y.example", cx);
        assert_eq!(window.find("reading-trusted-input").focused(), Some(true));
    })
    .unwrap();
    settle(cx, window);
    assert_eq!(value_of(cx, window, "reading-trusted-input"), "x@y.example");

    cx.update_window(window, |_, window, cx| {
        window.click("reading-trusted-add", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.trusted_senders.clone()),
        vec!["x@y.example".to_string()]
    );
    assert_eq!(value_of(cx, window, "reading-trusted-input"), "");

    // Blocked sender: type, stay focused, click Add.
    cx.update_window(window, |_, window, cx| {
        window.click("reading-blocked-input", cx);
        window.input("spam@y.example", cx);
        assert_eq!(window.find("reading-blocked-input").focused(), Some(true));
    })
    .unwrap();
    settle(cx, window);
    assert_eq!(
        value_of(cx, window, "reading-blocked-input"),
        "spam@y.example"
    );

    cx.update_window(window, |_, window, cx| {
        window.click("reading-blocked-add", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(
        cx.read(|cx| draft.read(cx).cfg.blocked_senders.clone()),
        vec!["spam@y.example".to_string()]
    );
    assert_eq!(value_of(cx, window, "reading-blocked-input"), "");
}

#[gpui_kit::test]
fn reset_to_defaults_replaces_the_shortcut_rows(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded_ui_test(Config::default(), cx);

    in_app(cx, &state, |s, cx| s.open_settings(cx));
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Shortcuts"), cx);
    })
    .unwrap();
    settle(cx, window);

    let settings = settings_entity(cx, window);
    let draft = cx.read(|cx| settings.read(cx).draft().clone());

    // Focus the archive shortcut row and edit it to `x`.
    cx.update_window(window, |_, window, cx| {
        window.click(shortcut_id("archive"), cx);
        window.press("secondary-a", cx);
        window.input("x", cx);
        assert_eq!(window.find(shortcut_id("archive")).focused(), Some(true));
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(value_of(cx, window, shortcut_id("archive")), "x");
    assert_eq!(
        cx.read(|cx| {
            draft
                .read(cx)
                .rows
                .iter()
                .find(|(a, _)| *a == Action::Archive)
                .map(|(_, s)| s.clone())
        }),
        Some("x".to_string())
    );

    // Click "Reset to defaults…" and confirm.
    cx.update_window(window, |_, window, cx| {
        window.click("settings-reset", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("settings-reset-confirm", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(value_of(cx, window, shortcut_id("archive")), "e");
    assert_eq!(
        cx.read(|cx| {
            draft
                .read(cx)
                .rows
                .iter()
                .find(|(a, _)| *a == Action::Archive)
                .map(|(_, s)| s.clone())
        }),
        Some("e".to_string())
    );
}

#[gpui_kit::test]
fn settings_controls_have_accessible_names(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.accounts[0] = Account::new("jm", "me@fastmail.example");
    cfg.add_account(Account::proton("pm", "me@proton.example"))
        .unwrap();
    cfg.add_account(Account::gmail("gm", "me@gmail.example"))
        .unwrap();

    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    let (window, state) = setup(ui, cx);

    in_app(cx, &state, |s, cx| s.open_settings(cx));
    settle(cx, window);

    let assert_controls_named = |cx: &mut TestAppContext, context: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let roles = [
                Role::TextInput,
                Role::PasswordInput,
                Role::MultilineTextInput,
                Role::EmailInput,
                Role::UrlInput,
                Role::CheckBox,
                Role::Switch,
                Role::ComboBox,
            ];
            let mut total = 0usize;

            for role in roles {
                for el in window.within("settings").find_all_by_role(role) {
                    if !el.visible() {
                        continue;
                    }

                    total += 1;

                    let label = el.label().unwrap_or("");

                    assert!(
                        !label.trim().is_empty(),
                        "{context}: visible {role:?} element has empty accessible label (path={:?})",
                        el.path()
                    );
                }
            }

            assert!(total > 0, "{context}: expected at least one control");
        })
        .unwrap();
    };

    // 1a. General page: JMAP account with token field open.
    cx.update_window(window, |_, window, cx| {
        window.click("jmap-set-token", cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("jmap-token-input").is_some());
    })
    .unwrap();
    assert_controls_named(cx, "General (JMAP + token)");

    // 1b. General page: Proton account with username, password, TOTP, separate checkbox, mailbox password.
    cx.update_window(window, |_, window, cx| {
        window.click(("account-item", 1usize), cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("proton-sign-in-toggle", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("proton-separate", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("account-username").is_some());
        assert!(window.try_find("proton-password").is_some());
        assert!(window.try_find("proton-mailbox-password").is_some());
    })
    .unwrap();
    assert_controls_named(cx, "General (Proton + sign-in)");

    // 1c. General page: Gmail account with Google sign-in panel and URL field open.
    cx.update_window(window, |_, window, cx| {
        window.click(("account-item", 2usize), cx);
    })
    .unwrap();
    settle(cx, window);

    cx.executor().allow_parking();

    let general = general_entity(cx, window);

    cx.update_window(window, |_, window, cx| {
        general.update(cx, |page, cx| {
            page.start_google_with(
                "gm",
                move |open| async move {
                    open("https://accounts.example/consent?state=test");
                    std::future::pending::<posto_core::Result<gmail::Login>>().await
                },
                |_, _| Ok(()),
                window,
                cx,
            );
        });
    })
    .unwrap();

    let deadline = Instant::now() + WAIT;

    while !cx.read(|cx| general.read(cx).google().url.is_some()) && Instant::now() < deadline {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }

    settle(cx, window);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("google-sign-in-url").is_some());
    })
    .unwrap();
    assert_controls_named(cx, "General (Gmail + sign-in URL)");

    cx.update_window(window, |_, window, cx| {
        window.click("google-sign-in-cancel", cx);
    })
    .unwrap();
    settle(cx, window);

    // 1d. General page: unsaved account with Provider select and Account id input.
    cx.update_window(window, |_, window, cx| {
        window.click("add-account", cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("account-provider").is_some());
        assert!(window.try_find("account-id").is_some());
    })
    .unwrap();
    assert_controls_named(cx, "General (unsaved account)");

    // 2. Reading page.
    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Reading"), cx);
    })
    .unwrap();
    settle(cx, window);
    assert_controls_named(cx, "Reading");

    // 3. Classification page (including API key field open).
    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Classification"), cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, cx| {
        window.click("classify-set-key", cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("classify-key-input").is_some());
    })
    .unwrap();
    assert_controls_named(cx, "Classification");

    // 4. Shortcuts page.
    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Shortcuts"), cx);
    })
    .unwrap();
    settle(cx, window);
    assert_controls_named(cx, "Shortcuts");

    // 5. Appearance page.
    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Appearance"), cx);
    })
    .unwrap();
    settle(cx, window);
    assert_controls_named(cx, "Appearance");
}

#[gpui_kit::test]
fn classification_settings_lists_forgets_and_reports_errors(cx: &mut TestAppContext) {
    use gpui_kit::{ScrollDelta, point};

    let to_senders = ScrollDelta::Lines(point(0.0, -100.0));
    let make_email = |id: &str, sender: &str| EmailSummary {
        account_id: "default".into(),
        id: id.into(),
        thread_id: format!("t-{id}"),
        received_at: "2026-10-12T10:00:00Z".into(),
        from: vec![Address {
            name: None,
            email: sender.into(),
        }],
        to: vec![],
        cc: vec![],
        subject: format!("Subject {id}"),
        preview: String::new(),
        size: 64,
        has_attachment: false,
        mailbox_ids: vec!["inbox".into()],
        keywords: vec![],
    };
    let sender_rule_id = |sender: &str| -> ElementId {
        (
            ElementId::from("sender-rule"),
            SharedString::from(sender.to_string()),
        )
            .into()
    };
    let forget_sender_id = |sender: &str| -> ElementId {
        (
            ElementId::from("forget-sender"),
            SharedString::from(sender.to_string()),
        )
            .into()
    };

    // 1. Seed 2 emails from news@example.com (streak 2) and 1 from once@example.com (streak 1).
    let mut ui = backend_with(Config::default());
    ui.ui_test = true;
    ui.store
        .upsert_emails(&[
            make_email("n1", "news@example.com"),
            make_email("n2", "news@example.com"),
            make_email("o1", "once@example.com"),
        ])
        .unwrap();
    ui.store
        .set_correction("default", "n1", "receipts")
        .unwrap();
    ui.store
        .set_correction("default", "n2", "receipts")
        .unwrap();
    ui.store
        .set_correction("default", "o1", "receipts")
        .unwrap();

    let store = Arc::clone(&ui.store);
    let (window, state) = setup(ui, cx);

    in_app(cx, &state, |s, cx| s.open_settings(cx));
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(tab_id("Classification"), cx);
    })
    .unwrap();
    settle(cx, window);

    // Type unsaved text into focused classify-model input.
    cx.update_window(window, |_, window, cx| {
        window.click("classify-model", cx);
        window.press("secondary-a", cx);
        window.input("custom-model", cx);
        assert_eq!(window.find("classify-model").focused(), Some(true));
        window.scroll("settings-page", to_senders, cx);
    })
    .unwrap();
    settle(cx, window);

    let texts = texts_in(cx, window, "settings");
    assert!(
        texts.iter().any(|t| t == "news@example.com"),
        "streak-2 sender must be rendered: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t == "once@example.com"),
        "streak-1 sender must NOT be rendered: {texts:?}"
    );

    // Click Forget on news@example.com -> row disappears, store empty, draft/input untouched.
    cx.update_window(window, |_, window, cx| {
        window.click(forget_sender_id("news@example.com"), cx);
    })
    .unwrap();
    settle(cx, window);

    let texts_after = texts_in(cx, window, "settings");
    assert!(
        !texts_after.iter().any(|t| t == "news@example.com"),
        "forgotten sender must disappear: {texts_after:?}"
    );
    assert!(
        store.sender_trays().unwrap().is_empty(),
        "store.sender_trays() must be empty after Forget"
    );
    assert_eq!(
        value_of(cx, window, "classify-model"),
        "custom-model",
        "forgetting a sender must leave unsaved classify-model input untouched"
    );
    let settings = settings_entity(cx, window);
    assert_eq!(
        cx.read(|cx| settings
            .read(cx)
            .draft()
            .read(cx)
            .cfg
            .classify
            .model
            .clone()),
        "custom-model",
        "forgetting a sender must leave SettingsDraft untouched"
    );

    // 2. Read-only store: clicking Forget reports the error AND keeps the sender row visible.
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("readonly-senders.db");
    {
        let rw = Store::open(&db_path).unwrap();
        rw.upsert_emails(&[
            make_email("r1", "locked@example.com"),
            make_email("r2", "locked@example.com"),
        ])
        .unwrap();
        rw.set_correction("default", "r1", "receipts").unwrap();
        rw.set_correction("default", "r2", "receipts").unwrap();
        assert_eq!(rw.sender_trays().unwrap().len(), 1);
    }

    let ro_store = Arc::new(Store::open_read_only(&db_path).unwrap());
    let ro_backend = Backend {
        store: ro_store,
        clients: HashMap::new(),
        cfg: Config::default(),
        ui_test: true,
        conn_rev: 0,
        config_error: None,
    };
    let (ro_window, ro_state) = setup(ro_backend, cx);

    in_app(cx, &ro_state, |s, cx| s.open_settings(cx));
    settle(cx, ro_window);

    cx.update_window(ro_window, |_, window, cx| {
        window.click(tab_id("Classification"), cx);
    })
    .unwrap();
    settle(cx, ro_window);

    cx.update_window(ro_window, |_, window, cx| {
        window.scroll("settings-page", to_senders, cx);
        assert!(
            window
                .try_find(sender_rule_id("locked@example.com"))
                .is_some()
        );
        window.click(forget_sender_id("locked@example.com"), cx);
        window.scroll("settings-page", to_senders, cx);
    })
    .unwrap();
    settle(cx, ro_window);

    let ro_texts = texts_in(cx, ro_window, "settings");
    assert!(
        ro_texts
            .iter()
            .any(|t| t.contains("Could not forget sender")),
        "read-only forget error must be displayed: {ro_texts:?}"
    );
    assert!(
        ro_texts.iter().any(|t| t == "locked@example.com"),
        "sender row must remain visible on forget error: {ro_texts:?}"
    );
    cx.update_window(ro_window, |_, window, _| {
        assert!(
            window
                .try_find(sender_rule_id("locked@example.com"))
                .is_some(),
            "sender-rule element must stay mounted on forget error"
        );
    })
    .unwrap();
}
