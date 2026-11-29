//! Headless UI tests for the composer modal, From menu and masked-email
//! filter, Markdown preview, field focus, and IME composition.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::test_support::texts;
use gpui_kit::component::WindowExt as _;
use gpui_kit::test::{ElementSnapshot, TestEventExt as _, TestInput, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, ElementInputHandler, Entity, MouseButton,
    SharedString, TestAppContext, point, px,
};
use posto_core::compose::Draft;
use posto_core::config::{Account, Config};
use posto_core::provider::{Identity, MaskedEmail};
use posto_core::store::{Address, Store};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::app::AppState;
use crate::bridge::{MailImages, Tokio};
use crate::selection::Click;
use crate::ui_tests::{
    WAIT, backend_with, drive, has_text, in_app, page, runtime, setup, texts_in, value_of,
};

/// Minimal valid 1×1 transparent RGBA PNG used by preview image tests.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn identity(name: &str, email: &str) -> Identity {
    Identity {
        id: email.into(),
        name: name.into(),
        email: email.into(),
    }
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

fn sender(email: &str, name: Option<&str>) -> Option<Address> {
    Some(Address {
        name: name.map(String::from),
        email: email.into(),
    })
}

/// `default` (Home) and `work` (Work), the first called Home.
fn two_accounts() -> Config {
    let mut cfg = Config::default();

    cfg.accounts[0].email = "h@x.io".into();
    cfg.accounts[0].name = "Home".into();
    cfg.add_account(Account::new("work", "w@x.io")).unwrap();
    cfg.accounts[1].name = "Work".into();

    cfg
}

/// Opens a UI-test window whose store was seeded by `seed` before start-up.
fn mount(
    cfg: Config,
    seed: impl FnOnce(&Store),
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppState>) {
    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    seed(&ui.store);

    setup(ui, cx)
}

/// Returns the accessibility snapshot of the composer body textarea.
fn body_snapshot(cx: &mut TestAppContext, window: AnyWindowHandle) -> ElementSnapshot {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.within("composer-body").find_by_label("Message body")
    })
    .unwrap()
}

/// Reads the current text value of the composer body textarea.
fn body_value(cx: &mut TestAppContext, window: AnyWindowHandle) -> String {
    body_snapshot(cx, window)
        .value()
        .unwrap_or_default()
        .to_owned()
}

/// Renders one frame after draining queued foreground tasks.
fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

#[gpui_kit::test]
fn typing_and_rerenders_never_push_a_field_value(cx: &mut TestAppContext) {
    let (window, state) = mount(two_accounts(), |_| {}, cx);

    in_app(cx, &state, |s, cx| {
        s.open_composer(
            Draft {
                account_id: "default".into(),
                subject: "Re: hi".into(),
                ..Draft::default()
            },
            cx,
        );
    });
    settle(cx, window);

    // Type an incomplete second address into To across a state notification
    // that sets a toast and re-renders the composer.
    cx.update_window(window, |_, window, cx| {
        assert_eq!(window.find("composer-to").focused(), Some(true));
        window.input("a@b, ", cx);
    })
    .unwrap();
    in_app(cx, &state, |s, cx| s.set_status("Synced", cx));
    settle(cx, window);
    assert!(has_text(cx, window, "Synced"));

    cx.update_window(window, |_, window, cx| {
        window.input("c@", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(value_of(cx, window, "composer-to"), "a@b, c@");
    assert_eq!(cx.read(|cx| state.read(cx).composer_to.clone()), "a@b, c@");

    // Type `hi` into the body across another state notification re-render.
    cx.update_window(window, |_, window, cx| {
        window.click("composer-body", cx);
        window.input("h", cx);
    })
    .unwrap();
    in_app(cx, &state, |s, cx| s.set_status("Synced again", cx));
    settle(cx, window);
    assert!(has_text(cx, window, "Synced again"));

    cx.update_window(window, |_, window, cx| {
        window.input("i", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(value_of(cx, window, "composer-to"), "a@b, c@");
    assert_eq!(body_value(cx, window), "hi");
    assert_eq!(cx.read(|cx| state.read(cx).composer_to.clone()), "a@b, c@");
    assert_eq!(
        cx.read(|cx| state.read(cx).composer.as_ref().unwrap().body.clone()),
        "hi"
    );
}

#[gpui_kit::test]
fn escape_closes_the_from_menu_before_the_composer(cx: &mut TestAppContext) {
    let (window, state) = mount(
        two_accounts(),
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
        },
        cx,
    );

    in_app(cx, &state, |s, cx| {
        s.composer = Some(Draft {
            account_id: "default".into(),
            ..Draft::default()
        });
        cx.notify();
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);
    assert!(cx.read(|cx| state.read(cx).from_menu));

    // First Escape closes the From menu and leaves the composer open.
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| state.read(cx).composer.is_some()));
    assert!(!cx.read(|cx| state.read(cx).from_menu));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("composer-to").focused(), Some(true));
    })
    .unwrap();

    // Second Escape closes the composer and returns focus to the shell.
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| state.read(cx).composer.is_none()));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("app").focused(), Some(true));
    })
    .unwrap();

    // Opening a new composer while from_menu is true clears from_menu.
    in_app(cx, &state, |s, cx| {
        s.from_menu = true;
        s.open_composer(Draft::default(), cx);
    });
    settle(cx, window);

    assert!(!cx.read(|cx| state.read(cx).from_menu));

    // Sending while the From menu is open closes the menu first, and a
    // validation failure leaves the composer open.
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);
    assert!(cx.read(|cx| state.read(cx).from_menu));

    in_app(cx, &state, |s, cx| {
        s.composer_to = String::new();
        s.send(false, cx);
    });
    settle(cx, window);

    assert!(!cx.read(|cx| state.read(cx).from_menu));
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Add at least one recipient."
    );
    assert!(cx.read(|cx| state.read(cx).composer.is_some()));
}

#[gpui_kit::test]
fn from_menu_closes_when_identities_vanish(cx: &mut TestAppContext) {
    let (window, state) = mount(
        two_accounts(),
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
        },
        cx,
    );

    in_app(cx, &state, |s, cx| {
        s.composer = Some(Draft {
            account_id: "default".into(),
            ..Draft::default()
        });
        cx.notify();
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(
        cx.read(|cx| state.read(cx).from_menu),
        "the menu stays open while identities exist"
    );
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("from-menu").is_some());
    })
    .unwrap();

    in_app(cx, &state, |s, cx| {
        s.identities = BTreeMap::new();
        cx.notify();
    });
    settle(cx, window);

    assert!(!cx.read(|cx| state.read(cx).from_menu));
    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("from-menu").is_none());
        assert!(window.try_find("from-button").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn from_menu_picks_a_masked_address_by_click_and_enter(cx: &mut TestAppContext) {
    let (window, state) = mount(
        two_accounts(),
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
            store
                .set_identities("work", &[identity("Work", "w@x.io")])
                .unwrap();
            store
                .set_masked_emails("default", &[masked("m1", "m1@x.io", "Shop", "", "enabled")])
                .unwrap();
            store
                .set_masked_emails(
                    "work",
                    &[
                        masked("w1", "w1@x.io", "Work shop", "", "enabled"),
                        masked("w2", "w2@x.io", "Travel", "", "enabled"),
                    ],
                )
                .unwrap();
        },
        cx,
    );

    let from =
        |cx: &TestAppContext| cx.read(|cx| state.read(cx).composer.as_ref().unwrap().from.clone());
    let account = |cx: &TestAppContext| {
        cx.read(|cx| state.read(cx).composer.as_ref().unwrap().account_id.clone())
    };

    in_app(cx, &state, |s, cx| {
        s.composer = Some(Draft {
            account_id: "default".into(),
            ..Draft::default()
        });
        cx.notify();
    });
    settle(cx, window);

    // 1. The button opens the menu; the group row opens the work group.
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| state.read(cx).from_menu));
    cx.update_window(window, |_, window, _| {
        assert!(
            window
                .try_find((ElementId::from("from-group"), SharedString::from("work")))
                .is_some()
        );
        assert!(window.try_find("from-filter").is_none());
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.click(
            (ElementId::from("from-group"), SharedString::from("work")),
            cx,
        );
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("from-filter").is_some());
        assert_eq!(window.find("from-filter").focused(), Some(true));
        assert!(
            window
                .try_find((
                    ElementId::from("from-masked"),
                    SharedString::from("work/w1@x.io"),
                ))
                .is_some()
        );
        assert!(
            window
                .try_find((
                    ElementId::from("from-masked"),
                    SharedString::from("work/w2@x.io"),
                ))
                .is_some()
        );
    })
    .unwrap();

    // 2. Typing filters the rows.
    cx.update_window(window, |_, window, cx| {
        window.input("trav", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(
            window
                .try_find((
                    ElementId::from("from-masked"),
                    SharedString::from("work/w2@x.io"),
                ))
                .is_some(),
            "the match stays"
        );
        assert!(
            window
                .try_find((
                    ElementId::from("from-masked"),
                    SharedString::from("work/w1@x.io"),
                ))
                .is_none(),
            "the other row goes"
        );
    })
    .unwrap();

    // 3. Plain Enter picks the first match.
    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(account(cx), "work");
    assert_eq!(from(cx), sender("w2@x.io", None));
    assert!(!cx.read(|cx| state.read(cx).from_menu));

    // 4. The From is masked, so its group starts open; no match picks nothing.
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert!(window.try_find("from-filter").is_some());
    })
    .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.input("zzz", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(has_text(cx, window, "No matching masked emails"));

    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(from(cx), sender("w2@x.io", None));
    assert!(cx.read(|cx| state.read(cx).from_menu));

    // 5. A click outside closes the menu and leaves the draft alone.
    cx.update_window(window, |_, window, cx| {
        window.click("from-scrim", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(!cx.read(|cx| state.read(cx).from_menu));
    assert!(cx.read(|cx| state.read(cx).composer.is_some()));
    assert_eq!(from(cx), sender("w2@x.io", None));

    // 6. Ctrl+Enter in the filter reaches the root and sends: the menu closes
    // first, and a validation failure leaves the composer open.
    in_app(cx, &state, |s, _| s.composer_to = String::new());
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        assert!(
            window.try_find("from-filter").is_some(),
            "the group of the masked From starts open"
        );
        window.press("secondary-enter", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(!cx.read(|cx| state.read(cx).from_menu));
    assert_eq!(from(cx), sender("w2@x.io", None));
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Add at least one recipient."
    );
    assert!(cx.read(|cx| state.read(cx).composer.is_some()));

    // 7. Clicking a masked row picks it.
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, cx| {
        window.click(
            (
                ElementId::from("from-masked"),
                SharedString::from("work/w1@x.io"),
            ),
            cx,
        );
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(account(cx), "work");
    assert_eq!(from(cx), sender("w1@x.io", None));
    assert!(!cx.read(|cx| state.read(cx).from_menu));

    // 8. An identity row picks the identity, with its name.
    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);
    cx.update_window(window, |_, window, cx| {
        window.click(
            (
                ElementId::from("from-id"),
                SharedString::from("default/h@x.io"),
            ),
            cx,
        );
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(account(cx), "default");
    assert_eq!(from(cx), sender("h@x.io", Some("Home")));
    assert!(!cx.read(|cx| state.read(cx).from_menu));
}

#[gpui_kit::test]
fn composer_shows_a_masked_from_on_the_button(cx: &mut TestAppContext) {
    let (window, state) = mount(
        two_accounts(),
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
            store
                .set_masked_emails("default", &[masked("m1", "m1@x.io", "Shop", "", "enabled")])
                .unwrap();
        },
        cx,
    );

    in_app(cx, &state, |s, cx| {
        s.composer = Some(Draft {
            account_id: "default".into(),
            from: sender("m1@x.io", None),
            ..Draft::default()
        });
        cx.notify();
    });
    settle(cx, window);

    let shown = texts_in(cx, window, "from-button");

    assert!(
        shown.iter().any(|t| t.contains("Shop <m1@x.io>")),
        "{shown:?}"
    );
}

#[gpui_kit::test]
fn composer_selects_the_from_of_another_account(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.add_account(Account::new("work", "w@x.io")).unwrap();

    let work_name = cfg.account("work").unwrap().display_name().to_string();
    let (window, state) = mount(
        cfg,
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
            store
                .set_identities("work", &[identity("Work", "w@x.io")])
                .unwrap();
        },
        cx,
    );

    in_app(cx, &state, |s, cx| {
        s.composer = Some(Draft {
            account_id: "default".into(),
            reply_to_email_id: Some("e1".into()),
            reply_to_account_id: Some("default".into()),
            from: Some(Address {
                name: None,
                email: "w@x.io".into(),
            }),
            ..Draft::default()
        });
        cx.notify();
    });
    settle(cx, window);

    let shown = page(cx, window);
    let expected = format!("Work <w@x.io> — {work_name}");

    assert!(shown.contains(&expected), "{shown:?}");
    assert_eq!(
        cx.read(|cx| state.read(cx).composer.as_ref().unwrap().account_id.clone()),
        "work"
    );
}

#[gpui_kit::test]
fn ctrl_enter_sends_from_a_composer_field(cx: &mut TestAppContext) {
    let (window, state) = mount(
        Config::default(),
        |store| {
            posto_core::fixtures::seed(store).unwrap();
        },
        cx,
    );
    let order = cx.read(|cx| state.read(cx).list_order());

    assert!(!order.is_empty());

    let first = order[0].clone();

    in_app(cx, &state, |s, cx| {
        s.click_email(&first, Click::Plain, cx);
        s.open_composer(Draft::default(), cx);
        s.composer_to = "a@b.io".into();
        cx.notify();
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("composer-body", cx);
        window.press("e", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(body_value(cx, window), "e");
    assert!(
        cx.read(|cx| state.read(cx).list_order().contains(&first)),
        "pressing e inside the composer body must not archive the focused list row"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("secondary-enter", cx);
    })
    .unwrap();
    drive(cx, window, &state, |s| s.composer.is_none());

    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Sent (UI test mode)"
    );
    assert!(has_text(cx, window, "Sent (UI test mode)"));
}

#[gpui_kit::test]
fn tab_leaves_the_body_and_the_text_alone(cx: &mut TestAppContext) {
    let (window, state) = mount(Config::default(), |_| {}, cx);

    in_app(cx, &state, |s, cx| {
        s.open_composer(Draft::default(), cx);
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("composer-body", cx);
        window.input("hello", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(body_snapshot(cx, window).focused(), Some(true));
    assert_eq!(body_value(cx, window), "hello");

    cx.update_window(window, |_, window, cx| {
        window.press("tab", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(body_snapshot(cx, window).focused(), Some(false));
    assert_eq!(body_value(cx, window), "hello");
    assert_eq!(
        cx.read(|cx| state.read(cx).composer.as_ref().unwrap().body.clone()),
        "hello"
    );
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("composer-markdown").focused(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn focus_returns_to_the_composer_when_the_from_filter_goes_away(cx: &mut TestAppContext) {
    let (window, state) = mount(
        two_accounts(),
        |store| {
            store
                .set_identities("default", &[identity("Home", "h@x.io")])
                .unwrap();
            store
                .set_identities("work", &[identity("Work", "w@x.io")])
                .unwrap();
            store
                .set_masked_emails(
                    "work",
                    &[masked("w1", "w1@x.io", "Work shop", "", "enabled")],
                )
                .unwrap();
        },
        cx,
    );

    in_app(cx, &state, |s, cx| {
        s.open_composer(Draft::default(), cx);
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("from-button", cx);
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click(
            (ElementId::from("from-group"), SharedString::from("work")),
            cx,
        );
    })
    .unwrap();
    settle(cx, window);

    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("from-filter").focused(), Some(true));
    })
    .unwrap();

    // Closing the From menu with Escape keeps the composer open and puts focus
    // back on a composer field (not on `app`).
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| state.read(cx).composer.is_some()));
    assert!(!cx.read(|cx| state.read(cx).from_menu));
    cx.update_window(window, |_, window, cx| {
        assert!(window.try_find("from-filter").is_none());
        assert_eq!(window.find("composer-to").focused(), Some(true));
        window.input("x", cx);
    })
    .unwrap();
    settle(cx, window);

    assert_eq!(value_of(cx, window, "composer-to"), "x");
    assert_eq!(cx.read(|cx| state.read(cx).composer_to.clone()), "x");
}

#[gpui_kit::test]
fn composer_focus_starts_in_the_body_for_a_reply(cx: &mut TestAppContext) {
    let (window, state) = mount(
        Config::default(),
        |store| {
            posto_core::fixtures::seed(store).unwrap();
        },
        cx,
    );
    let order = cx.read(|cx| state.read(cx).list_order());

    assert!(!order.is_empty());

    in_app(cx, &state, |s, cx| {
        s.click_email(&order[0], Click::Plain, cx);
    });
    drive(cx, window, &state, |s| s.body.is_some());

    // Start a reply via the keyboard shortcut (`r`): focus lands in composer-body.
    cx.update_window(window, |_, window, cx| {
        window.press("r", cx);
    })
    .unwrap();
    drive(cx, window, &state, |s| s.composer.is_some());

    assert_eq!(body_snapshot(cx, window).focused(), Some(true));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("composer-to").focused(), Some(false));
    })
    .unwrap();

    // Close and open an empty draft (`Compose`, `c`): focus lands in composer-to.
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    settle(cx, window);
    assert!(cx.read(|cx| state.read(cx).composer.is_none()));

    cx.update_window(window, |_, window, cx| {
        window.press("c", cx);
    })
    .unwrap();
    settle(cx, window);

    assert!(cx.read(|cx| state.read(cx).composer.is_some()));
    cx.update_window(window, |_, window, _| {
        assert_eq!(window.find("composer-to").focused(), Some(true));
    })
    .unwrap();
    assert_eq!(body_snapshot(cx, window).focused(), Some(false));
}

#[gpui_kit::test]
fn preview_links_do_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let server = runtime().block_on(async {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/i.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(PNG_1X1.to_vec()),
            )
            .mount(&server)
            .await;

        server
    });
    let (window, state) = mount(Config::default(), |_| {}, cx);

    cx.update(|cx| {
        cx.set_http_client(Arc::new(MailImages::new(
            Tokio::new(runtime().handle().clone()),
            false,
        )));
    });

    let body = format!(
        "[l](https://a.example) [![i]({}/i.png)](https://b.example)",
        server.uri()
    );

    in_app(cx, &state, |s, cx| {
        s.open_composer(
            Draft {
                account_id: "default".into(),
                body,
                markdown: true,
                ..Draft::default()
            },
            cx,
        );
    });

    let deadline = Instant::now() + WAIT;
    let reqs = loop {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let received = runtime().block_on(server.received_requests()).unwrap();

        if !received.is_empty() || Instant::now() >= deadline {
            break received;
        }

        std::thread::sleep(Duration::from_millis(10));
    };

    assert_eq!(reqs.len(), 1, "preview image was not fetched: {reqs:?}");
    assert_eq!(reqs[0].method.as_str(), "GET");
    assert_eq!(reqs[0].url.path(), "/i.png");

    // Let the decoded image settle into layout, then click both the link text
    // and the linked image.
    for _ in 0..3 {
        settle(cx, window);
    }

    let (link_pos, image_x, image_top, image_bottom) = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let preview_id: ElementId = "composer-preview".into();
            let preview_texts: Vec<_> = texts(window)
                .into_iter()
                .filter(|t| t.visible() && !t.is_alternative() && t.path().contains(&preview_id))
                .collect();
            let link_run = preview_texts
                .iter()
                .find(|t| t.text().contains('l'))
                .unwrap_or_else(|| {
                    panic!("link text 'l' not painted in preview: {preview_texts:?}")
                });
            let link_bounds = link_run.bounds();
            let link_pos = point(link_bounds.left() + px(2.0), link_bounds.center().y);

            (
                link_pos,
                link_bounds.right() + px(0.5),
                link_bounds.top().as_f32().floor() as i32,
                link_bounds.bottom().as_f32().ceil() as i32,
            )
        })
        .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.pointer_down(link_pos, MouseButton::Left, cx);
        window.pointer_up(link_pos, MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.opened_url(), None);
    assert!(cx.read(|cx| state.read(cx).status.is_empty()));

    // Sweep vertically across the line immediately right of `"l "` to hit the
    // 1×1 inline linked image.
    for y in image_top..=image_bottom {
        let pos = point(image_x, px(y as f32 + 0.5));

        cx.update_window(window, |_, window, cx| {
            window.pointer_down(pos, MouseButton::Left, cx);
            window.pointer_up(pos, MouseButton::Left, cx);
        })
        .unwrap();
    }

    settle(cx, window);

    assert_eq!(cx.opened_url(), None);
    assert!(cx.read(|cx| state.read(cx).status.is_empty()));
}

#[gpui_kit::test]
fn composed_text_reaches_the_draft(cx: &mut TestAppContext) {
    let (window, state) = mount(Config::default(), |_| {}, cx);

    in_app(cx, &state, |s, cx| {
        s.open_composer(Draft::default(), cx);
    });
    settle(cx, window);

    cx.update_window(window, |_, window, cx| {
        window.click("composer-subject", cx);

        let subject = window
            .focused_input(cx)
            .and_then(|input| input.as_input().cloned())
            .expect("focused subject input state");
        let bounds = window.find("composer-subject").bounds();
        let mut input = TestInput::new(ElementInputHandler::new(bounds, subject), window);

        input.compose_text(None, "日本", Some(2..2), cx);
        assert_eq!(input.marked_text_range(cx), Some(0..2));
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).composer.as_ref().unwrap().subject.clone()),
        "日本"
    );
}
