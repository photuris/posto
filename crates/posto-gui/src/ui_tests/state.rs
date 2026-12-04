//! State, job queue, connection, and optimistic-action UI tests.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, ElementId, Entity, TestAppContext};
use posto_core::classify::{self, Tray};
use posto_core::config::{Account, Config, Secrets};
use posto_core::provider::Connection;
use posto_core::shortcuts::{Action, Keymap};
use posto_core::store::{Address, Classified, EmailBody, EmailSummary, Mailbox, MsgRef, Store};
use posto_core::{Error, actions, compose, unsubscribe};

use crate::app::{
    Accept, AppState, Job, LabelState, MenuKind, PAGE, empty_prompt, label_state, selected_emails,
    tray_label,
};
use crate::selection::{Click, Selection};
use crate::state::{Backend, Folder};
use crate::ui_tests::{backend_with, drive, has_text, in_app, runtime, setup, texts_in};

/// True when no job is queued and the worker has stopped.
fn idle(state: &AppState) -> bool {
    state.jobs.is_empty() && !state.draining
}

/// The `total` of mailbox `id` as the sidebar shows it.
fn total(state: &AppState, id: &str) -> i64 {
    state
        .mailboxes
        .iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("no mailbox {id}"))
        .total
}

/// The ids of the listed emails, in list order.
fn listed_ids(state: &AppState) -> Vec<String> {
    state.emails.iter().map(|e| e.id.clone()).collect()
}

/// A mailbox of `account` for tests.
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

/// A named mailbox of `account` for group tests.
fn named_box(
    account: &str,
    id: &str,
    name: &str,
    role: Option<&str>,
    parent: Option<&str>,
) -> Mailbox {
    Mailbox {
        name: name.into(),
        parent_id: parent.map(String::from),
        ..mailbox_of(account, id, role)
    }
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

/// A window with UI-test backend holding accounts `default` (Home) and `work` (Work).
fn two_accounts(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<AppState>, Arc<Store>) {
    let mut cfg = Config::default();

    cfg.accounts[0].name = "Home".into();
    cfg.add_account(Account::new("work", "w@x.io")).unwrap();
    cfg.accounts[1].name = "Work".into();

    let mut ui = backend_with(cfg);

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    (window, state, store)
}

/// Opens the merged view `key`, loads it, and selects every row (in `reverse` order if asked).
fn select_merged(cx: &mut TestAppContext, state: &Entity<AppState>, key: &str, reverse: bool) {
    in_app(cx, state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Merged { key: key.into() });
        s.reload_list(cx).detach();

        let mut order = s.list_order();

        if reverse {
            order.reverse();
        }

        s.selection = Selection {
            anchor: order.first().cloned(),
            focus: order.first().cloned(),
            ids: order,
        };
    });
}

/// Serves one JMAP session response, after `release` is set.
fn session_server(requested: Arc<AtomicBool>, release: Arc<AtomicBool>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/session", listener.local_addr().unwrap());

    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0; 4096];

        let _ = socket.read(&mut buf).unwrap();
        requested.store(true, Ordering::SeqCst);

        while !release.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }

        let body = r#"{"apiUrl":"http://old.invalid/api","downloadUrl":"http://old.invalid/d","uploadUrl":"http://old.invalid/u","primaryAccounts":{"urn:ietf:params:jmap:mail":"a"}}"#;

        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });

    url
}

#[gpui_kit::test]
fn sidebar_folds_in_a_narrow_window_unless_toggled_by_hand(cx: &mut TestAppContext) {
    let (_window, state) = setup(backend_with(Config::default()), cx);

    in_app(cx, &state, |s, cx| {
        // Default widths: 220 + 360 + 12 + 360 = 952.
        s.set_window_width(1400.0, cx);
        assert!(s.sidebar_open);

        s.set_window_width(900.0, cx);
        assert!(!s.sidebar_open, "too narrow folds it");

        s.set_window_width(1400.0, cx);
        assert!(s.sidebar_open, "widening brings a folded sidebar back");

        s.toggle_sidebar(cx);
        s.set_window_width(900.0, cx);
        s.set_window_width(1400.0, cx);
        assert!(!s.sidebar_open, "hidden by hand stays hidden");
    });
}

#[gpui_kit::test]
fn startup_keymap_uses_saved_shortcuts(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.shortcuts.insert("archive".into(), "y".into());

    let (_window, state) = setup(backend_with(cfg), cx);
    let (archive, old) = cx.read(|cx| {
        let keymap = &state.read(cx).keymap;

        (
            keymap.lookup(&Keymap::parse_chord("y").unwrap()),
            keymap.lookup(&Keymap::parse_chord("e").unwrap()),
        )
    });

    assert_eq!(archive, Some(Action::Archive));
    assert_eq!(old, None);
}

#[gpui_kit::test]
async fn load_more_survives_blocked_sender_in_full_page(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;
    cfg.blocked_senders = vec!["blocked@review.invalid".into()];

    let (_window, state) = setup(backend_with(cfg), cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    store
        .upsert_mailboxes(&[Mailbox {
            account_id: "default".into(),
            id: "box".into(),
            name: "Box".into(),
            role: Some("inbox".into()),
            parent_id: None,
            sort_order: 0,
            total: 0,
            unread: 0,
        }])
        .unwrap();

    // PAGE + 1 emails, the newest of them blocked.
    let rows: Vec<EmailSummary> = (0..=PAGE)
        .map(|i| EmailSummary {
            account_id: "default".into(),
            id: format!("e{i:03}"),
            thread_id: format!("t{i:03}"),
            received_at: format!("2026-10-12T{:02}:{:02}:00Z", i / 60, i % 60),
            from: vec![Address {
                name: None,
                email: if i == PAGE {
                    "blocked@review.invalid".into()
                } else {
                    "allowed@review.invalid".into()
                },
            }],
            to: vec![],
            cc: vec![],
            subject: String::new(),
            preview: String::new(),
            size: 0,
            has_attachment: false,
            mailbox_ids: vec!["box".into()],
            keywords: vec![],
        })
        .collect();

    store.upsert_emails(&rows).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.reload_list(cx)
    });
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(s.emails.len(), PAGE as usize - 1);
        assert!(s.has_more, "older allowed mail remains");
    });
}

#[gpui_kit::test]
async fn disabling_an_account_clears_its_selection_and_reader(cx: &mut TestAppContext) {
    let (_window, state) = setup(backend_with(Config::default()), cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.reload_list(cx)
    });
    reload.await;

    let key = "default/fx-01".to_string();

    assert!(cx.read(|cx| state.read(cx).list_order().contains(&key)));

    let reload = in_app(cx, &state, |s, cx| {
        s.selection
            .click(std::slice::from_ref(&key), &key, Click::Plain);
        s.set_body(
            MsgRef::parse(&key).unwrap(),
            EmailBody {
                email_id: "fx-01".into(),
                html: None,
                text: Some("hi".into()),
                attachments: vec![],
                in_reply_to: vec![],
                references: vec![],
                message_id: vec![],
                reply_to: vec![],
                unsubscribe: None,
            },
        );
        s.backend.cfg.accounts[0].enabled = false;
        s.reload_mailboxes(cx);
        s.reload_list(cx)
    });
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty());
        assert!(s.selection.is_empty(), "{:?}", s.selection.focus);
        assert!(s.body.is_none());
    });
}

#[gpui_kit::test]
fn empty_menu_asks_then_destroys_the_folder(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    let trash = store.mailbox_by_role("default", "trash").unwrap().unwrap();
    let trashed = store.email_ids_in_mailbox("default", &trash.id).unwrap();
    let folder = Folder::Mailbox {
        account_id: "default".into(),
        id: trash.id.clone(),
    };

    assert_eq!(trashed.len(), 1, "the fixture has one trashed message");

    let prompt = in_app(cx, &state, |s, cx| {
        s.open_empty_menu(folder.clone(), "Trash".into(), 1.0, 2.0, cx);
        s.confirm_empty(cx);
        assert!(s.menu.is_none());

        s.confirm.clone().unwrap()
    });

    assert_eq!(prompt.title, "Empty Trash?");
    assert_eq!(
        prompt.body,
        "1 message will be deleted permanently. This cannot be undone."
    );
    assert_eq!(prompt.accept_label, "Empty Trash");
    assert_eq!(prompt.on_accept, Accept::Empty(folder.clone()));
    assert_eq!(
        empty_prompt(Folder::Unsure, "Spam", 3).body,
        "3 messages will be deleted permanently. This cannot be undone."
    );

    let done = Rc::new(Cell::new(false));
    let done_flag = done.clone();

    in_app(cx, &state, |s, cx| {
        let task = s.empty_folder(folder, cx);

        cx.spawn(async move |_, _| {
            task.await;
            done_flag.set(true);
        })
        .detach();
    });
    drive(cx, window, &state, |_| done.get());

    assert!(
        store
            .email_ids_in_mailbox("default", &trash.id)
            .unwrap()
            .is_empty()
    );
    assert!(store.email("default", "fx-01").unwrap().is_some());
    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(total(s, &trash.id), 0);
        assert_eq!(s.status, "Permanently deleted 1 message");
    });
}

#[gpui_kit::test]
async fn unsure_folder_lists_unsure_mail_until_corrected(cx: &mut TestAppContext) {
    let (_window, state) = setup(backend_with(Config::default()), cx);
    let b = cx.read(|cx| state.read(cx).backend.clone());

    posto_core::fixtures::seed(&b.store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        assert_eq!(s.unsure.get("default"), Some(&1));

        s.selected_mailbox = Some(Folder::Unsure);
        s.reload_list(cx)
    });
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(listed_ids(s), ["fx-05"]);
        // Applied, so its labels speak for it.
        assert_eq!(s.classified.get("default/fx-05"), None);
        assert_eq!(tray_label(&b.cfg, &Tray::SPAM), "Junk");
        assert_eq!(tray_label(&b.cfg, &Tray::new("receipts")), "Receipts");
    });

    runtime()
        .block_on(classify::correct(
            &b.cfg,
            &b.store,
            &HashMap::new(),
            &MsgRef::new("default", "fx-05"),
            Tray::new("receipts"),
        ))
        .unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.reload_list(cx)
    });
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty(), "{:?}", s.emails);
        assert_eq!(s.unsure.get("default"), Some(&0));
    });
}

#[gpui_kit::test]
async fn manual_sync_in_ui_test_mode_classifies_the_queue_offline(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let b = cx.read(|cx| state.read(cx).backend.clone());

    posto_core::fixtures::seed(&b.store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    // Classification is off in the default config; UI test mode runs the fake anyway.
    assert!(!b.cfg.classify.enabled);
    assert_eq!(b.store.classify_queue_len("default").unwrap(), 1);

    let sync_task = in_app(cx, &state, |s, cx| s.run_sync(true, cx));
    sync_task.await;

    let row = b.store.classification("default", "fx-11").unwrap().unwrap();
    let receipts = b
        .store
        .top_level_mailbox_by_name("default", "Receipts")
        .unwrap()
        .unwrap();

    assert!(row.applied, "{row:?}");
    assert_eq!(b.store.classify_queue_len("default").unwrap(), 0);
    assert!(
        b.store
            .email("default", "fx-11")
            .unwrap()
            .unwrap()
            .mailbox_ids
            .contains(&receipts.id)
    );

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.status.contains("Classified 1"), "{}", s.status);

        // The badges follow the classifier's moves, not the pre-classification counts.
        let badges: Vec<(String, i64, i64)> = s
            .mailboxes
            .iter()
            .filter(|m| m.total > 0)
            .map(|m| (m.id.clone(), m.total, m.unread))
            .collect();

        assert_eq!(badges, {
            let mut counted = b.store.counts("default").unwrap();
            let order: Vec<String> = s.mailboxes.iter().map(|m| m.id.clone()).collect();

            counted.sort_by_key(|(id, ..)| order.iter().position(|o| o == id));
            counted
        });
    });
}

#[gpui_kit::test]
fn message_menu_archives_the_selection_it_was_opened_on(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let keys: Vec<String> = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.reload_list(cx).detach();

        s.emails
            .iter()
            .take(3)
            .map(|e| e.msg_ref().to_string())
            .collect()
    });

    // A right-click outside the selection selects that row alone.
    in_app(cx, &state, |s, cx| {
        s.click_email(&keys[0], Click::Plain, cx);
        s.click_email(&keys[1], Click::Toggle, cx);
        s.open_message_menu(&keys[2], 5.0, 6.0, cx);

        assert_eq!(s.selected_refs().len(), 1);
        assert_eq!(s.menu.as_ref().map(|m| &m.kind), Some(&MenuKind::Messages));
    });

    // One inside it keeps the whole selection.
    let picked = in_app(cx, &state, |s, cx| {
        s.click_email(&keys[0], Click::Plain, cx);
        s.click_email(&keys[1], Click::Toggle, cx);
        s.open_message_menu(&keys[1], 5.0, 6.0, cx);

        let picked = s.selected_refs();

        assert_eq!(picked.len(), 2);

        s.menu_action(Action::Archive, cx);
        assert!(s.menu.is_none());

        picked
    });

    let archive = store
        .mailbox_by_role("default", "archive")
        .unwrap()
        .unwrap();

    drive(cx, window, &state, |_| {
        picked.iter().all(|r| {
            store
                .email(&r.account_id, &r.id)
                .unwrap()
                .unwrap()
                .mailbox_ids
                == [archive.id.clone()]
        })
    });
}

#[gpui_kit::test]
fn unsubscribe_posts_once_or_writes_to_the_list(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let r = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "mb-newsletters".into(),
        });
        s.reload_list(cx).detach();

        let r = s
            .emails
            .iter()
            .find(|e| e.from[0].email == "editor@sundaylongread.example")
            .expect("a Sunday Long Read issue is listed")
            .msg_ref();

        s.click_email(&r.to_string(), Click::Plain, cx);
        s.load_body(r.clone(), cx).detach();

        r
    });

    drive(cx, window, &state, |s| {
        s.body.as_ref().is_some_and(|(key, _)| *key == r)
    });

    // The fixture offers one-click; UI test mode skips the POST itself.
    in_app(cx, &state, |s, cx| s.unsubscribe_focused(cx).detach());
    drive(cx, window, &state, |s| s.status.starts_with("Unsubscribed"));

    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Unsubscribed from The Sunday Long Read"
    );

    // Without one-click, a mailto link becomes a draft from that account.
    in_app(cx, &state, |s, cx| {
        if let Some((key, body)) = s.body.clone() {
            let mut updated = (*body).clone();

            updated.unsubscribe = Some(unsubscribe::Unsubscribe {
                https: None,
                mailto: Some("mailto:leave@sundaylongread.example".into()),
                one_click: false,
            });
            s.set_body(key, updated);
        }

        s.unsubscribe_focused(cx).detach();
    });

    drive(cx, window, &state, |s| s.composer.is_some());

    let draft = cx.read(|cx| state.read(cx).composer.clone().expect("no composer opened"));

    assert_eq!(draft.account_id, "default");
    assert_eq!(draft.to[0].email, "leave@sundaylongread.example");
    assert_eq!(draft.subject, "unsubscribe");
}

#[gpui_kit::test]
async fn taking_the_unsure_label_off_settles_the_message(cx: &mut TestAppContext) {
    // UI test mode: no connection, so nothing reaches a server.
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Unsure);
        s.reload_list(cx)
    });
    reload.await;

    assert_eq!(
        cx.read(|cx| state.read(cx).unsure.get("default").copied()),
        Some(1)
    );

    let r = MsgRef::new("default", "fx-05");
    let applied = in_app(cx, &state, |s, cx| {
        s.apply_local(
            std::slice::from_ref(&r),
            actions::Action::PatchMailboxes {
                add: vec![],
                remove: vec!["mb-unsure".into()],
            },
            cx,
        )
    });
    applied.await.unwrap();

    let reload = in_app(cx, &state, |s, cx| s.reload_list(cx));
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty(), "{:?}", s.emails);
        assert_eq!(s.unsure.get("default"), Some(&0));
        assert_eq!(
            s.mailboxes
                .iter()
                .find(|m| m.id == "mb-unsure")
                .map(|m| m.total),
            Some(0)
        );
    });
}

/// Answers the calls a correction makes: creating a mailbox and patching mail.
struct FakeJmap;

impl wiremock::Respond for FakeJmap {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let call = &body["methodCalls"][0];
        let name = call[0].as_str().unwrap();
        let result = match name {
            "Mailbox/set" => {
                serde_json::json!({ "created": { "c": { "id": "mb-statements" } } })
            }
            "Email/set" => {
                let done: serde_json::Map<String, serde_json::Value> = call[1]["update"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(|id| (id.clone(), serde_json::Value::Null))
                    .collect();

                serde_json::json!({ "updated": done })
            }
            other => panic!("unexpected JMAP call {other}"),
        };

        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "methodResponses": [[name, result, "0"]] }))
    }
}

#[gpui_kit::test]
async fn correcting_into_a_new_tray_folder_adds_it_to_the_sidebar(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    cx.executor().allow_parking();

    let (server, client) = runtime().block_on(async {
        let server = MockServer::start().await;
        let session = include_str!("../../../posto-core/tests/fixtures/session.json")
            .replace("{{base}}", &server.uri());

        Mock::given(method("GET"))
            .and(path("/session"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(session)
                    .insert_header("content-type", "application/json"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .respond_with(FakeJmap)
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });

    let mut cfg = Config::default();

    // The fixture has no such folder, so the correction has to create it.
    cfg.classify
        .trays
        .insert("receipts".into(), "Statements".into());

    let (_window, state) = setup(backend_with(cfg), cx);
    let b = cx.read(|cx| state.read(cx).backend.clone());

    posto_core::fixtures::seed(&b.store).unwrap();
    in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        assert!(!s.mailboxes.iter().any(|m| m.name == "Statements"));
    });

    let clients = HashMap::from([("default".to_string(), Arc::new(client))]);
    let task = in_app(cx, &state, |s, cx| {
        s.correct_refs(
            b.clone(),
            clients,
            vec![MsgRef::new("default", "fx-01")],
            Tray::new("receipts"),
            cx,
        )
    });
    let (filed, error) = task.await;

    assert_eq!(filed, 1, "{error:?}");

    let added: Vec<Mailbox> = cx.read(|cx| {
        state
            .read(cx)
            .mailboxes
            .iter()
            .filter(|m| m.name == "Statements")
            .cloned()
            .collect()
    });

    assert_eq!(added.len(), 1, "{added:?}");
    assert_eq!(
        added[0].total, 1,
        "the new folder's badge counts the message"
    );

    drop(server);
}

#[gpui_kit::test]
async fn send_draft_acts_on_the_original_in_its_own_account(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.add_account(Account::new("work", "w@x.io")).unwrap();

    let mut ui = backend_with(cfg);

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());
    let mailbox = |account: &str, id: &str| Mailbox {
        account_id: account.into(),
        id: id.into(),
        name: id.into(),
        role: Some(id.into()),
        parent_id: None,
        sort_order: 0,
        total: 0,
        unread: 0,
    };

    for account in ["default", "work"] {
        store
            .upsert_mailboxes(&[mailbox(account, "inbox"), mailbox(account, "archive")])
            .unwrap();

        for id in ["e1", "e2"] {
            store
                .upsert_emails(&[labelled_in(account, id, &["inbox"])])
                .unwrap();
        }
    }

    let to = "a@b.io";
    let reply_to = |id: &str| compose::Draft {
        account_id: "work".into(),
        reply_to_email_id: Some(id.into()),
        reply_to_account_id: Some("default".into()),
        to: vec![Address {
            name: None,
            email: to.into(),
        }],
        ..Default::default()
    };
    let email = |account: &str, id: &str| store.email(account, id).unwrap().unwrap();
    let answered = |e: &EmailSummary| e.keywords.contains(&"$answered".to_string());

    let send1 = in_app(cx, &state, |s, cx| {
        s.composer = Some(reply_to("e1"));
        s.composer_to = to.into();
        s.send_draft(false, cx)
    });
    send1.await;

    assert!(answered(&email("default", "e1")));
    assert!(!answered(&email("work", "e1")));
    assert!(cx.read(|cx| state.read(cx).composer.is_none()));
    assert_eq!(email("default", "e1").mailbox_ids, ["inbox"]);

    let send2 = in_app(cx, &state, |s, cx| {
        s.composer = Some(reply_to("e2"));
        s.composer_to = to.into();
        s.send_draft(true, cx)
    });
    send2.await;

    assert!(cx.read(|cx| state.read(cx).composer.is_none()));
    assert!(answered(&email("default", "e2")));
    assert_eq!(email("default", "e2").mailbox_ids, ["archive"]);
    assert!(!answered(&email("work", "e2")));
    assert_eq!(email("work", "e2").mailbox_ids, ["inbox"]);
}

#[gpui_kit::test]
async fn label_group_refreshes_rows_and_closes_when_selection_leaves(cx: &mut TestAppContext) {
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    store
        .upsert_mailboxes(&[
            mailbox_of("default", "inbox", Some("inbox")),
            mailbox_of("default", "promos", None),
        ])
        .unwrap();
    store
        .upsert_emails(&[labelled("e1", &["inbox"]), labelled("e2", &["inbox"])])
        .unwrap();

    in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "inbox".into(),
        });
        s.reload_list(cx).detach();

        let order = s.list_order();

        assert_eq!(order.len(), 2);

        s.selection = Selection {
            anchor: order.first().cloned(),
            focus: order.first().cloned(),
            ids: order,
        };
        s.show_label_picker = true;
    });

    let step1 = in_app(cx, &state, |s, cx| s.label_group("name:promos".into(), cx));
    step1.await;

    cx.read(|cx| {
        let s = state.read(cx);

        for e in &s.emails {
            assert_eq!(e.mailbox_ids, ["inbox", "promos"], "{}", e.id);
        }

        assert_eq!(
            label_state(
                &selected_emails(&s.emails, &s.selection),
                &members(&[("default", "promos")]),
            ),
            LabelState::All
        );
        assert!(s.show_label_picker);
    });

    let step2 = in_app(cx, &state, |s, cx| s.label_group("role:inbox".into(), cx));
    step2.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty(), "{:?}", s.emails);
        assert!(s.selected_refs().is_empty());
        assert!(!s.show_label_picker);
    });

    // An action pending: the activation is ignored.
    let step3 = in_app(cx, &state, |s, cx| {
        s.show_label_picker = true;
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "promos".into(),
        });
        s.reload_list(cx).detach();

        let order = s.list_order();

        s.selection = Selection {
            anchor: order.first().cloned(),
            focus: order.first().cloned(),
            ids: order,
        };
        s.busy = true;
        s.label_group("role:inbox".into(), cx)
    });
    step3.await;

    in_app(cx, &state, |s, _| {
        s.busy = false;

        for e in &s.emails {
            assert_eq!(e.mailbox_ids, ["promos"], "{}", e.id);
        }

        assert_eq!(s.selection.ids.len(), 2);
        assert!(s.show_label_picker);
    });
}

#[gpui_kit::test]
async fn move_from_merged_view_attempts_every_account_and_settles(cx: &mut TestAppContext) {
    let (_window, state, store) = two_accounts(cx);

    store
        .upsert_mailboxes(&[
            named_box("default", "inbox", "Inbox", Some("inbox"), None),
            named_box("default", "receipts", "Receipts", None, None),
            named_box("work", "inbox", "Inbox", Some("inbox"), None),
        ])
        .unwrap();
    store
        .upsert_emails(&[
            labelled_in("default", "e1", &["inbox"]),
            labelled_in("work", "e1", &["inbox"]),
        ])
        .unwrap();
    select_merged(cx, &state, "role:inbox", false);

    assert_eq!(cx.read(|cx| state.read(cx).selected_refs().len()), 2);

    let moved = in_app(cx, &state, |s, cx| {
        s.move_to_group("name:receipts".into(), cx)
    });
    moved.await;

    let email = |account: &str| store.email(account, "e1").unwrap().unwrap();

    assert_eq!(email("default").mailbox_ids, ["receipts"]);
    assert_eq!(email("work").mailbox_ids, ["inbox"]);
    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(s.status, "Moved 1 of 2 messages; no \"Receipts\" in Work");
        assert_eq!(s.list_order(), ["work/e1"]);
        assert!(!s.selection.is_selected("default/e1"));
    });
}

#[gpui_kit::test]
async fn move_from_merged_view_reports_a_refused_account_in_either_order(cx: &mut TestAppContext) {
    let (_window, state, store) = two_accounts(cx);

    for account in ["default", "work"] {
        store
            .upsert_mailboxes(&[
                named_box(account, "inbox", "Inbox", Some("inbox"), None),
                named_box(account, "receipts", "Receipts", None, None),
            ])
            .unwrap();
        store
            .upsert_emails(&[labelled_in(account, "e1", &["inbox"])])
            .unwrap();
    }

    store
        .set_account_state("work", "provider", "proton")
        .unwrap();

    for reverse in [false, true] {
        store
            .upsert_emails(&[labelled_in("default", "e1", &["inbox"])])
            .unwrap();
        in_app(cx, &state, |s, _| s.status.clear());
        select_merged(cx, &state, "role:inbox", reverse);

        let first = if reverse { "work/e1" } else { "default/e1" };

        assert_eq!(cx.read(|cx| state.read(cx).selection.ids[0].clone()), first);

        let moved = in_app(cx, &state, |s, cx| {
            s.move_to_group("name:receipts".into(), cx)
        });
        moved.await;

        let email = |account: &str| store.email(account, "e1").unwrap().unwrap();

        assert_eq!(email("default").mailbox_ids, ["receipts"], "{reverse}");
        assert_eq!(email("work").mailbox_ids, ["inbox"], "{reverse}");
        cx.read(|cx| {
            let s = state.read(cx);

            assert_eq!(
                s.status,
                "Moved 1 of 2 messages; Work: not available for this account: moving to a label on Proton accounts",
                "{reverse}"
            );
            assert_eq!(s.list_order(), ["work/e1"], "{reverse}");
        });
    }
}

#[gpui_kit::test]
async fn label_from_merged_view_removes_every_member_and_names_missing_accounts(
    cx: &mut TestAppContext,
) {
    let (_window, state, store) = two_accounts(cx);

    store
        .upsert_mailboxes(&[
            named_box("default", "inbox", "Inbox", Some("inbox"), None),
            named_box("default", "rc1", "Receipts", None, None),
            named_box("default", "rc2", "Receipts", None, Some("inbox")),
            named_box("work", "inbox", "Inbox", Some("inbox"), None),
        ])
        .unwrap();
    store
        .upsert_emails(&[
            labelled_in("default", "e1", &["inbox", "rc1", "rc2"]),
            labelled_in("default", "e2", &["rc1"]),
            labelled_in("work", "e1", &["inbox"]),
        ])
        .unwrap();
    select_merged(cx, &state, "role:inbox", false);

    let step1 = in_app(cx, &state, |s, cx| {
        s.show_label_picker = true;
        s.label_group("name:receipts".into(), cx)
    });
    step1.await;

    let email = |account: &str, id: &str| store.email(account, id).unwrap().unwrap();

    assert_eq!(email("default", "e1").mailbox_ids, ["inbox"]);
    assert_eq!(email("work", "e1").mailbox_ids, ["inbox"]);
    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(
            s.status,
            "Removed label from 1 of 2 messages; no \"Receipts\" in Work"
        );
        assert!(s.show_label_picker);
    });

    let step2 = in_app(cx, &state, |s, cx| {
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "rc1".into(),
        });
        s.reload_list(cx).detach();

        let only = "default/e2".to_string();

        s.selection = Selection {
            anchor: Some(only.clone()),
            focus: Some(only.clone()),
            ids: vec![only],
        };
        s.label_group("name:receipts".into(), cx)
    });
    step2.await;

    assert_eq!(email("default", "e2").mailbox_ids, ["rc1"]);
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "A message must keep at least one label."
    );
}

#[gpui_kit::test]
async fn merged_view_hides_the_classification_chip_of_the_open_group(cx: &mut TestAppContext) {
    let (window, state, store) = two_accounts(cx);

    // Tray `receipts` is filed under a mailbox called Promos; the first
    // account spells it with spaces, which grouping ignores.
    in_app(cx, &state, |s, _| {
        s.backend
            .cfg
            .classify
            .trays
            .insert("receipts".into(), "Promos".into());
    });
    store
        .upsert_mailboxes(&[
            named_box("default", "inbox", "Inbox", Some("inbox"), None),
            named_box("default", "promos", " Promos ", None, None),
            named_box("work", "inbox", "Inbox", Some("inbox"), None),
            named_box("work", "promos", "Promos", None, None),
        ])
        .unwrap();
    store
        .upsert_emails(&[labelled_in("work", "p1", &["promos"])])
        .unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Merged {
            key: "name:promos".into(),
        });
        s.reload_list(cx)
    });
    reload.await;

    assert_eq!(cx.read(|cx| state.read(cx).list_order()), ["work/p1"]);

    // Classified as `receipts`, which this config files under Promos.
    store
        .put_classification(&Classified {
            account_id: "work".into(),
            email_id: "p1".into(),
            tray: "receipts".into(),
            probs: Default::default(),
            urgency: 1,
            personal: 0.1,
            action: 0.0,
            unsure: false,
            model: "test".into(),
            input_tokens: 0,
            classified_at: "2026-10-12T10:00:00Z".into(),
            corrected_tray: None,
            applied: false,
            apply_error: None,
        })
        .unwrap();

    let reload = in_app(cx, &state, |s, cx| s.reload_list(cx));
    reload.await;

    assert!(cx.read(|cx| state.read(cx).classified.contains_key("work/p1")));

    let row_texts = texts_in(cx, window, (ElementId::from("row"), "work/p1"));

    assert!(
        !row_texts.iter().any(|t| t == "Promos"),
        "the open group's name came back as a tray chip: {row_texts:?}"
    );
}

#[gpui_kit::test]
async fn blocked_label_row_reports_why_on_enter_and_click(cx: &mut TestAppContext) {
    let (window, state, store) = two_accounts(cx);

    store
        .upsert_mailboxes(&[named_box("default", "receipts", "Receipts", None, None)])
        .unwrap();
    // default/e1 has only the label, so removing it is refused; work has no such mailbox.
    store
        .upsert_emails(&[
            labelled_in("default", "e1", &["receipts"]),
            labelled_in("work", "e1", &["inbox"]),
        ])
        .unwrap();
    select_merged(cx, &state, "name:receipts", false);
    in_app(cx, &state, |s, cx| {
        s.emails = vec![
            store.email("default", "e1").unwrap().unwrap(),
            store.email("work", "e1").unwrap().unwrap(),
        ];
        s.selection = Selection {
            anchor: Some("default/e1".into()),
            focus: Some("default/e1".into()),
            ids: vec!["default/e1".into(), "work/e1".into()],
        };
        s.show_label_picker = true;
        cx.notify();
    });

    let toast = "A message must keep at least one label.";

    in_app(cx, &state, |s, _| s.status.clear());
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.read(|cx| state.read(cx).status.clone()), toast, "enter");
    assert_eq!(
        store.email("default", "e1").unwrap().unwrap().mailbox_ids,
        ["receipts"],
        "enter"
    );

    in_app(cx, &state, |s, _| s.status.clear());
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click((ElementId::from("picker-row"), "name:receipts"), cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.read(|cx| state.read(cx).status.clone()), toast, "click");
    assert_eq!(
        store.email("default", "e1").unwrap().unwrap().mailbox_ids,
        ["receipts"],
        "click"
    );
}

#[gpui_kit::test]
async fn triage_folder_lists_owed_mail_oldest_first(cx: &mut TestAppContext) {
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        assert_eq!(s.triage, 4);

        s.selected_mailbox = Some(Folder::Triage);
        s.reload_list(cx)
    });
    reload.await;

    assert_eq!(
        cx.read(|cx| listed_ids(state.read(cx))),
        ["fx-07", "fx-05", "fx-03", "fx-11"]
    );

    let act1 = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    act1.await.unwrap();

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(listed_ids(s), ["fx-05", "fx-03", "fx-11"]);
        assert_eq!(s.triage, 3);
    });

    let act2 = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-03")],
            actions::Action::Unflag,
            cx,
        )
    });
    act2.await.unwrap();

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(listed_ids(s), ["fx-05", "fx-11"]);
        assert_eq!(s.triage, 2);
    });

    for id in ["fx-05", "fx-11"] {
        let act = in_app(cx, &state, |s, cx| {
            s.act_on_emails(&[MsgRef::new("default", id)], actions::Action::Archive, cx)
        });
        act.await.unwrap();
    }

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty());
        assert_eq!(s.triage, 0);
    });
}

#[gpui_kit::test]
async fn triage_row_is_always_shown_and_titles_the_list(cx: &mut TestAppContext) {
    let (window, state) = setup(backend_with(Config::default()), cx);

    assert!(has_text(cx, window, "Triage"));
    assert_eq!(cx.read(|cx| state.read(cx).triage), 0);

    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Triage);
        // A page smaller than the total, so the title cannot be the loaded row count.
        s.list_limit = 2;
        s.reload_list(cx)
    });
    reload.await;

    assert_eq!(cx.read(|cx| state.read(cx).emails.len()), 2);
    assert!(has_text(cx, window, "4 to deal with"));
}

#[gpui_kit::test]
async fn triage_drops_a_replied_original_after_send(cx: &mut TestAppContext) {
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Triage);
        s.reload_list(cx)
    });
    reload.await;

    assert_eq!(
        cx.read(|cx| listed_ids(state.read(cx))),
        ["fx-07", "fx-05", "fx-03", "fx-11"]
    );

    // UI test mode skips `compose::send`, which marks the original answered.
    store
        .set_keywords("default", "fx-05", &["$seen".into(), "$answered".into()])
        .unwrap();

    assert_eq!(
        cx.read(|cx| listed_ids(state.read(cx))),
        ["fx-07", "fx-05", "fx-03", "fx-11"]
    );

    let to = "a@b.io";
    let sent = in_app(cx, &state, |s, cx| {
        s.composer = Some(compose::Draft {
            account_id: "default".into(),
            reply_to_email_id: Some("fx-05".into()),
            reply_to_account_id: Some("default".into()),
            to: vec![Address {
                name: None,
                email: to.into(),
            }],
            ..Default::default()
        });
        s.composer_to = to.into();
        s.send_draft(false, cx)
    });
    sent.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(listed_ids(s), ["fx-07", "fx-03", "fx-11"]);
        assert_eq!(s.triage, 3);
    });
}

#[gpui_kit::test]
async fn triage_tags_accounts_with_several_accounts(cx: &mut TestAppContext) {
    let (window, state, store) = two_accounts(cx);
    let flagged = |account: &str, id: &str, received_at: &str| EmailSummary {
        received_at: received_at.into(),
        keywords: vec!["$flagged".into()],
        ..labelled_in(account, id, &["inbox"])
    };

    store
        .upsert_mailboxes(&[
            named_box("default", "inbox", "Inbox", Some("inbox"), None),
            named_box("work", "inbox", "Inbox", Some("inbox"), None),
        ])
        .unwrap();
    store
        .upsert_emails(&[
            flagged("default", "e1", "2026-10-12T10:00:00Z"),
            flagged("work", "e2", "2026-10-11T10:00:00Z"),
        ])
        .unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Triage);
        s.reload_list(cx)
    });
    reload.await;

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(s.list_order(), ["work/e2", "default/e1"]);
        assert_eq!(s.triage, 2);
    });
    assert!(
        texts_in(cx, window, "message-list")
            .iter()
            .any(|t| t == "Work")
    );
}

/// A JMAP server that refuses every `Email/set` and, asked afterwards,
/// still holds `fx-07` in the inbox with the server's own counts.
struct Refusing;

impl wiremock::Respond for Refusing {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let call = &body["methodCalls"][0];
        let name = call[0].as_str().unwrap();
        let result = match name {
            "Email/set" => {
                let refused: serde_json::Map<String, serde_json::Value> = call[1]["update"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(|id| (id.clone(), serde_json::json!({ "type": "forbidden" })))
                    .collect();

                serde_json::json!({ "notUpdated": refused })
            }
            "Email/get" => serde_json::json!({
                "state": "s1",
                "list": [{
                    "id": "fx-07",
                    "threadId": "t-fx-07",
                    "receivedAt": "2026-10-05T17:45:00Z",
                    "mailboxIds": { "mb-inbox": true },
                    "keywords": { "$seen": true, "$flagged": true },
                    "from": [{ "name": "Sofie Berg", "email": "sofie@example.net" }],
                    "to": [{ "name": null, "email": "me@example.com" }],
                    "cc": null,
                    "subject": "Weekend plans",
                    "preview": "Cabin is booked",
                    "size": 100,
                    "hasAttachment": false
                }]
            }),
            "Mailbox/get" => serde_json::json!({
                "state": "m1",
                "list": [
                    {
                        "id": "mb-inbox", "name": "Inbox", "role": "inbox",
                        "parentId": null, "sortOrder": 1,
                        "totalEmails": 77, "unreadEmails": 7
                    },
                    {
                        "id": "mb-archive", "name": "Archive", "role": "archive",
                        "parentId": null, "sortOrder": 2,
                        "totalEmails": 33, "unreadEmails": 3
                    }
                ]
            }),
            other => panic!("unexpected JMAP call {other}"),
        };

        wiremock::ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({ "methodResponses": [[name, result, "0"]] }))
    }
}

/// A wiremock server that answers like [`Refusing`], and a backend that
/// holds a connection to it for `default` (so `get_client` never reads
/// `secrets.toml`) and never syncs on its own.
fn refusing_backend() -> (wiremock::MockServer, Backend) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    runtime().block_on(async {
        let server = MockServer::start().await;
        let session = include_str!("../../../posto-core/tests/fixtures/session.json")
            .replace("{{base}}", &server.uri());

        Mock::given(method("GET"))
            .and(path("/session"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(session)
                    .insert_header("content-type", "application/json"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .respond_with(Refusing)
            .mount(&server)
            .await;

        let mut cfg = Config::default();

        cfg.sync.refresh_minutes = 0;

        let mut backend = backend_with(cfg);
        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        backend.clients.insert("default".into(), Arc::new(client));

        (server, backend)
    })
}

#[gpui_kit::test]
async fn optimistic_archive_changes_badges_then_drains(cx: &mut TestAppContext) {
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let (inbox, archive) = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        (total(s, "mb-inbox"), total(s, "mb-archive"))
    });

    let act = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    act.await.unwrap();

    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(total(s, "mb-inbox"), inbox - 1);
        assert_eq!(total(s, "mb-archive"), archive + 1);
        assert_eq!(s.jobs.len(), 1);
        assert!(
            matches!(&s.jobs[0], Job::Push(q) if q.pending.ids == ["fx-07"]),
            "the queue holds one push of fx-07"
        );
        assert!(s.draining);
        assert_eq!(store.stale_ids("default").unwrap(), ["fx-07"]);
    });

    drive(cx, window, &state, idle);

    assert!(cx.read(|cx| state.read(cx).in_flight.is_none()));
    assert_eq!(
        store
            .email("default", "fx-07")
            .unwrap()
            .unwrap()
            .mailbox_ids,
        ["mb-archive"]
    );
}

#[gpui_kit::test]
async fn refused_push_restores_the_message_from_the_server(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let (server, ui) = refusing_backend();
    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "mb-inbox".into(),
        });
        s.reload_list(cx)
    });
    reload.await;

    assert!(cx.read(|cx| state.read(cx).emails.iter().any(|e| e.id == "fx-07")));

    let act = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    act.await.unwrap();

    assert!(!cx.read(|cx| state.read(cx).emails.iter().any(|e| e.id == "fx-07")));

    drive(cx, window, &state, |s| {
        idle(s) && s.status.starts_with("The server refused")
    });
    drive(cx, window, &state, |s| {
        s.emails.iter().any(|e| e.id == "fx-07")
    });

    assert_eq!(
        store
            .email("default", "fx-07")
            .unwrap()
            .unwrap()
            .mailbox_ids,
        ["mb-inbox"]
    );
    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(total(s, "mb-inbox"), 77);
        assert_eq!(s.status, "The server refused 1 message");
    });
    assert!(store.stale_ids("default").unwrap().is_empty());

    let methods: Vec<String> = runtime()
        .block_on(server.received_requests())
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/api")
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();

            body["methodCalls"][0][0].as_str().unwrap().to_string()
        })
        .collect();

    assert_eq!(methods, ["Email/set", "Email/get", "Mailbox/get"]);
}

#[gpui_kit::test]
async fn destroy_is_not_queued(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    let act = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-14")],
            actions::Action::Destroy,
            cx,
        )
    });
    act.await.unwrap();

    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.jobs.is_empty());
        assert!(!s.draining);
    });
    assert!(store.email("default", "fx-14").unwrap().is_none());
    assert!(store.stale_ids("default").unwrap().is_empty());
}

#[gpui_kit::test]
async fn jobs_run_in_queue_order(cx: &mut TestAppContext) {
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let log_a = log.clone();
    let log_b = log.clone();

    let act = in_app(cx, &state, |s, cx| {
        let weak_a = cx.weak_entity();
        let async_a = cx.to_async();

        s.enqueue(
            Job::Run(Box::pin(async move {
                let len = weak_a.read_with(&async_a, |s, _| s.jobs.len()).unwrap();

                log_a.borrow_mut().push(format!("a:{len}"));
            })),
            cx,
        );

        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    act.await.unwrap();

    in_app(cx, &state, |s, cx| {
        let weak_b = cx.weak_entity();
        let async_b = cx.to_async();

        s.enqueue(
            Job::Run(Box::pin(async move {
                let (len, in_flight) = weak_b
                    .read_with(&async_b, |s, _| (s.jobs.len(), s.in_flight.is_some()))
                    .unwrap();

                log_b.borrow_mut().push(format!("b:{len}:{in_flight}"));
            })),
            cx,
        );
    });

    drive(cx, window, &state, idle);

    assert_eq!(*log.borrow(), ["a:2", "b:0:false"]);
}

#[gpui_kit::test]
async fn empty_trash_destroys_only_what_was_confirmed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    let trash = store.mailbox_by_role("default", "trash").unwrap().unwrap();
    let folder = Folder::Mailbox {
        account_id: "default".into(),
        id: trash.id.clone(),
    };
    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let gate = Rc::new(Cell::new(false));
    let done = Rc::new(Cell::new(false));
    let log_gate = log.clone();
    let gate_flag = gate.clone();
    let done_flag = done.clone();

    // A job that holds the queue.
    in_app(cx, &state, |s, cx| {
        let async_cx = cx.to_async();

        s.enqueue(
            Job::Run(Box::pin(async move {
                log_gate.borrow_mut().push("gate".into());

                while !gate_flag.get() {
                    async_cx
                        .background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
            })),
            cx,
        );

        let task = s.empty_folder(folder, cx);

        cx.spawn(async move |_, _| {
            task.await;
            done_flag.set(true);
        })
        .detach();
    });

    // The gate job is running and the empty job waits behind it.
    drive(cx, window, &state, |s| {
        !log.borrow().is_empty() && s.jobs.iter().any(|j| matches!(j, Job::Run(_)))
    });

    assert!(!done.get());
    assert!(store.email("default", "fx-14").unwrap().is_some());

    // Deleted after the question was confirmed: moves to Trash, and its
    // push queues after the empty job.
    let act = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Delete,
            cx,
        )
    });
    act.await.unwrap();
    gate.set(true);

    drive(cx, window, &state, |s| done.get() && idle(s));

    assert!(store.email("default", "fx-14").unwrap().is_none());
    assert_eq!(
        store
            .email("default", "fx-07")
            .unwrap()
            .map(|e| e.mailbox_ids),
        Some(vec!["mb-trash".to_string()])
    );
}

#[gpui_kit::test]
async fn a_report_never_blocks_the_queue(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let (_server, ui) = refusing_backend();
    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let log_ran = log.clone();

    // An action in progress: the report of a push waits for it.
    let act = in_app(cx, &state, |s, cx| {
        s.busy = true;
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    act.await.unwrap();

    in_app(cx, &state, |s, cx| {
        s.enqueue(
            Job::Run(Box::pin(async move {
                log_ran.borrow_mut().push("ran".into());
            })),
            cx,
        );
    });

    // A worker that awaited the report would wait for busy forever.
    drive(cx, window, &state, |_| {
        log.borrow().iter().any(|l| l == "ran")
    });

    assert!(!cx.read(|cx| state.read(cx).status.starts_with("The server refused")));

    in_app(cx, &state, |s, _| s.busy = false);

    drive(cx, window, &state, |s| {
        s.status == "The server refused 1 message"
    });
}

/// Marks the child process of [`rerun_isolated`].
const CHILD: &str = "POSTO_GUI_TEST_CHILD";
/// The TypeSafe key a child runs with. Not a real key.
const DUMMY_KEY: &str = "dummy-key-not-real";

/// True in the child process of [`rerun_isolated`]. Refuses to go on unless
/// the child's data directory is a temp dir and its credentials are the
/// dummy ones, so a test body never reads the real `secrets.toml`.
fn isolated_child() -> bool {
    if std::env::var_os(CHILD).is_none() {
        return false;
    }

    let dir = std::env::var_os("POSTO_DATA_DIR").map(std::path::PathBuf::from);

    assert!(
        dir.is_some_and(|d| d.starts_with(std::env::temp_dir())),
        "an isolated child needs a temp data dir"
    );
    assert_eq!(std::env::var("TYPESAFE_API_KEY").as_deref(), Ok(DUMMY_KEY));
    assert!(std::env::var_os("POSTO_TOKEN").is_none());

    true
}

/// Runs test `name` again in a child process with its own empty data
/// directory, no `POSTO_TOKEN` and a dummy TypeSafe key (the process
/// environment is never changed in-process), and fails with the child's
/// output when it fails or does not run exactly one passing test.
fn rerun_isolated(name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(CHILD, "1")
        .env("POSTO_DATA_DIR", dir.path())
        .env("TYPESAFE_API_KEY", DUMMY_KEY)
        .env_remove("POSTO_TOKEN")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("running 1 test") && stdout.contains("1 passed"),
        "expected child to run and pass 1 test:\n{stdout}{stderr}"
    );
}

/// The method names of the `POST /api` requests `server` received, in order.
fn api_methods(server: &wiremock::MockServer) -> Vec<String> {
    runtime()
        .block_on(server.received_requests())
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/api")
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();

            body["methodCalls"][0][0]
                .as_str()
                .unwrap_or("?")
                .to_string()
        })
        .collect()
}

/// Mounts the JMAP session at `/session` and, delayed, at `/slow-session`.
async fn mount_sessions(server: &wiremock::MockServer, delay: Duration) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let session = include_str!("../../../posto-core/tests/fixtures/session.json")
        .replace("{{base}}", &server.uri());
    let answer = || {
        ResponseTemplate::new(200)
            .set_body_string(session.clone())
            .insert_header("content-type", "application/json")
    };

    Mock::given(method("GET"))
        .and(path("/session"))
        .respond_with(answer())
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/slow-session"))
        .respond_with(answer().set_delay(delay))
        .mount(server)
        .await;
}

/// Waits until `server` has received a request for `path`, then changes
/// the settings as Settings Save does: another session URL for `default`,
/// and every connection reset.
fn change_settings_when_requested(
    cx: &mut TestAppContext,
    state: &Entity<AppState>,
    server: Arc<wiremock::MockServer>,
    path: &'static str,
) {
    in_app(cx, state, |s, cx| {
        let tokio = s.tokio.clone();

        cx.spawn(async move |this, cx| {
            loop {
                let server_ref = server.clone();
                let seen = tokio
                    .run(async move {
                        server_ref
                            .received_requests()
                            .await
                            .unwrap()
                            .iter()
                            .any(|r| r.url.path() == path)
                    })
                    .await
                    .unwrap_or(false);

                if seen {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;
            }

            let _ = this.update(cx, |s, cx| {
                s.backend.cfg.accounts[0].session_url = "http://127.0.0.1:1/session".into();
                s.reset_clients(cx);
            });
        })
        .detach();
    });
}

#[gpui_kit::test]
fn sync_stops_after_settings_change_during_connect(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const NAME: &str = "ui_tests::state::sync_stops_after_settings_change_during_connect";

    if !isolated_child() {
        return rerun_isolated(NAME);
    }

    cx.executor().allow_parking();

    let (server, client) = runtime().block_on(async {
        let server = Arc::new(MockServer::start().await);

        mount_sessions(&server, Duration::from_millis(300)).await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "methodResponses": [] })),
            )
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });

    // `default` has a cached client; `work` has a token (in the child's own
    // data dir) and a slow session, so its lookup is the window.
    let mut cfg = Config::default();

    cfg.add_account(Account::new("work", "w@x.io")).unwrap();
    cfg.sync.refresh_minutes = 0;
    cfg.accounts[0].session_url = format!("{}/session", server.uri());
    cfg.accounts[1].session_url = format!("{}/slow-session", server.uri());
    Secrets::set_token("work", "tok").unwrap();

    let mut ui = backend_with(cfg);

    ui.clients.insert("default".into(), Arc::new(client));

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    change_settings_when_requested(cx, &state, server.clone(), "/slow-session");

    let done = Rc::new(Cell::new(false));
    let done_flag = done.clone();

    in_app(cx, &state, |s, cx| {
        let task = s.run_sync(true, cx);

        cx.spawn(async move |_, _| {
            task.await;
            done_flag.set(true);
        })
        .detach();
    });
    drive(cx, window, &state, |_| done.get());

    assert_eq!(
        cx.read(|cx| state.read(cx).backend.conn_rev),
        1,
        "the settings changed during the lookup"
    );
    assert_eq!(
        api_methods(&server),
        Vec::<String>::new(),
        "a sync started through a client of the old settings"
    );
}

/// Answers a sync's requests with a delayed error and accepts `Email/set`.
struct DelayedSync;

impl wiremock::Respond for DelayedSync {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let call = &body["methodCalls"][0];

        if call[0] != "Email/set" {
            return wiremock::ResponseTemplate::new(500).set_delay(Duration::from_millis(300));
        }

        let done: serde_json::Map<String, serde_json::Value> = call[1]["update"]
            .as_object()
            .unwrap()
            .keys()
            .map(|id| (id.clone(), serde_json::Value::Null))
            .collect();

        wiremock::ResponseTemplate::new(200).set_body_json(
            serde_json::json!({ "methodResponses": [["Email/set", { "updated": done }, "0"]] }),
        )
    }
}

#[gpui_kit::test]
fn sync_does_not_start_classifier_after_settings_change(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer};

    const NAME: &str = "ui_tests::state::sync_does_not_start_classifier_after_settings_change";

    if !isolated_child() {
        return rerun_isolated(NAME);
    }

    cx.executor().allow_parking();

    let (server, client) = runtime().block_on(async {
        let server = Arc::new(MockServer::start().await);

        mount_sessions(&server, Duration::ZERO).await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .respond_with(DelayedSync)
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });

    // Classification is on but may ask Jev about nothing (`max_per_run`
    // 0): only the pending correction below can reach the server.
    let mut cfg = Config::default();

    cfg.classify.enabled = true;
    cfg.classify.max_per_run = 0;
    cfg.sync.refresh_minutes = 0;
    cfg.accounts[0].session_url = format!("{}/session", server.uri());

    let mut ui = backend_with(cfg.clone());

    ui.clients.insert("default".into(), Arc::new(client));

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();

    // A correction made offline: recorded, mirrored, not sent.
    runtime()
        .block_on(classify::correct(
            &cfg,
            &store,
            &HashMap::new(),
            &MsgRef::new("default", "fx-07"),
            Tray::new("receipts"),
        ))
        .unwrap();

    assert_eq!(store.pending_classifications().unwrap().len(), 1);

    // The settings change while the sync waits for its first answer.
    change_settings_when_requested(cx, &state, server.clone(), "/api");

    let done = Rc::new(Cell::new(false));
    let done_flag = done.clone();

    in_app(cx, &state, |s, cx| {
        let task = s.run_sync(true, cx);

        cx.spawn(async move |_, _| {
            task.await;
            done_flag.set(true);
        })
        .detach();
    });
    drive(cx, window, &state, |_| done.get());

    assert_eq!(
        cx.read(|cx| state.read(cx).backend.conn_rev),
        1,
        "the settings changed mid-sync"
    );
    assert!(
        !api_methods(&server).iter().any(|m| m == "Email/set"),
        "the classifier wrote through a client of the old settings"
    );
}

#[gpui_kit::test]
fn stale_connection_is_not_cached_after_settings_save(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let (requested, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let mut cfg = Config::default();
    let session_url = session_server(requested.clone(), release.clone());

    cfg.accounts[0].session_url = session_url.clone();

    let (window, state) = setup(backend_with(cfg), cx);
    let outcome: Rc<RefCell<Option<posto_core::Result<Arc<Connection>>>>> =
        Rc::new(RefCell::new(None));
    let outcome_slot = outcome.clone();
    let req_flag = requested.clone();
    let rel_flag = release.clone();

    in_app(cx, &state, |s, cx| {
        let rev = s.backend.conn_rev;
        let url = session_url.clone();
        let connect = s.connect_with(
            "default",
            rev,
            async move { Connection::connect_jmap(&url, "fake-token").await },
            cx,
        );

        cx.spawn(async move |_, _| {
            *outcome_slot.borrow_mut() = Some(connect.await);
        })
        .detach();

        // What Settings Save does while the connection is pending.
        cx.spawn(async move |this, cx| {
            while !req_flag.load(Ordering::SeqCst) {
                cx.background_executor()
                    .timer(Duration::from_millis(5))
                    .await;
            }

            let _ = this.update(cx, |s, cx| {
                s.backend.cfg.accounts[0].session_url = "http://new.invalid/session".into();
                s.reset_clients(cx);
            });
            rel_flag.store(true, Ordering::SeqCst);
        })
        .detach();
    });

    drive(cx, window, &state, |_| outcome.borrow().is_some());

    assert!(
        outcome.borrow().as_ref().unwrap().is_err(),
        "stale client was returned"
    );
    assert!(
        cx.read(|cx| state.read(cx).backend.clients.is_empty()),
        "stale client was cached"
    );
}

#[gpui_kit::test]
async fn concurrent_callers_share_one_connection(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let (requested, release) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(true)),
    );
    let session_url = session_server(requested, release);
    let (_window, state) = setup(backend_with(Config::default()), cx);
    let made = Arc::new(AtomicUsize::new(0));
    let make = || {
        let (made, url) = (made.clone(), session_url.clone());

        async move {
            made.fetch_add(1, Ordering::SeqCst);
            Connection::connect_jmap(&url, "fake-token").await
        }
    };

    // Two sessions holding one Proton refresh token: the second refresh
    // reuses a spent token and the server signs the account out.
    let (a_task, b_task) = in_app(cx, &state, |s, cx| {
        let rev = s.backend.conn_rev;

        (
            s.connect_with("default", rev, make(), cx),
            s.connect_with("default", rev, make(), cx),
        )
    });
    let a = a_task.await;
    let b = b_task.await;

    assert_eq!(made.load(Ordering::SeqCst), 1, "connected twice");
    assert!(Arc::ptr_eq(&a.unwrap(), &b.unwrap()));
}

#[gpui_kit::test]
async fn connect_with_refuses_settings_older_than_the_lock(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let (_window, state) = setup(backend_with(Config::default()), cx);
    let polled = Arc::new(AtomicBool::new(false));
    let flag = polled.clone();
    let connect = in_app(cx, &state, |s, cx| {
        let rev = s.backend.conn_rev;

        s.reset_clients(cx);
        s.connect_with(
            "default",
            rev,
            async move {
                flag.store(true, Ordering::SeqCst);
                Err(Error::Other("unreachable".into()))
            },
            cx,
        )
    });
    let connected = connect.await;

    assert!(connected.is_err(), "settings older than the lock connected");
    assert!(
        cx.read(|cx| state.read(cx).backend.clients.is_empty()),
        "a client was cached"
    );
    assert!(
        !polled.load(Ordering::SeqCst),
        "make ran under settings that had already changed"
    );
}

#[gpui_kit::test]
fn ui_test_mode_never_saves_the_config(cx: &mut TestAppContext) {
    // ui_test = true: never calls the writer.
    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (_window, state) = setup(ui, cx);
    let calls: Rc<RefCell<Vec<Config>>> = Rc::new(RefCell::new(Vec::new()));

    in_app(cx, &state, |s, cx| {
        let recorded = calls.clone();

        s.save_config_with(
            |cfg| {
                recorded.borrow_mut().push(cfg.clone());
                Ok(())
            },
            cx,
        );
    });
    assert!(calls.borrow().is_empty(), "ui_test mode saved the config");

    // ui_test = false and config_error = None: calls the writer once with the current config.
    let mut cfg = Config::default();

    cfg.accounts[0].name = "Saved".into();

    let (_window, state) = setup(backend_with(cfg), cx);

    in_app(cx, &state, |s, cx| {
        let recorded = calls.clone();

        s.save_config_with(
            |cfg| {
                recorded.borrow_mut().push(cfg.clone());
                Ok(())
            },
            cx,
        );
    });
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(calls.borrow()[0].accounts[0].name, "Saved");

    // Error toast when the writer fails.
    in_app(cx, &state, |s, cx| {
        s.save_config_with(|_| Err(Error::Other("disk full".into())), cx);
    });
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Could not save settings: disk full"
    );

    // config_error = Some(...): never calls the writer.
    calls.borrow_mut().clear();

    let mut broken = backend_with(Config::default());

    broken.config_error = Some("malformed config".into());

    let (_window, state) = setup(broken, cx);

    in_app(cx, &state, |s, cx| {
        let recorded = calls.clone();

        s.save_config_with(
            |cfg| {
                recorded.borrow_mut().push(cfg.clone());
                Ok(())
            },
            cx,
        );
    });
    assert!(
        calls.borrow().is_empty(),
        "stand-in config was written despite config_error"
    );
}

/// JMAP fake whose first `Email/get` answers after a delay while tracking
/// `fx-07`'s current server mailbox across successive `Email/set` updates.
struct DelayedReconcile {
    mailbox: Arc<Mutex<String>>,
    get_count: Arc<AtomicUsize>,
    first_get_seen: Arc<AtomicBool>,
}

impl wiremock::Respond for DelayedReconcile {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let call = &body["methodCalls"][0];
        let name = call[0].as_str().unwrap();

        match name {
            "Email/set" => {
                if let Some(patch) = call[1]["update"]["fx-07"].as_object()
                    && let Some(mb) = patch
                        .get("mailboxIds")
                        .and_then(|v| v.as_object())
                        .and_then(|m| m.keys().next())
                {
                    *self.mailbox.lock().unwrap() = mb.clone();
                }

                let result = serde_json::json!({ "updated": { "fx-07": null } });

                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "methodResponses": [[name, result, "0"]] }))
            }
            "Email/get" => {
                let n = self.get_count.fetch_add(1, Ordering::SeqCst);
                let current_mailbox = self.mailbox.lock().unwrap().clone();
                let result = serde_json::json!({
                    "state": format!("s{}", n + 1),
                    "list": [{
                        "id": "fx-07",
                        "threadId": "t-fx-07",
                        "receivedAt": "2026-10-05T17:45:00Z",
                        "mailboxIds": { current_mailbox: true },
                        "keywords": { "$seen": true, "$flagged": true },
                        "from": [{ "name": "Sofie Berg", "email": "sofie@example.net" }],
                        "to": [{ "name": null, "email": "me@example.com" }],
                        "cc": null,
                        "subject": "Weekend plans",
                        "preview": "Cabin is booked",
                        "size": 100,
                        "hasAttachment": false
                    }]
                });
                let mut template = wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "methodResponses": [[name, result, "0"]] }));

                if n == 0 {
                    self.first_get_seen.store(true, Ordering::SeqCst);
                    template = template.set_delay(Duration::from_millis(300));
                }

                template
            }
            "Mailbox/get" => {
                let result = serde_json::json!({
                    "state": "m1",
                    "list": [
                        {
                            "id": "mb-inbox", "name": "Inbox", "role": "inbox",
                            "parentId": null, "sortOrder": 1,
                            "totalEmails": 1, "unreadEmails": 0
                        },
                        {
                            "id": "mb-archive", "name": "Archive", "role": "archive",
                            "parentId": null, "sortOrder": 2,
                            "totalEmails": 0, "unreadEmails": 0
                        },
                        {
                            "id": "mb-trash", "name": "Trash", "role": "trash",
                            "parentId": null, "sortOrder": 3,
                            "totalEmails": 2, "unreadEmails": 0
                        }
                    ]
                });

                wiremock::ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "methodResponses": [[name, result, "0"]] }))
            }
            other => panic!("unexpected JMAP call {other}"),
        }
    }
}

#[gpui_kit::test]
async fn a_push_queued_during_reconcile_keeps_its_stale_mark(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    cx.executor().allow_parking();

    let mailbox = Arc::new(Mutex::new("mb-inbox".to_string()));
    let get_count = Arc::new(AtomicUsize::new(0));
    let first_get_seen = Arc::new(AtomicBool::new(false));
    let (server, client) = runtime().block_on(async {
        let server = MockServer::start().await;
        let session = include_str!("../../../posto-core/tests/fixtures/session.json")
            .replace("{{base}}", &server.uri());

        Mock::given(method("GET"))
            .and(path("/session"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(session)
                    .insert_header("content-type", "application/json"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api"))
            .respond_with(DelayedReconcile {
                mailbox: mailbox.clone(),
                get_count: get_count.clone(),
                first_get_seen: first_get_seen.clone(),
            })
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });

    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.clients.insert("default".into(), Arc::new(client));

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| s.reload_mailboxes(cx));

    // Push 1: archive fx-07.
    let first = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Archive,
            cx,
        )
    });
    first.await.unwrap();

    // Wait until push 1's reconcile Email/get has reached the server and is waiting on its delay.
    drive(cx, window, &state, |_| {
        first_get_seen.load(Ordering::SeqCst)
    });

    // Push 2: optimistically delete fx-07 while the first reconcile is in flight.
    let second = in_app(cx, &state, |s, cx| {
        s.act_on_emails(
            &[MsgRef::new("default", "fx-07")],
            actions::Action::Delete,
            cx,
        )
    });
    second.await.unwrap();

    assert_eq!(
        store
            .email("default", "fx-07")
            .unwrap()
            .unwrap()
            .mailbox_ids,
        ["mb-trash"]
    );
    assert_eq!(store.stale_ids("default").unwrap(), ["fx-07"]);

    // Wait for both pushes and the second reconcile to settle.
    drive(cx, window, &state, idle);

    assert_eq!(
        store
            .email("default", "fx-07")
            .unwrap()
            .unwrap()
            .mailbox_ids,
        ["mb-trash"]
    );
    assert!(store.stale_ids("default").unwrap().is_empty());

    // First reconcile saw fx-07 queued for push 2 after Email/get returned, so it
    // skipped Mailbox/get and left the stale mark for push 2's reconcile to clear.
    assert_eq!(
        api_methods(&server),
        [
            "Email/set",
            "Email/get",
            "Email/set",
            "Email/get",
            "Mailbox/get"
        ]
    );
}

#[gpui_kit::test]
fn confirmed_permanent_delete_does_not_reenter_state(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let mut ui = backend_with(Config::default());

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    posto_core::fixtures::seed(&store).unwrap();
    in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "mb-trash".into(),
        });
        s.reload_list(cx).detach();

        let key = "default/fx-14".to_string();

        s.selection = Selection {
            anchor: Some(key.clone()),
            focus: Some(key.clone()),
            ids: vec![key],
        };
        s.dispatch(Action::DeleteConfirmed, false, cx);
    });

    drive(cx, window, &state, |s| !s.busy && idle(s));

    assert!(store.email("default", "fx-14").unwrap().is_none());
    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.emails.is_empty());
        assert_eq!(s.status, "Permanently deleted 1");
    });
}

#[gpui_kit::test]
fn prefetch_caches_next_body_and_guards_stale_commit(cx: &mut TestAppContext) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    cx.executor().allow_parking();

    let fetched_ids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let fetched_for_srv = Arc::clone(&fetched_ids);
    let (base_url, server_handle) = runtime().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let base_for_srv = base_url.clone();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let base_for_conn = base_for_srv.clone();
                let fetched = Arc::clone(&fetched_for_srv);

                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let (is_session, content_len) = {
                        let head = String::from_utf8_lossy(&buf[..header_end]);
                        let first_line = head.lines().next().unwrap_or_default();
                        let content_len: usize = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);

                        (first_line.starts_with("GET /session"), content_len)
                    };

                    while buf.len() < header_end + content_len {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }

                    let body_json = if is_session {
                        include_str!("../../../posto-core/tests/fixtures/session.json")
                            .replace("{{base}}", &base_for_conn)
                    } else {
                        let req_json: serde_json::Value =
                            serde_json::from_slice(&buf[header_end..header_end + content_len])
                                .unwrap();
                        let call = &req_json["methodCalls"][0];
                        let name = call[0].as_str().unwrap();
                        assert_eq!(name, "Email/get", "unexpected JMAP call {name}");
                        let id = call[1]["ids"][0].as_str().unwrap().to_string();

                        fetched.lock().unwrap().push(id.clone());

                        serde_json::json!({
                            "methodResponses": [[
                                "Email/get",
                                {
                                    "list": [{
                                        "id": id,
                                        "textBody": [{ "partId": "p1", "type": "text/plain" }],
                                        "htmlBody": [],
                                        "bodyValues": {
                                            "p1": { "value": format!("Prefetched body for {id}") }
                                        },
                                        "attachments": []
                                    }]
                                },
                                "0"
                            ]]
                        })
                        .to_string()
                    };

                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_json}",
                        body_json.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        (base_url, handle)
    });

    let client = runtime().block_on(async {
        Connection::connect_jmap(&format!("{base_url}/session"), "tok")
            .await
            .unwrap()
    });

    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.ui_test = false;
    ui.clients.insert("default".into(), Arc::new(client));

    ui.store
        .upsert_mailboxes(&[Mailbox {
            account_id: "default".into(),
            id: "mb-inbox".into(),
            name: "Inbox".into(),
            role: Some("inbox".into()),
            parent_id: None,
            sort_order: 0,
            total: 3,
            unread: 0,
        }])
        .unwrap();

    let make_email = |id: &str, ts: &str| EmailSummary {
        account_id: "default".into(),
        id: id.into(),
        thread_id: format!("t-{id}"),
        received_at: ts.into(),
        from: vec![Address {
            name: Some("Alice".into()),
            email: "alice@example.com".into(),
        }],
        to: vec![],
        cc: vec![],
        subject: format!("Subject {id}"),
        preview: String::new(),
        size: 100,
        has_attachment: false,
        mailbox_ids: vec!["mb-inbox".into()],
        keywords: vec!["$seen".into()],
    };
    let make_body = |id: &str, text: &str| EmailBody {
        email_id: id.into(),
        html: None,
        text: Some(text.into()),
        attachments: vec![],
        in_reply_to: vec![],
        references: vec![],
        message_id: vec![],
        reply_to: vec![],
        unsubscribe: None,
    };

    ui.store
        .upsert_emails(&[
            make_email("e1", "2026-10-12T12:00:00Z"),
            make_email("e2", "2026-10-12T11:00:00Z"),
            make_email("e3", "2026-10-12T10:00:00Z"),
        ])
        .unwrap();
    ui.store
        .put_body("default", &make_body("e1", "Cached body for e1"))
        .unwrap();

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    assert!(store.body("default", "e2").unwrap().is_none());

    // Part A: Focusing e1 (cached body) triggers live read-only prefetch of e2.
    in_app(cx, &state, |s, cx| {
        s.click_email("default/e1", Click::Plain, cx);
    });

    drive(cx, window, &state, |s| {
        s.prefetch_task.is_none() && store.body("default", "e2").unwrap().is_some()
    });

    let prefetched = store.body("default", "e2").unwrap().expect("e2 cached");

    assert_eq!(prefetched.text.as_deref(), Some("Prefetched body for e2"));
    assert_eq!(fetched_ids.lock().unwrap().as_slice(), ["e2"]);
    cx.read(|cx| {
        let s = state.read(cx);

        assert!(s.body_error.is_none(), "{:?}", s.body_error);
        assert!(s.status.is_empty(), "{:?}", s.status);
    });

    // Part B: Direct non-masked single-update guard checks on `commit_prefetch`.
    // Seed uncached rows b1, b2, b3, b4 so each of the 6 guards is exercised in
    // isolation without cancellation masking.
    let b1 = make_email("b1", "2026-10-12T12:00:00Z");
    let b2 = make_email("b2", "2026-10-12T11:00:00Z");
    let b3 = make_email("b3", "2026-10-12T10:00:00Z");
    let b4 = make_email("b4", "2026-10-12T09:00:00Z");

    store
        .upsert_emails(&[b1.clone(), b2.clone(), b3.clone(), b4])
        .unwrap();

    in_app(cx, &state, |s, _| {
        let inbox = Some(Folder::Mailbox {
            account_id: "default".into(),
            id: "mb-inbox".into(),
        });

        s.selected_mailbox = inbox.clone();
        s.emails = vec![b1, b2, b3];
        s.selection = Selection {
            anchor: Some("default/b2".into()),
            focus: Some("default/b2".into()),
            ids: vec!["default/b2".into()],
        };
        s.prefetch_gen = 42;
        s.prefetch_task = Some(gpui_kit::Task::ready(()));

        let rev = s.backend.conn_rev;
        let gen_cur = s.prefetch_gen;
        let list_gen = s.list_gen;
        let r_b1 = MsgRef::new("default", "b1");
        let r_b2 = MsgRef::new("default", "b2");
        let r_b3 = MsgRef::new("default", "b3");
        let r_b4 = MsgRef::new("default", "b4");

        // 1. Stale conn_rev
        s.commit_prefetch(
            rev + 1,
            gen_cur,
            &inbox,
            list_gen,
            &r_b2,
            &r_b3,
            Ok(Ok(Some(make_body("b3", "stale rev")))),
        );
        assert!(store.body("default", "b3").unwrap().is_none());

        // 2. Stale prefetch_gen must NOT write AND must NOT clear a newer prefetch_task.
        s.prefetch_task = Some(gpui_kit::Task::ready(()));
        s.commit_prefetch(
            rev,
            gen_cur - 1,
            &inbox,
            list_gen,
            &r_b2,
            &r_b3,
            Ok(Ok(Some(make_body("b3", "stale gen")))),
        );
        assert!(store.body("default", "b3").unwrap().is_none());
        assert!(
            s.prefetch_task.is_some(),
            "stale prefetch_gen must not clear a newer prefetch_task"
        );

        // 3. Changed selected_mailbox
        s.commit_prefetch(
            rev,
            gen_cur,
            &Some(Folder::Unsure),
            list_gen,
            &r_b2,
            &r_b3,
            Ok(Ok(Some(make_body("b3", "stale folder")))),
        );
        assert!(store.body("default", "b3").unwrap().is_none());

        // 4. Changed list_gen
        s.commit_prefetch(
            rev,
            gen_cur,
            &inbox,
            list_gen + 1,
            &r_b2,
            &r_b3,
            Ok(Ok(Some(make_body("b3", "stale list_gen")))),
        );
        assert!(store.body("default", "b3").unwrap().is_none());

        // 5. Changed focus (focused = b1, next = b2 matches next_prefetch_target(&emails, Some(b1)),
        //    so ONLY the focus guard rejects this write).
        s.commit_prefetch(
            rev,
            gen_cur,
            &inbox,
            list_gen,
            &r_b1,
            &r_b2,
            Ok(Ok(Some(make_body("b2", "stale focus")))),
        );
        assert!(store.body("default", "b2").unwrap().is_none());

        // 6. Changed next row (focus == b2 matches, but next = b4 != b3, so ONLY the next-row
        //    guard rejects this write).
        s.commit_prefetch(
            rev,
            gen_cur,
            &inbox,
            list_gen,
            &r_b2,
            &r_b4,
            Ok(Ok(Some(make_body("b4", "stale next")))),
        );
        assert!(store.body("default", "b4").unwrap().is_none());

        // Error completion with matching guards logs silently (no toast, no body_error) and clears task.
        s.prefetch_task = Some(gpui_kit::Task::ready(()));
        s.commit_prefetch(
            rev,
            gen_cur,
            &inbox,
            list_gen,
            &r_b2,
            &r_b3,
            Ok(Err(Error::Other("network down".into()))),
        );
        assert!(s.prefetch_task.is_none());
        assert!(store.body("default", "b3").unwrap().is_none());
        assert!(s.body_error.is_none());
        assert!(s.status.is_empty());
    });

    server_handle.abort();
}

#[gpui_kit::test]
async fn sign_in_updates_cached_account_chip_without_list_reload(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.accounts[0].name.clear();
    cfg.accounts[0].email.clear();
    cfg.add_account(Account::new("work", "w@x.io")).unwrap();
    cfg.accounts[1].name = "Work".into();
    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    store
        .upsert_mailboxes(&[
            named_box("default", "mb-inbox", "Inbox", Some("inbox"), None),
            named_box("work", "mb-inbox", "Inbox", Some("inbox"), None),
        ])
        .unwrap();
    store
        .upsert_emails(&[
            labelled_in("default", "e1", &["mb-inbox"]),
            labelled_in("work", "e2", &["mb-inbox"]),
        ])
        .unwrap();

    let reload = in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.selected_mailbox = Some(Folder::Merged {
            key: "role:inbox".into(),
        });
        s.reload_list(cx)
    });
    reload.await;

    let before = texts_in(cx, window, (ElementId::from("row"), "default/e1"));

    assert!(
        before.iter().any(|t| t == "default"),
        "expected slug chip before sign-in, got {before:?}"
    );
    assert!(
        !before.iter().any(|t| t == "signed-in@example.com"),
        "unexpected signed-in email before sign-in: {before:?}"
    );

    let list_gen_before = cx.read(|cx| state.read(cx).list_gen);
    let draft = cx.update(|cx| {
        let cfg = state.read(cx).backend.cfg.clone();

        cx.new(|_| crate::views::settings::SettingsDraft::new(cfg))
    });

    cx.update(|cx| {
        crate::views::settings::general::finish_sign_in(
            &state,
            &draft,
            "default",
            "signed-in@example.com",
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).list_gen),
        list_gen_before,
        "test must exercise sign-in without triggering a list reload"
    );

    let after = texts_in(cx, window, (ElementId::from("row"), "default/e1"));

    assert!(
        after.iter().any(|t| t == "signed-in@example.com"),
        "expected signed-in email chip after finish_sign_in, got {after:?}"
    );
    assert!(
        !after.iter().any(|t| t == "default"),
        "stale slug chip remained after finish_sign_in: {after:?}"
    );
}
