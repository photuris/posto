//! Shell layout, keybinding context, focus net, and theme UI tests.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{ActiveTheme as _, try_parse_color};
use gpui_kit::test::{TestEventExt as _, TestInput, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, ElementInputHandler, Entity, Focusable as _,
    MouseButton, Point, SharedString, TestAppContext, px, size,
};
use posto_core::config::{Account, Config};
use posto_core::provider::Connection;
use posto_core::shortcuts::Action;
use posto_core::store::{Address, Classified, EmailSummary, Mailbox};
use posto_core::theme::Theme;

use crate::app::{Accept, AppState, Confirm, ListFilter, PAGE, Shell};
use crate::selection::Click;
use crate::state::Folder;
use crate::ui_tests::{
    WAIT, backend_with, drive, in_app, runtime, setup, setup_with_theme_path, texts_in, value_of,
};

/// Builds a seeded UI-test backend and opens the shell window on its inbox.
fn seeded_shell(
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

#[gpui_kit::test]
fn keys_reach_the_app_only_outside_text_fields(cx: &mut TestAppContext) {
    let (window, state, order) = seeded_shell(Config::default(), cx);

    cx.update_window(window, |_, window, cx| {
        assert_eq!(window.find("app").focused(), Some(true));
        window.press("j", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(order[0].clone())
    );

    cx.update_window(window, |_, window, cx| {
        window.press("j", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(order[1].clone())
    );

    cx.update_window(window, |_, window, cx| {
        let avatar = (
            ElementId::from("row-avatar"),
            SharedString::from(order[1].clone()),
        );
        let ring_visible = |window: &gpui_kit::Window| {
            let bounds = window
                .find(avatar.clone())
                .bounds()
                .scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.bounds == bounds && quad.border_widths.top.0 > 0.0)
        };
        window.render_frame(cx);
        assert!(ring_visible(window), "keyboard focus needs a visible cue");
        window.click("search", cx);
        assert_eq!(window.find("search").focused(), Some(true));
        window.press("j", cx);
        window.render_frame(cx);
        assert!(!ring_visible(window), "search owns keyboard focus");
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(value_of(cx, window, "search"), "j");
    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(order[1].clone())
    );
}

#[gpui_kit::test]
fn escape_in_a_text_field_reaches_the_app(cx: &mut TestAppContext) {
    let (window, state, order) = seeded_shell(Config::default(), cx);

    in_app(cx, &state, |s, cx| {
        s.click_email(&order[0], Click::Plain, cx);
        s.click_email(&order[1], Click::Toggle, cx);
    });
    assert_eq!(cx.read(|cx| state.read(cx).selection.len()), 2);

    cx.update_window(window, |_, window, cx| {
        window.click("search", cx);
        window.input("ab", cx);
        assert_eq!(window.find("search").focused(), Some(true));
    })
    .unwrap();
    assert_eq!(value_of(cx, window, "search"), "ab");

    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.read(|cx| state.read(cx).selection.len()), 2);
    assert_eq!(value_of(cx, window, "search"), "ab");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("app").focused(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn focus_returns_to_the_shell_when_a_focused_view_goes_away(cx: &mut TestAppContext) {
    let (window, state, order) = seeded_shell(Config::default(), cx);

    cx.update_window(window, |_, window, cx| {
        window.click("search", cx);
        assert_eq!(window.find("search").focused(), Some(true));
    })
    .unwrap();

    in_app(cx, &state, |s, cx| s.toggle_sidebar(cx));
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("app").focused(), Some(true));
        window.press("j", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(order[0].clone())
    );
}

#[gpui_kit::test]
fn a_theme_change_reaches_the_kit_theme(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let dir = tempfile::tempdir().unwrap();
    let theme_dir = dir.path().join("theme");
    let path = theme_dir.join("colors.toml");

    std::fs::create_dir_all(&theme_dir).unwrap();
    std::fs::write(
        &path,
        "mode = \"dark\"\nbackground = \"#102030\"\nforeground = \"#e0e0e0\"\n",
    )
    .unwrap();

    let first_bg = try_parse_color("#102030").unwrap();
    let second_bg = try_parse_color("#304050").unwrap();
    let (window, _state) =
        setup_with_theme_path(backend_with(Config::default()), Some(path.clone()), cx);

    assert_eq!(cx.read(|cx| cx.theme().background), first_bg);

    std::fs::write(
        &path,
        "mode = \"dark\"\nbackground = \"#304050\"\nforeground = \"#e0e0e0\"\n",
    )
    .unwrap();

    let deadline = Instant::now() + WAIT;

    loop {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        if cx.read(|cx| cx.theme().background) == second_bg {
            break;
        }

        if Instant::now() >= deadline {
            break;
        }

        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(cx.read(|cx| cx.theme().background), second_bg);

    // Without a theme file, `set_theme` updates the kit theme directly.
    let (_window2, state2) = setup(backend_with(Config::default()), cx);
    let make_theme = |bg: &str| Theme {
        mode: "dark".to_string(),
        colors: BTreeMap::from([
            ("background".to_string(), bg.to_string()),
            ("foreground".to_string(), "#e0e0e0".to_string()),
        ]),
    };

    in_app(cx, &state2, |s, cx| s.set_theme(make_theme("#102030"), cx));
    assert_eq!(cx.read(|cx| cx.theme().background), first_bg);

    in_app(cx, &state2, |s, cx| s.set_theme(make_theme("#304050"), cx));
    assert_eq!(cx.read(|cx| cx.theme().background), second_bg);
}

#[gpui_kit::test]
fn a_remapped_chord_reaches_dispatch(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.shortcuts.insert("archive".into(), "x".into());

    let (window, state, order) = seeded_shell(cfg, cx);
    let first = order[0].clone();

    cx.update_window(window, |_, window, cx| {
        window.press("j", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).selection.focus.clone()),
        Some(first.clone())
    );

    // The old default `e` is no longer bound to archive.
    cx.update_window(window, |_, window, cx| {
        window.press("e", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(cx.read(|cx| state.read(cx).list_order().contains(&first)));

    // The remapped `x` archives the focused row out of the inbox list.
    cx.update_window(window, |_, window, cx| {
        window.press("x", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!cx.read(|cx| state.read(cx).list_order().contains(&first)));
}

#[gpui_kit::test]
fn each_divider_resizes_only_its_pane(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded_shell(Config::default(), cx);
    let saved: Rc<RefCell<Vec<Config>>> = Rc::new(RefCell::new(Vec::new()));

    in_app(cx, &state, |s, _| {
        let saved = Rc::clone(&saved);

        s.config_writer = Some(Rc::new(move |cfg| {
            saved.borrow_mut().push(cfg.clone());
            Ok(())
        }));
    });

    let drag_handle = |cx: &mut TestAppContext, ix: usize, dx: f32| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let mut handles: Vec<_> = window
                .find_all(("resizable-handle", 0usize))
                .into_iter()
                .map(|h| h.bounds())
                .collect();

            handles.sort_by(|a, b| a.origin.x.as_f32().total_cmp(&b.origin.x.as_f32()));
            assert_eq!(handles.len(), 2, "expected sidebar and list resize handles");

            let center = handles[ix].center();
            let target = Point::new(center.x + px(dx), center.y);

            window.drag(center, target, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    let pane_widths = |cx: &mut TestAppContext| -> (u32, u32) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let sidebar = window.find("sidebar").bounds().size.width.as_f32().round() as u32;
            let list = window
                .find("message-list")
                .bounds()
                .size
                .width
                .as_f32()
                .round() as u32;

            (sidebar, list)
        })
        .unwrap()
    };

    assert_eq!(cx.read(|cx| state.read(cx).sidebar_width), 184);
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 396);
    assert_eq!(pane_widths(cx), (184, 396));

    // Drag the sidebar divider right by 50 px: only sidebar_width changes and saves.
    drag_handle(cx, 0, 50.0);

    let after_sidebar_right = cx.read(|cx| state.read(cx).sidebar_width);

    assert!(
        (232..=236).contains(&after_sidebar_right),
        "sidebar_width after +50 px drag: {after_sidebar_right}"
    );
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 396);
    assert_eq!(pane_widths(cx), (after_sidebar_right, 396));
    assert_eq!(saved.borrow().len(), 1);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_right
    );
    assert_eq!(saved.borrow().last().unwrap().ui.list_width, 396);

    // Drag the sidebar divider left by 30 px: only sidebar_width changes and saves.
    drag_handle(cx, 0, -30.0);

    let after_sidebar_left = cx.read(|cx| state.read(cx).sidebar_width);

    assert!(
        (202..=206).contains(&after_sidebar_left),
        "sidebar_width after -30 px drag: {after_sidebar_left}"
    );
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 396);
    assert_eq!(pane_widths(cx), (after_sidebar_left, 396));
    assert_eq!(saved.borrow().len(), 2);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_left
    );
    assert_eq!(saved.borrow().last().unwrap().ui.list_width, 396);

    // Drag the message-list divider right by 50 px: only list_width changes and saves.
    drag_handle(cx, 1, 50.0);

    let after_list_right = cx.read(|cx| state.read(cx).list_width);

    assert!(
        (444..=448).contains(&after_list_right),
        "list_width after +50 px drag: {after_list_right}"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).sidebar_width),
        after_sidebar_left
    );
    assert_eq!(pane_widths(cx), (after_sidebar_left, after_list_right));
    assert_eq!(saved.borrow().len(), 3);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_left
    );
    assert_eq!(
        saved.borrow().last().unwrap().ui.list_width,
        after_list_right
    );

    // Drag the message-list divider left by 30 px: only list_width changes and saves.
    drag_handle(cx, 1, -30.0);

    let after_list_left = cx.read(|cx| state.read(cx).list_width);

    assert!(
        (414..=418).contains(&after_list_left),
        "list_width after -30 px drag: {after_list_left}"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).sidebar_width),
        after_sidebar_left
    );
    assert_eq!(pane_widths(cx), (after_sidebar_left, after_list_left));
    assert_eq!(saved.borrow().len(), 4);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_left
    );
    assert_eq!(
        saved.borrow().last().unwrap().ui.list_width,
        after_list_left
    );
}

#[gpui_kit::test]
fn virtual_list_renders_only_visible_window_for_large_folder(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.ui_test = true;

    let long_labels = [
        ("lb-0", "Very Long Label Alpha Quarterly Reports"),
        ("lb-1", "Very Long Label Beta Engineering Reviews"),
        ("lb-2", "Very Long Label Gamma Customer Feedback"),
        ("lb-3", "Very Long Label Delta Billing Statements"),
        ("lb-4", "Very Long Label Epsilon Security Notices"),
    ];
    let mut mailboxes = vec![Mailbox {
        account_id: "default".into(),
        id: "inbox".into(),
        name: "Inbox".into(),
        role: Some("inbox".into()),
        parent_id: None,
        sort_order: 0,
        total: 250,
        unread: 125,
    }];

    for (ix, (id, name)) in long_labels.iter().enumerate() {
        mailboxes.push(Mailbox {
            account_id: "default".into(),
            id: (*id).into(),
            name: (*name).into(),
            role: None,
            parent_id: None,
            sort_order: (ix + 1) as i64,
            total: 0,
            unread: 0,
        });
    }

    ui.store.upsert_mailboxes(&mailboxes).unwrap();

    let emails: Vec<EmailSummary> = (0..250)
        .map(|i| {
            let received_at = chrono::DateTime::from_timestamp(1_760_000_000 - i * 60, 0)
                .unwrap()
                .to_rfc3339();
            let (mailbox_ids, preview) = match i % 3 {
                0 => (vec!["inbox".into()], String::new()),
                1 => (
                    vec!["inbox".into(), "lb-0".into()],
                    "Single-line preview snippet for a regular message.".into(),
                ),
                _ => (
                    vec![
                        "inbox".into(),
                        "lb-0".into(),
                        "lb-1".into(),
                        "lb-2".into(),
                        "lb-3".into(),
                        "lb-4".into(),
                    ],
                    "Multi-line preview text that is deliberately long enough to wrap across several lines inside the list pane at both wide and narrow window widths without overflowing its row container.".into(),
                ),
            };

            EmailSummary {
                account_id: "default".into(),
                id: format!("e-{i}"),
                thread_id: format!("t-{i}"),
                received_at,
                from: vec![Address {
                    name: Some(format!("Sender {i}")),
                    email: format!("sender{i}@example.com"),
                }],
                to: vec![],
                cc: vec![],
                subject: format!("Message number {i} with a descriptive subject line"),
                preview,
                size: 1024,
                has_attachment: i % 5 == 0,
                mailbox_ids,
                keywords: if i % 2 == 0 {
                    vec![]
                } else {
                    vec!["$seen".into()]
                },
            }
        })
        .collect();

    ui.store.upsert_emails(&emails).unwrap();

    let (window, state) = setup(ui, cx);
    let message_list = cx
        .update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
                .read(cx)
                .message_list()
        })
        .unwrap();

    // 1. First page has 200 rows and `has_more` is true.
    cx.read(|cx| {
        let s = state.read(cx);

        assert_eq!(s.emails.len(), PAGE as usize);
        assert!(s.has_more);
    });

    let is_row_el = |el: &gpui_kit::test::ElementSnapshot| {
        matches!(
            el.path().last(),
            Some(ElementId::NamedChild(parent, _)) if **parent == ElementId::from("row")
        )
    };
    let row_id =
        |key: &str| ElementId::from((ElementId::from("row"), SharedString::from(key.to_string())));

    // Reset build count and render one frame at 1400×900.
    cx.update(|cx| message_list.read(cx).reset_row_build_count());

    let (registered_rows, has_row_150_before, wide_bounds) = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let elements = window.elements();
            let rows: Vec<_> = elements.into_iter().filter(is_row_el).collect();
            let target_150 = row_id("default/e-150");
            let has_150 = rows.iter().any(|el| el.path().last() == Some(&target_150));
            let bounds: Vec<_> = rows.iter().map(|el| el.bounds()).collect();

            (rows.len(), has_150, bounds)
        })
        .unwrap();
    let built_rows = cx.read(|cx| message_list.read(cx).row_build_count());

    // 2. Only visible window is built and registered (< 40 out of 200).
    assert!(
        registered_rows > 0 && registered_rows < 40,
        "expected visible subset of rows in window.elements(), got {registered_rows}"
    );
    assert!(
        built_rows > 0 && built_rows < 40,
        "expected visible subset of rows built per frame, got {built_rows}"
    );

    // 3. Row 150 is absent before scrolling, then present after scroll_to_row.
    assert!(
        !has_row_150_before,
        "row 150 must not be mounted before scrolling"
    );

    // 4a. Adjacent rendered rows must not overlap vertically at wide (1400px) width.
    assert!(wide_bounds.len() >= 2, "expected at least 2 rendered rows");
    for pair in wide_bounds.windows(2) {
        assert!(
            pair[0].bottom() <= pair[1].top(),
            "wide rows overlapped: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }

    // 4b. Resize to narrow (760px) width and verify non-overlapping vertical bounds.
    cx.simulate_window_resize(window, size(px(760.0), px(900.0)));
    cx.run_until_parked();
    let narrow_bounds = cx
        .update_window(window, |_, window, cx| {
            assert_eq!(window.viewport_size().width, px(760.0));
            window.render_frame(cx);

            window
                .elements()
                .into_iter()
                .filter(is_row_el)
                .map(|el| el.bounds())
                .collect::<Vec<_>>()
        })
        .unwrap();

    assert!(narrow_bounds.len() >= 2, "expected at least 2 narrow rows");
    for pair in narrow_bounds.windows(2) {
        assert!(
            pair[0].bottom() <= pair[1].top(),
            "narrow rows overlapped: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }

    // Scroll to row 150 and verify it is mounted.
    in_app(cx, &state, |s, cx| s.scroll_to_row("default/e-150", cx));
    cx.run_until_parked();

    let has_row_150_after = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let target_150 = row_id("default/e-150");

            window
                .elements()
                .into_iter()
                .any(|el| el.path().last() == Some(&target_150))
        })
        .unwrap();

    assert!(
        has_row_150_after,
        "row 150 must be present after scroll_to_row"
    );

    // 5. Scrolling to the end makes "load-more" reachable.
    cx.update(|cx| message_list.read(cx).scroll_handle().scroll_to_bottom());
    cx.run_until_parked();

    let load_more_present = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("load-more").is_some()
        })
        .unwrap();

    assert!(
        load_more_present,
        "load-more button must be reachable after scrolling to bottom"
    );
}

#[gpui_kit::test]
fn unread_filter_past_first_page_focused_search_and_sync_indicator(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    cx.executor().allow_parking();

    // ── Part A: Unread filter applies BEFORE LIMIT in Inbox, Search, 2-account Unsure, and Triage ──
    let mut cfg = Config::default();
    cfg.sync.refresh_minutes = 0;
    cfg.accounts[0].name = "Home".into();
    cfg.add_account(Account::new("work", "w@x.io")).unwrap();
    cfg.accounts[1].name = "Work".into();

    let mut ui = backend_with(cfg);
    ui.ui_test = true;

    ui.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "default".into(),
                id: "in-a".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 206,
                unread: 1,
            },
            Mailbox {
                account_id: "default".into(),
                id: "arch-a".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 309,
                unread: 1,
            },
            Mailbox {
                account_id: "work".into(),
                id: "in-b".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 206,
                unread: 1,
            },
            Mailbox {
                account_id: "work".into(),
                id: "arch-b".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 103,
                unread: 1,
            },
        ])
        .unwrap();

    let ts = |secs: i64| {
        chrono::DateTime::from_timestamp(secs, 0)
            .unwrap()
            .to_rfc3339()
    };
    let make_email = |account: &str,
                      id: &str,
                      received_at: String,
                      subject: &str,
                      mailbox: &str,
                      keywords: &[&str]| EmailSummary {
        account_id: account.into(),
        id: id.into(),
        thread_id: format!("t-{account}-{id}"),
        received_at,
        from: vec![Address {
            name: Some("Sender".into()),
            email: "sender@example.com".into(),
        }],
        to: vec![],
        cc: vec![],
        subject: subject.into(),
        preview: String::new(),
        size: 64,
        has_attachment: false,
        mailbox_ids: vec![mailbox.into()],
        keywords: keywords.iter().map(|k| (*k).to_string()).collect(),
    };

    let mut emails = Vec::new();
    let mut unsure_rows = Vec::new();

    // 1. Inbox (newest-first): 205 read emails NEWER than 1 unread email.
    for i in 0..205i64 {
        emails.push(make_email(
            "default",
            &format!("in-read-{i:03}"),
            ts(1_760_100_000 - i * 60),
            &format!("Inbox read {i}"),
            "in-a",
            &["$seen"],
        ));
    }
    emails.push(make_email(
        "default",
        "in-unread",
        ts(1_760_000_000),
        "Inbox hidden unread",
        "in-a",
        &[],
    ));

    // 2. Search ("needle", newest-first): 205 read emails NEWER than 1 unread email.
    for i in 0..205i64 {
        emails.push(make_email(
            "default",
            &format!("sr-read-{i:03}"),
            ts(1_760_200_000 - i * 60),
            &format!("needle read {i}"),
            "arch-a",
            &["$seen"],
        ));
    }
    emails.push(make_email(
        "default",
        "sr-unread",
        ts(1_760_000_100),
        "needle hidden unread",
        "arch-a",
        &[],
    ));

    // 3. 2-account Unsure (newest-first): 205 read unsure emails across 2 accounts NEWER than 1 unread.
    for i in 0..205i64 {
        let (acc, mb) = if i % 2 == 0 {
            ("default", "arch-a")
        } else {
            ("work", "arch-b")
        };
        let id = format!("un-read-{i:03}");
        emails.push(make_email(
            acc,
            &id,
            ts(1_760_300_000 - i * 60),
            &format!("Unsure read {i}"),
            mb,
            &["$seen"],
        ));
        unsure_rows.push(Classified {
            account_id: acc.into(),
            email_id: id,
            tray: "receipts".into(),
            probs: BTreeMap::from([("receipts".into(), 0.51), ("promotional".into(), 0.49)]),
            urgency: 1,
            personal: 0.1,
            action: 0.0,
            unsure: true,
            model: "jev-latest".into(),
            input_tokens: 50,
            classified_at: ts(1_760_300_000),
            corrected_tray: None,
            applied: false,
            apply_error: None,
        });
    }
    emails.push(make_email(
        "work",
        "un-unread",
        ts(1_760_000_200),
        "Unsure hidden unread",
        "arch-b",
        &[],
    ));
    unsure_rows.push(Classified {
        account_id: "work".into(),
        email_id: "un-unread".into(),
        tray: "receipts".into(),
        probs: BTreeMap::from([("receipts".into(), 0.51), ("promotional".into(), 0.49)]),
        urgency: 1,
        personal: 0.1,
        action: 0.0,
        unsure: true,
        model: "jev-latest".into(),
        input_tokens: 50,
        classified_at: ts(1_760_000_200),
        corrected_tray: None,
        applied: false,
        apply_error: None,
    });

    // 4. Triage (oldest-first!): 205 read flagged inbox emails OLDER than 1 unread flagged inbox email.
    for i in 0..205i64 {
        emails.push(make_email(
            "work",
            &format!("tr-read-{i:03}"),
            ts(1_740_000_000 + i * 60),
            &format!("Triage read {i}"),
            "in-b",
            &["$seen", "$flagged"],
        ));
    }
    emails.push(make_email(
        "work",
        "tr-unread",
        ts(1_750_000_000),
        "Triage hidden unread",
        "in-b",
        &["$flagged"],
    ));

    ui.store.upsert_emails(&emails).unwrap();
    for row in &unsure_rows {
        ui.store.put_classification(row).unwrap();
    }

    let (window, state) = setup(ui, cx);

    let click_filter = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let center = window.find(id).bounds().center();
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let listed_ids = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            state
                .read(cx)
                .emails
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        })
    };

    // Inbox (single mailbox, newest-first)
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "in-a".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let before = listed_ids(cx);
    assert_eq!(before.len(), PAGE as usize);
    assert!(
        !before.contains(&"in-unread".to_string()),
        "unfiltered Inbox first page must omit older unread email"
    );
    click_filter(cx, "filter-unread");
    assert_eq!(cx.read(|cx| state.read(cx).list_filter), ListFilter::Unread);
    assert_eq!(listed_ids(cx), vec!["in-unread".to_string()]);
    click_filter(cx, "filter-all");
    assert_eq!(cx.read(|cx| state.read(cx).list_filter), ListFilter::All);
    assert_eq!(listed_ids(cx).len(), PAGE as usize);

    // Search ("needle", newest-first)
    in_app(cx, &state, |s, cx| {
        s.search_query = "needle".into();
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    let before = listed_ids(cx);
    assert_eq!(before.len(), PAGE as usize);
    assert!(
        !before.contains(&"sr-unread".to_string()),
        "unfiltered Search first page must omit older unread email"
    );
    click_filter(cx, "filter-unread");
    assert_eq!(listed_ids(cx), vec!["sr-unread".to_string()]);
    click_filter(cx, "filter-all");
    assert_eq!(listed_ids(cx).len(), PAGE as usize);

    // 2-account Unsure (newest-first)
    in_app(cx, &state, |s, cx| {
        s.set_account_scope(None, cx);
        s.select_mailbox(Folder::Unsure, cx);
    });
    cx.run_until_parked();
    let before = listed_ids(cx);
    assert_eq!(before.len(), PAGE as usize);
    assert!(
        !before.contains(&"un-unread".to_string()),
        "unfiltered 2-account Unsure first page must omit older unread email"
    );
    click_filter(cx, "filter-unread");
    assert_eq!(listed_ids(cx), vec!["un-unread".to_string()]);
    click_filter(cx, "filter-all");
    assert_eq!(listed_ids(cx).len(), PAGE as usize);

    // Triage (oldest-first!)
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(Folder::Triage, cx);
    });
    cx.run_until_parked();
    let before = listed_ids(cx);
    assert_eq!(before.len(), PAGE as usize);
    assert!(
        !before.contains(&"tr-unread".to_string()),
        "unfiltered Triage first page (oldest-first) must omit newer unread email"
    );
    click_filter(cx, "filter-unread");
    assert_eq!(listed_ids(cx), vec!["tr-unread".to_string()]);

    // Switching folder via select_mailbox resets list_filter back to All.
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "in-a".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state.read(cx).list_filter), ListFilter::All);

    // ── Part B: Focused search refresh + IME + single-update queued-input clear race ──
    let sidebar = cx
        .update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
                .read(cx)
                .sidebar()
                .expect("sidebar mounted")
        })
        .unwrap();
    let search_entity = cx.read(|cx| sidebar.read(cx).search_input());

    // Focus search input, type "draft" + marked IME text "日本", verify clear-search appears.
    let marked_before = cx
        .update_window(window, |_, window, cx| {
            window.activate_window();
            window.render_frame(cx);
            assert!(window.try_find("clear-search").is_none());
            window.click("search", cx);
            assert_eq!(window.find("search").focused(), Some(true));
            window.input("draft", cx);

            let bounds = window.find("search").bounds();
            let mut input = TestInput::new(
                ElementInputHandler::new(bounds, search_entity.clone()),
                window,
            );
            input.compose_text(None, "日本", Some(2..2), cx);
            let marked = input.marked_text_range(cx);
            window.render_frame(cx);
            assert!(
                window.try_find("clear-search").is_some(),
                "clear-search button must appear while search input is non-empty"
            );
            marked
        })
        .unwrap();
    cx.run_until_parked();
    assert!(marked_before.is_some(), "IME marked text range must exist");
    assert_eq!(
        cx.read(|cx| search_entity.read(cx).value().to_string()),
        "draft日本"
    );

    // External state mutation WITHOUT bumping search_replace_rev must NOT overwrite focused input or IME range.
    in_app(cx, &state, |s, cx| {
        s.search_query = "external".into();
        cx.notify();
    });
    cx.run_until_parked();

    let marked_after = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("search").focused(), Some(true));

            let bounds = window.find("search").bounds();
            let mut input = TestInput::new(
                ElementInputHandler::new(bounds, search_entity.clone()),
                window,
            );
            input.marked_text_range(cx)
        })
        .unwrap();
    assert_eq!(
        cx.read(|cx| search_entity.read(cx).value().to_string()),
        "draft日本",
        "external refresh must not overwrite focused search input"
    );
    assert_eq!(
        marked_after, marked_before,
        "external refresh must preserve IME marked text range while focused"
    );

    // Blurring the search field reconciles it to the external value.
    cx.update_window(window, |_, window, cx| {
        window.blur(cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| search_entity.read(cx).value().to_string()),
        "external",
        "blurring search input must reconcile to external search_query"
    );

    // Single-update queued-input clear race — Delivery Order 1: input updated, then clear_search in same update.
    cx.update_window(window, |_, window, cx| {
        search_entity.update(cx, |input, cx| input.set_value("stale-1", window, cx));
        state.update(cx, |s, cx| s.clear_search(cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(cx.read(|cx| search_entity.read(cx).value().to_string()), "");
    assert_eq!(cx.read(|cx| state.read(cx).search_query.clone()), "");

    // Single-update queued-input clear race — Delivery Order 2: clear_search first, then stale input in same update.
    cx.update_window(window, |_, window, cx| {
        state.update(cx, |s, cx| s.clear_search(cx));
        search_entity.update(cx, |input, cx| input.set_value("stale-2", window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(cx.read(|cx| search_entity.read(cx).value().to_string()), "");
    assert_eq!(cx.read(|cx| state.read(cx).search_query.clone()), "");

    // Clicking clear-search with a 250ms debounce timer in flight clears immediately and ignores stale timer.
    cx.update_window(window, |_, window, cx| {
        window.click("search", cx);
        window.input("invoice", cx);
        window.render_frame(cx);
        let center = window.find("clear-search").bounds().center();
        window.pointer_down(center, MouseButton::Left, cx);
        window.pointer_up(center, MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state.read(cx).search_query.clone()), "");
    assert_eq!(value_of(cx, window, "search"), "");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("clear-search").is_none());
    })
    .unwrap();

    // ── Part C: Isolated background sync indicator & notification isolation ──
    struct GatedEmptyJmap {
        requested: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl wiremock::Respond for GatedEmptyJmap {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            self.requested.store(true, Ordering::SeqCst);

            while !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }

            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let calls = body["methodCalls"].as_array().unwrap();
            let mut responses = Vec::new();

            for call in calls {
                let name = call[0].as_str().unwrap();
                let call_id = call[2].as_str().unwrap();
                let res = match name {
                    "Mailbox/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "m1",
                        "list": []
                    }),
                    "Identity/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "i1",
                        "list": []
                    }),
                    "Email/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "e1",
                        "list": [],
                        "notFound": []
                    }),
                    "Email/query" => serde_json::json!({
                        "accountId": "a",
                        "queryState": "q1",
                        "canCalculateChanges": false,
                        "position": 0,
                        "ids": []
                    }),
                    "Email/changes" => serde_json::json!({
                        "accountId": "a",
                        "oldState": "e1",
                        "newState": "e1",
                        "hasMoreChanges": false,
                        "created": [],
                        "updated": [],
                        "destroyed": []
                    }),
                    other => panic!("unexpected JMAP method in sync indicator test: {other}"),
                };

                responses.push(serde_json::json!([name, res, call_id]));
            }

            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "methodResponses": responses }))
        }
    }

    let requested = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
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
            .respond_with(GatedEmptyJmap {
                requested: Arc::clone(&requested),
                release: Arc::clone(&release),
            })
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });
    struct ReleaseOnDrop(Arc<AtomicBool>);

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let _keep_server_alive = server;
    let _release_on_drop = ReleaseOnDrop(Arc::clone(&release));

    let lock_dir = tempfile::tempdir().unwrap();
    let mut sync_cfg = Config::default();
    sync_cfg.sync.refresh_minutes = 0;
    sync_cfg.classify.enabled = false;

    let mut sync_backend = backend_with(sync_cfg);
    sync_backend.ui_test = false;
    sync_backend
        .clients
        .insert("default".into(), Arc::new(client));

    let (sync_window, sync_state) = setup(sync_backend, cx);
    in_app(cx, &sync_state, |s, _| {
        s.sync_lock_path = Some(lock_dir.path().join("sync.lock"));
    });

    let notified_syncing_true = Rc::new(Cell::new(0usize));
    let notified_syncing_false = Rc::new(Cell::new(0usize));
    let _obs = cx.update(|cx| {
        let n_true = Rc::clone(&notified_syncing_true);
        let n_false = Rc::clone(&notified_syncing_false);

        cx.observe(&sync_state, move |state, cx| {
            if state.read(cx).is_syncing() {
                n_true.set(n_true.get() + 1);
            } else {
                n_false.set(n_false.get() + 1);
            }
        })
    });

    // Trigger background sync (manual = false): never calls set_status for 0 new emails.
    in_app(cx, &sync_state, |s, cx| {
        s.run_sync(false, cx).detach();
    });

    // 1. Wait until server receives the JMAP request -> observer fired, status empty, sync-indicator visible.
    let deadline = Instant::now() + WAIT;
    while !requested.load(Ordering::SeqCst) && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        requested.load(Ordering::SeqCst),
        "background sync did not reach fake JMAP server within {WAIT:?}"
    );
    cx.run_until_parked();

    assert!(
        notified_syncing_true.get() > 0,
        "AppState observer must fire when syncing transitions to true"
    );
    assert!(cx.read(|cx| sync_state.read(cx).is_syncing()));
    assert!(
        cx.read(|cx| sync_state.read(cx).status.is_empty()),
        "background sync must not set status toast"
    );
    cx.update_window(sync_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sync-indicator").is_some(),
            "sync-indicator must render while syncing"
        );
    })
    .unwrap();
    assert_eq!(
        texts_in(cx, sync_window, "sync-indicator"),
        vec!["Syncing…"]
    );

    // 2. Release server response -> wait for sync completion -> observer fired on false, status empty, indicator gone.
    let false_before_release = notified_syncing_false.get();
    release.store(true, Ordering::SeqCst);
    drive(cx, sync_window, &sync_state, |s| !s.is_syncing());

    assert!(
        notified_syncing_false.get() > false_before_release,
        "AppState observer must fire when syncing returns to false"
    );
    assert!(
        cx.read(|cx| sync_state.read(cx).status.is_empty()),
        "background sync with 0 new emails must keep status empty"
    );
    cx.update_window(sync_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sync-indicator").is_none(),
            "sync-indicator must disappear after sync finishes"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn command_palette_opens_guards_stale_openings_and_preserves_target_focus(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded_shell(Config::default(), cx);
    let inbox = cx
        .read(|cx| state.read(cx).selected_mailbox.clone())
        .expect("seeded shell starts on Inbox");
    assert_ne!(inbox, Folder::Triage);

    let shell_entity = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
        })
        .unwrap()
    };

    // 1. Open palette via Ctrl+K (secondary-k), verify elements & filter focus.
    cx.update_window(window, |_, window, cx| {
        assert_eq!(window.find("app").focused(), Some(true));
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_some(), "palette must mount");
        assert!(
            window.try_find("palette-filter").is_some(),
            "palette-filter must mount"
        );
        assert_eq!(
            window.find("palette-filter").focused(),
            Some(true),
            "palette-filter must take focus on open"
        );
    })
    .unwrap();

    // 2. Zero-match ArrowDown / ArrowUp / Enter: settle the empty filter first,
    // verify "No matching commands" renders, then press arrows & Enter in a
    // separate update (no panic, palette stays open).
    cx.update_window(window, |_, window, cx| {
        window.input("zzzz-no-match", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert!(
        texts_in(cx, window, "palette-rows")
            .iter()
            .any(|t| t == "No matching commands"),
        "unmatched query must settle and render 'No matching commands' before arrow navigation"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("down", cx);
        window.press("up", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        cx.read(|cx| state.read(cx).show_palette),
        "Enter on zero matches must leave palette open"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).selected_mailbox.clone()),
        Some(inbox.clone())
    );

    // 3. Filter "triage" + Enter closes palette and selects Folder::Triage.
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-a", cx);
        window.input("triage", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_none());
        assert_eq!(window.find("app").focused(), Some(true));
    })
    .unwrap();
    assert!(!cx.read(|cx| state.read(cx).show_palette));
    assert_eq!(
        cx.read(|cx| state.read(cx).selected_mailbox.clone()),
        Some(Folder::Triage)
    );

    // Switch back to Inbox for subsequent checks.
    in_app(cx, &state, |s, cx| s.select_mailbox(inbox.clone(), cx));
    cx.run_until_parked();

    // 4. Open palette, pick "Search" -> closes palette AND focus lands in search input.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("search", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_none());
        assert_eq!(
            window.find("search").focused(),
            Some(true),
            "picking Search from palette must leave focus in search input"
        );
    })
    .unwrap();

    // Return focus to root shell via Escape.
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("app").focused(), Some(true));
    })
    .unwrap();

    // ── Single-update race 1: palette_openings guard ─────────────────────────
    // Open palette (opening N), type "triage", then in ONE update close+reopen
    // (opening N+1) and deliver stale input + Enter to opening N's filter before
    // Shell::render replaces the entity. Focus is still on opening N's filter and
    // no competing overlay is open, so ONLY the `palette_openings` guard blocks it.
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.input("triage", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let shell = shell_entity(cx);
    let old_palette = cx
        .read(|cx| shell.read(cx).palette())
        .expect("palette opening 1 mounted");
    let old_filter = cx.read(|cx| old_palette.read(cx).filter_input());
    let opening_before = cx.read(|cx| state.read(cx).palette_openings);

    cx.update_window(window, |_, window, cx| {
        state.update(cx, |s, cx| {
            s.show_palette = false;
            s.open_palette(cx);
        });
        old_filter.update(cx, |input, cx| {
            input.set_value("triage ", window, cx);
            cx.emit(InputEvent::PressEnter {
                secondary: false,
                shift: false,
            });
        });
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        cx.read(|cx| state.read(cx).show_palette),
        "stale opening Enter must not close the reopened palette"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).palette_openings),
        opening_before + 1
    );
    assert_eq!(
        cx.read(|cx| old_palette.read(cx).query().to_string()),
        "triage",
        "stale opening input must be dropped"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).selected_mailbox.clone()),
        Some(inbox.clone()),
        "stale opening Enter must not change selected_mailbox"
    );

    // Render so opening N+1 mounts cleanly, then settle on "triage".
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_some());
        assert_eq!(window.find("palette-filter").focused(), Some(true));
        window.input("triage", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // ── Single-update race 2: competing overlay (topmost-layer) guard ────────
    // Palette is open with matching `palette_openings` and focused filter; in ONE
    // update open a competing Confirm overlay AND deliver input + Enter to the
    // palette filter before Shell::render mounts Confirm. Only the topmost-layer
    // check distinguishes this from a live palette delivery.
    let palette_2 = cx
        .read(|cx| shell.read(cx).palette())
        .expect("palette opening 2 mounted");
    let filter_2 = cx.read(|cx| palette_2.read(cx).filter_input());

    cx.update_window(window, |_, window, cx| {
        state.update(cx, |s, cx| {
            s.confirm = Some(Confirm {
                title: "Competing dialog".into(),
                body: "Must stay topmost.".into(),
                accept_label: "OK".into(),
                on_accept: Accept::Action(Action::Sync),
            });
            cx.notify();
        });
        filter_2.update(cx, |input, cx| {
            input.set_value("triage ", window, cx);
            cx.emit(InputEvent::PressEnter {
                secondary: false,
                shift: false,
            });
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("confirm").is_some(),
            "competing confirm overlay must remain mounted"
        );
        assert_eq!(
            window.find("confirm").focused(),
            Some(true),
            "competing confirm overlay must hold focus"
        );
    })
    .unwrap();
    assert!(
        cx.read(|cx| state.read(cx).confirm.is_some()),
        "competing overlay must remain open"
    );
    assert!(
        cx.read(|cx| state.read(cx).show_palette),
        "queued Enter under competing overlay must not close palette"
    );
    assert_eq!(
        cx.read(|cx| palette_2.read(cx).query().to_string()),
        "triage",
        "queued input under competing overlay must not mutate filter query"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).selected_mailbox.clone()),
        Some(inbox.clone()),
        "queued Enter under competing overlay must not navigate folder"
    );

    // Dismiss competing confirm so palette_2 is topmost and focused again.
    in_app(cx, &state, |s, cx| {
        s.confirm = None;
        cx.notify();
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("palette-filter").focused(), Some(true));
    })
    .unwrap();

    // ── Single-update race 3: focus-only ownership guard ─────────────────────
    // Palette is open, topmost, and matching `palette_openings`; in ONE update
    // move focus outside the palette (to the sidebar search input) AND deliver
    // input + Enter to the palette filter. ONLY the focus-ownership check blocks it.
    let sidebar = cx
        .read(|cx| shell.read(cx).sidebar())
        .expect("sidebar mounted");
    let search_handle = cx.read(|cx| sidebar.read(cx).search_input().read(cx).focus_handle(cx));

    cx.update_window(window, |_, window, cx| {
        window.focus(&search_handle, cx);
        filter_2.update(cx, |input, cx| {
            input.set_value("triage ", window, cx);
            cx.emit(InputEvent::PressEnter {
                secondary: false,
                shift: false,
            });
        });
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        cx.read(|cx| state.read(cx).show_palette),
        "queued Enter with focus outside palette must be dropped"
    );
    assert_eq!(
        cx.read(|cx| palette_2.read(cx).query().to_string()),
        "triage",
        "queued input with focus outside palette must be dropped"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).selected_mailbox.clone()),
        Some(inbox),
        "queued Enter with focus outside palette must not navigate folder"
    );

    // 5. Escape closes palette and restores shell focus.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_none(),
            "Escape must close palette"
        );
        assert_eq!(
            window.find("app").focused(),
            Some(true),
            "Escape from palette must restore shell focus"
        );
    })
    .unwrap();

    // 6. Keyboard navigation scrolls palette-rows to keep the active row visible,
    // filter reset scrolls back to top, and Enter executes the scrolled-into-view row.
    cx.update_window(window, |_, window, cx| {
        window.press("j", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| state.read(cx).selection.is_empty()),
        "selecting a message is required to populate selection-dependent palette commands"
    );

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for _ in 0..14 {
            window.press("down", cx);
        }
        window.render_frame(cx);

        let list_bounds = window.find("palette-rows").bounds();
        let row_bounds = window
            .find((
                ElementId::from("palette-row"),
                SharedString::from("act:classify"),
            ))
            .bounds();

        assert!(
            row_bounds.top() >= list_bounds.top() && row_bounds.bottom() <= list_bounds.bottom(),
            "selected row 'Classify as…' ({row_bounds:?}) must lie within visible palette-rows bounds ({list_bounds:?})"
        );
    })
    .unwrap();

    // Filter change after scrolling (keeping an overflowing match list) resets scroll so row 0 is visible.
    cx.update_window(window, |_, window, cx| {
        window.input("e", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let list_bounds = window.find("palette-rows").bounds();
        let row_bounds = window
            .find((
                ElementId::from("palette-row"),
                SharedString::from("act:compose"),
            ))
            .bounds();

        assert!(
            row_bounds.top() >= list_bounds.top() && row_bounds.bottom() <= list_bounds.bottom(),
            "filtered row 'Compose' ({row_bounds:?}) must lie within visible palette-rows bounds ({list_bounds:?})"
        );
    })
    .unwrap();

    // Clear filter, navigate Down 14 steps again, verify visible, and press Enter to execute "Classify as…".
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-a", cx);
        window.press("backspace", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        for _ in 0..14 {
            window.press("down", cx);
        }
        window.render_frame(cx);

        let list_bounds = window.find("palette-rows").bounds();
        let row_bounds = window
            .find((
                ElementId::from("palette-row"),
                SharedString::from("act:classify"),
            ))
            .bounds();

        assert!(
            row_bounds.top() >= list_bounds.top() && row_bounds.bottom() <= list_bounds.bottom(),
            "selected row 'Classify as…' ({row_bounds:?}) must lie within visible palette-rows bounds ({list_bounds:?})"
        );
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_none(),
            "Enter on scrolled-to row must close palette"
        );
        assert!(
            window.try_find("picker").is_some(),
            "Enter on 'Classify as…' must open classify picker"
        );
    })
    .unwrap();
    assert!(
        cx.read(|cx| state.read(cx).show_classify_picker),
        "Enter on scrolled-to 'Classify as…' row must set show_classify_picker"
    );

    // Close classify picker before testing Ctrl+F.
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("app").focused(), Some(true));
    })
    .unwrap();

    // 7. Ctrl+F (secondary-f) focuses the sidebar search input.
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-f", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("search").focused(),
            Some(true),
            "Ctrl+F must focus sidebar search input"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn ui_elevation_spinner_destructive_confirm_and_keymap_hints(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    use gpui_kit::component::button::ButtonVariant;
    use gpui_kit::{
        Bounds, Context, IntoElement, Render, Subscription, Window, WindowBounds, WindowOptions,
    };
    use posto_core::shortcuts::Keymap;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    let (window, state, _order) = seeded_shell(Config::default(), cx);

    let shell_entity = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
        })
        .unwrap()
    };

    // ── (a) Sidebar primary Compose CTA opens the composer ───────────────────
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sidebar-compose").is_some(),
            "sidebar must render primary sidebar-compose CTA when open"
        );
        window.click("sidebar-compose", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("composer").is_some(),
            "clicking sidebar-compose must open the composer"
        );
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("composer").is_none());
    })
    .unwrap();

    // ── (b) Real Spinner animation in isolated toolbar window with held sync ─
    struct HeldJmap {
        requested: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl Respond for HeldJmap {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            self.requested.store(true, Ordering::SeqCst);

            let deadline = Instant::now() + WAIT;
            while !self.release.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }

            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let mut responses = Vec::new();
            for call in body["methodCalls"].as_array().unwrap() {
                let name = call[0].as_str().unwrap();
                let call_id = call[2].as_str().unwrap();
                let res = match name {
                    "Mailbox/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "m1",
                        "list": [],
                        "notFound": []
                    }),
                    "Identity/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "i1",
                        "list": [],
                        "notFound": []
                    }),
                    "Email/query" => serde_json::json!({
                        "accountId": "a",
                        "queryState": "q1",
                        "canCalculateChanges": false,
                        "position": 0,
                        "ids": []
                    }),
                    "Email/changes" => serde_json::json!({
                        "accountId": "a",
                        "oldState": "e1",
                        "newState": "e1",
                        "hasMoreChanges": false,
                        "created": [],
                        "updated": [],
                        "destroyed": []
                    }),
                    "Email/get" => serde_json::json!({
                        "accountId": "a",
                        "state": "e1",
                        "list": [],
                        "notFound": []
                    }),
                    other => panic!("unexpected JMAP method in spinner test: {other}"),
                };

                responses.push(serde_json::json!([name, res, call_id]));
            }

            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "methodResponses": responses }))
        }
    }

    struct ReleaseOnDrop(Arc<AtomicBool>);
    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct ToolbarHost {
        state: Entity<AppState>,
        _sub: Subscription,
    }

    impl Render for ToolbarHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            crate::views::toolbar::render(self.state.clone(), cx)
        }
    }

    let requested = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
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
            .respond_with(HeldJmap {
                requested: Arc::clone(&requested),
                release: Arc::clone(&release),
            })
            .mount(&server)
            .await;

        let client = Connection::connect_jmap(&format!("{}/session", server.uri()), "tok")
            .await
            .unwrap();

        (server, client)
    });
    let _keep_server = server;
    let _release_guard = ReleaseOnDrop(Arc::clone(&release));

    let lock_dir = tempfile::tempdir().unwrap();
    let mut sync_cfg = Config::default();
    sync_cfg.sync.refresh_minutes = 0;
    sync_cfg.classify.enabled = false;

    let mut sync_backend = backend_with(sync_cfg);
    sync_backend.ui_test = false;
    sync_backend
        .clients
        .insert("default".into(), Arc::new(client));

    let sync_tokio = crate::bridge::Tokio::new(runtime().handle().clone());
    let sync_state = cx.new(|_| {
        let mut s = AppState::new(sync_backend, sync_tokio, None);
        s.sync_lock_path = Some(lock_dir.path().join("sync.lock"));
        s
    });
    let toolbar_window = cx.update(|cx| {
        cx.set_reduce_motion(false);
        let bounds = Bounds::centered(None, size(px(800.0), px(120.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let st = sync_state.clone();

        gpui_kit::open_window(options, cx, move |_, cx| {
            cx.new(|cx| ToolbarHost {
                _sub: cx.observe(&st, |_, _, cx| cx.notify()),
                state: st,
            })
        })
        .expect("open isolated toolbar window")
        .0
    });
    cx.run_until_parked();

    in_app(cx, &sync_state, |s, cx| {
        s.run_sync(false, cx).detach();
    });

    let deadline = Instant::now() + WAIT;
    while !requested.load(Ordering::SeqCst) && Instant::now() < deadline {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        requested.load(Ordering::SeqCst),
        "held sync did not reach mock JMAP server within {WAIT:?}"
    );
    cx.run_until_parked();
    assert!(cx.read(|cx| sync_state.read(cx).is_syncing()));

    // b.1: reduce_motion = false & syncing == true -> Spinner requests animation frames + Syncing… indicator.
    cx.update(|cx| cx.set_reduce_motion(false));
    let frames_syncing = cx
        .update_window(toolbar_window, |_, window, cx| {
            let _ = window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx)
        })
        .unwrap();
    assert!(
        frames_syncing > 0,
        "Spinner must request animation frames when syncing && !reduce_motion, got {frames_syncing}"
    );
    assert_eq!(
        texts_in(cx, toolbar_window, "sync-indicator"),
        vec!["Syncing…"]
    );

    // b.2: reduce_motion = true & syncing == true -> Spinner is static (0 frames).
    cx.update(|cx| cx.set_reduce_motion(true));
    let frames_reduced = cx
        .update_window(toolbar_window, |_, window, cx| {
            let _ = window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx)
        })
        .unwrap();
    assert_eq!(
        frames_reduced, 0,
        "Spinner must request 0 frames when reduce_motion is true"
    );

    // b.3: release sync, restore reduce_motion = false, syncing == false -> 0 frames & indicator absent.
    release.store(true, Ordering::SeqCst);
    drive(cx, toolbar_window, &sync_state, |s| !s.is_syncing());
    cx.update(|cx| cx.set_reduce_motion(false));
    let frames_idle = cx
        .update_window(toolbar_window, |_, window, cx| {
            let _ = window.simulate_next_frame(cx);
            window.render_frame(cx);
            assert!(
                window.try_find("sync-indicator").is_none(),
                "sync-indicator must disappear when syncing == false"
            );
            window.simulate_next_frame(cx)
        })
        .unwrap();
    assert_eq!(
        frames_idle, 0,
        "static RefreshCw icon must request 0 frames when syncing == false"
    );

    // ── (c) Toolbar palette trigger pill opens Command Palette ───────────────
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("toolbar-palette").is_some(),
            "toolbar must render toolbar-palette trigger pill"
        );
        window.click("toolbar-palette", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_some(),
            "clicking toolbar-palette must open command palette"
        );
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_none());
    })
    .unwrap();

    // ── (d) Destructive vs non-destructive ConfirmView button variant ────────
    let shell = shell_entity(cx);

    for (label, on_accept, expected_variant) in [
        (
            "Delete",
            Accept::Action(Action::Delete),
            ButtonVariant::Danger,
        ),
        (
            "Empty",
            Accept::Empty(Folder::Merged {
                key: "role:trash".into(),
            }),
            ButtonVariant::Danger,
        ),
        (
            "Archive",
            Accept::Action(Action::Archive),
            ButtonVariant::Primary,
        ),
    ] {
        in_app(cx, &state, |s, cx| {
            s.confirm = Some(Confirm {
                title: format!("Confirm {label}"),
                body: "Proceed?".into(),
                accept_label: label.into(),
                on_accept,
            });
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("confirm").is_some());
            assert!(window.try_find("confirm-accept").is_some());
        })
        .unwrap();

        let confirm_view = cx
            .read(|cx| shell.read(cx).confirm())
            .expect("ConfirmView mounted");
        assert_eq!(
            cx.read(|cx| confirm_view.read(cx).last_accept_variant()),
            Some(expected_variant),
            "unexpected accept ButtonVariant for {label}"
        );

        in_app(cx, &state, |s, cx| {
            s.confirm = None;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("confirm").is_none());
        })
        .unwrap();
    }

    // ── (e) Remapped shortcut hints (Sync in empty state, Escape in palette) ─
    // Put message-list into an empty state via an unmatched search query.
    in_app(cx, &state, |s, cx| {
        s.search_query = "zzz-empty-ui-elevation-check".into();
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let empty_before = texts_in(cx, window, "message-list");
    assert!(
        empty_before.iter().any(|t| t == "No messages"),
        "expected empty state title 'No messages': {empty_before:?}"
    );
    assert!(
        empty_before.iter().any(|t| t == "g"),
        "default Sync chord 'g' must render in empty state: {empty_before:?}"
    );
    assert!(
        !empty_before.iter().any(|t| t == "r"),
        "empty state must never hardcode 'r' for Sync: {empty_before:?}"
    );

    // Remap Sync -> f5 and Escape -> ctrl+q, then re-register key bindings.
    let overrides = BTreeMap::from([
        ("sync".to_string(), "f5".to_string()),
        ("escape".to_string(), "ctrl+q".to_string()),
    ]);
    let remapped = Keymap::from_config(&overrides).expect("valid remapped keymap");
    in_app(cx, &state, |s, cx| {
        s.keymap = remapped;
        s.apply_keymap(cx);
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();

    let empty_after = texts_in(cx, window, "message-list");
    assert!(
        empty_after.iter().any(|t| t == "f5"),
        "remapped Sync chord 'f5' must appear in empty state hints: {empty_after:?}"
    );
    assert!(
        !empty_after.iter().any(|t| t == "g" || t == "r"),
        "old/hardcoded Sync chords must not remain in empty state hints: {empty_after:?}"
    );

    // Open palette, verify footer reflects remapped Escape ('ctrl+q', never hardcoded 'Esc'/'escape'),
    // and verify pressing secondary-q inside the palette closes it!
    cx.update_window(window, |_, window, cx| {
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_some());
    })
    .unwrap();

    let footer_texts = texts_in(cx, window, "palette-footer");
    assert!(
        footer_texts.iter().any(|t| t == "ctrl+q"),
        "palette footer must display remapped Escape chord 'ctrl+q': {footer_texts:?}"
    );
    assert!(
        !footer_texts
            .iter()
            .any(|t| t.eq_ignore_ascii_case("esc") || t.eq_ignore_ascii_case("escape")),
        "palette footer must not hardcode Esc/escape when remapped: {footer_texts:?}"
    );

    cx.update_window(window, |_, window, cx| {
        window.press("secondary-q", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_none(),
            "pressing remapped Escape chord (secondary-q) inside palette must close it"
        );
    })
    .unwrap();
    assert!(
        !cx.read(|cx| state.read(cx).show_palette),
        "show_palette must be false after pressing remapped Escape chord"
    );
}

#[gpui_kit::test]
fn hover_toggle_read_marks_unfocused_read_message_unread_and_stays_unread(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded_shell(Config::default(), cx);

    // Find a read message in the seeded inbox (e.g. "Lunch Thursday?", default/fx-05).
    let (read_key, read_ref) = cx.read(|cx| {
        let s = state.read(cx);
        let email = s
            .emails
            .iter()
            .find(|e| !e.is_unread())
            .expect("seeded inbox must contain at least one read message");

        (crate::state::row_key(email), email.msg_ref())
    });

    assert!(
        cx.read(|cx| state.read(cx).selected_ref().is_none()),
        "start with no message focused"
    );

    // 1. Hover over the read row and click its `row-toggle-read` quick action.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let row_center = window
            .find((ElementId::from("row"), SharedString::from(read_key.clone())))
            .bounds()
            .center();
        window.pointer_move(row_center, None, cx);
        window.render_frame(cx);
        window.click(
            (
                ElementId::from("row-toggle-read"),
                SharedString::from(read_key.clone()),
            ),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        cx.read(|cx| state.read(cx).selected_ref().is_none()),
        "hover quick action must not focus the message"
    );
    let unread_now = cx.read(|cx| {
        let s = state.read(cx);
        s.backend
            .store
            .email(&read_ref.account_id, &read_ref.id)
            .unwrap()
            .unwrap()
            .is_unread()
    });
    assert!(
        unread_now,
        "clicking row-toggle-read on an unfocused read message must mark it unread"
    );

    // Advance the clock past the 1s mark_read_later threshold: must remain unread.
    cx.executor().advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();

    let unread_after_wait = cx.read(|cx| {
        let s = state.read(cx);
        s.backend
            .store
            .email(&read_ref.account_id, &read_ref.id)
            .unwrap()
            .unwrap()
            .is_unread()
    });
    assert!(
        unread_after_wait,
        "unfocused message marked unread via quick action must remain unread after 1.5s"
    );

    // 2. Also verify the already-focused case: click a read message (which schedules
    // mark_read_later), immediately click its row-toggle-read to mark it unread,
    // advance 1.5s, and verify the cancelled timer does not flip it back to read.
    let (second_key, second_ref) = cx.read(|cx| {
        let s = state.read(cx);
        let email = s
            .emails
            .iter()
            .find(|e| !e.is_unread() && e.msg_ref() != read_ref)
            .expect("seeded inbox must contain a second read message");

        (crate::state::row_key(email), email.msg_ref())
    });

    cx.update_window(window, |_, window, cx| {
        window.click(
            (
                ElementId::from("row"),
                SharedString::from(second_key.clone()),
            ),
            cx,
        );
        window.render_frame(cx);
        window.click(
            (
                ElementId::from("row-toggle-read"),
                SharedString::from(second_key.clone()),
            ),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.read(|cx| state.read(cx).selected_ref()),
        Some(second_ref.clone())
    );
    cx.executor().advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();

    let focused_still_unread = cx.read(|cx| {
        let s = state.read(cx);
        s.backend
            .store
            .email(&second_ref.account_id, &second_ref.id)
            .unwrap()
            .unwrap()
            .is_unread()
    });
    assert!(
        focused_still_unread,
        "focused message marked unread via quick action must stay unread after 1.5s"
    );
}

#[gpui_kit::test]
fn remapped_escape_plain_and_modified_close_palette_without_breaking_search(
    cx: &mut TestAppContext,
) {
    use posto_core::shortcuts::Keymap;

    let (window, state, _order) = seeded_shell(Config::default(), cx);

    // 1. Remapped modified chord `ctrl+q` closes palette from focused filter input.
    let ctrl_q = Keymap::from_config(&BTreeMap::from([(
        "escape".to_string(),
        "ctrl+q".to_string(),
    )]))
    .expect("valid ctrl+q keymap");
    in_app(cx, &state, |s, cx| {
        s.keymap = ctrl_q;
        s.apply_keymap(cx);
    });
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_some());
        assert_eq!(window.find("palette-filter").focused(), Some(true));
    })
    .unwrap();
    assert!(
        texts_in(cx, window, "palette-footer")
            .iter()
            .any(|t| t == "ctrl+q")
    );

    cx.update_window(window, |_, window, cx| {
        window.press("secondary-q", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_none(),
            "ctrl+q must close palette from focused filter input"
        );
    })
    .unwrap();
    assert!(!cx.read(|cx| state.read(cx).show_palette));

    // 2. Remapped plain single-key chord `q` closes palette from focused filter input.
    let plain_q = Keymap::from_config(&BTreeMap::from([("escape".to_string(), "q".to_string())]))
        .expect("valid plain q keymap");
    in_app(cx, &state, |s, cx| {
        s.keymap = plain_q;
        s.apply_keymap(cx);
    });
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("secondary-k", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("palette").is_some());
        assert_eq!(window.find("palette-filter").focused(), Some(true));
    })
    .unwrap();
    assert!(
        texts_in(cx, window, "palette-footer")
            .iter()
            .any(|t| t == "q")
    );

    cx.update_window(window, |_, window, cx| {
        window.press("q", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("palette").is_none(),
            "plain remapped 'q' must close palette from focused filter input"
        );
    })
    .unwrap();
    assert!(!cx.read(|cx| state.read(cx).show_palette));

    // 3. Plain `q` must still type normally into the Search input (never close/blur it).
    cx.update_window(window, |_, window, cx| {
        window.click("search", cx);
        assert_eq!(window.find("search").focused(), Some(true));
        window.press("q", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("search").focused(),
            Some(true),
            "typing plain 'q' in Search must keep Search focused"
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        value_of(cx, window, "search"),
        "q",
        "plain remapped Escape chord 'q' must still type 'q' into Search"
    );
}

#[gpui_kit::test]
fn sidebar_toggle_stays_at_the_same_point_in_mail_and_settings(cx: &mut TestAppContext) {
    for multi in [false, true] {
        let mut cfg = Config::default();
        if multi {
            cfg.add_account(Account::new("second", "other@example.com"))
                .unwrap();
        }
        let (window, state, _) = seeded_shell(cfg, cx);

        let check = |cx: &mut TestAppContext, width: f32, open: bool| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                assert_eq!(window.viewport_size().width, px(width));
                window.render_frame(cx);
                window.render_frame(cx);
                let id = if open { "hide-sidebar" } else { "show-sidebar" };
                let toggle = window.find(id).bounds();
                assert_eq!(
                    window.find_all("show-sidebar").len() + window.find_all("hide-sidebar").len(),
                    1
                );
                assert_eq!(toggle.size, size(px(28.0), px(28.0)));
                assert_eq!(
                    toggle.center(),
                    Point::new(px(26.0), px(26.0)),
                    "{id} at {width}, multi={multi}"
                );
                assert_eq!(window.try_find("account-scope-bar").is_some(), multi);
                if multi {
                    assert_eq!(
                        window.find("scope-all").bounds().center().y,
                        toggle.center().y
                    );
                }
            })
            .unwrap();
        };

        for settings in [false, true] {
            if settings {
                in_app(cx, &state, |s, cx| s.open_settings(cx));
            }
            check(cx, 1400.0, true);
            for (id, open) in [("hide-sidebar", false), ("show-sidebar", true)] {
                cx.update_window(window, |_, window, cx| window.click(id, cx))
                    .unwrap();
                check(cx, 1400.0, open);
            }
            for width in [760.0, 375.0, 1400.0] {
                cx.simulate_window_resize(window, size(px(width), px(800.0)));
                check(cx, width, width == 1400.0);
            }
        }
    }
}

#[gpui_kit::test]
fn account_scope_strip_and_sidebar_disclosure_chevron(cx: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseDownEvent, MouseUpEvent, PlatformInput};

    let assert_sheet_geometry = |cx: &mut TestAppContext, window: AnyWindowHandle, label: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);

            let head = window.find("list-head").bounds();
            let toolbar = window.find("toolbar").bounds();
            let title = window.find("list-title").bounds();
            let counts = window.find("list-counts").bounds();
            assert_eq!(head.size.height, px(64.0));
            assert_eq!(head.top(), toolbar.top());
            assert_eq!(title.top(), head.top() + px(12.0));
            assert_eq!(title.size.height, px(20.0));
            assert_eq!(counts.left(), title.left());
            assert_eq!(counts.top(), title.bottom() + px(4.0));
            assert_eq!(counts.size.height, px(16.0));
            assert_eq!(counts.bottom() + px(12.0), head.bottom());
            let track = window.find("filter-bar").bounds();
            assert_eq!(track.size.height, px(32.0));
            let all = window.find("filter-all").bounds();
            assert_eq!(all.left(), track.left() + px(2.0));
            for id in ["filter-all", "filter-unread", "filter-flagged"] {
                let segment = window.find(id).bounds();
                assert_eq!(segment.size.height, px(28.0));
                assert_eq!(segment.top(), track.top() + px(2.0));
                assert!((segment.size.width - all.size.width).abs() <= px(1.0));
            }
            let palette = window.find("toolbar-palette").bounds();
            assert_eq!(palette.size.height, px(28.0));
            assert_eq!(palette.center().y, toolbar.center().y);
            if let Some(sidebar) = window.try_find("sidebar-head") {
                for id in ["hide-sidebar", "search"] {
                    let bounds = window.find(id).bounds();
                    assert_eq!(bounds.size.height, px(28.0), "{label}: {id}");
                    assert_eq!(bounds.center().y, px(26.0), "{label}: {id}");
                }
                let compose = window.find("sidebar-compose").bounds();
                assert_eq!(compose.size.height, px(28.0));
                assert_eq!(compose.top(), sidebar.bounds().bottom() + px(8.0));
                assert_eq!(compose.left(), sidebar.bounds().left() + px(8.0));
                assert_eq!(compose.right(), sidebar.bounds().right() - px(8.0));
            }

            let list_sheet = window.find("message-list-sheet").bounds();
            let reader_sheet = window.find("reader-sheet").bounds();
            let gap = reader_sheet.origin.x.as_f32()
                - (list_sheet.origin.x.as_f32() + list_sheet.size.width.as_f32());

            assert!(
                (gap - 6.0).abs() <= 1.0,
                "{label}: expected 6.0px horizontal gap between message-list-sheet and reader-sheet, got {gap}px"
            );
            assert!(
                (list_sheet.origin.y.as_f32() - reader_sheet.origin.y.as_f32()).abs() <= 1.0,
                "{label}: sheet top Y mismatch: list={}, reader={}",
                list_sheet.origin.y.as_f32(),
                reader_sheet.origin.y.as_f32()
            );
            assert!(
                (list_sheet.bottom().as_f32() - reader_sheet.bottom().as_f32()).abs() <= 1.0,
                "{label}: sheet bottom Y mismatch: list={}, reader={}",
                list_sheet.bottom().as_f32(),
                reader_sheet.bottom().as_f32()
            );
        })
        .unwrap();
    };

    let assert_collapsed_toggle_uniqueness =
        |cx: &mut TestAppContext,
         window: AnyWindowHandle,
         state: &Entity<AppState>,
         check_mail_sheets: bool,
         label: &str| {
            // Collapse sidebar.
            if cx.read(|cx| state.read(cx).sidebar_open) {
                in_app(cx, state, |s, cx| s.toggle_sidebar(cx));
                cx.run_until_parked();
            }

            // Mail view (collapsed): exactly one #show-sidebar.
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let toggles = window.find_all("show-sidebar");
                assert_eq!(
                    toggles.len(),
                    1,
                    "{label} (mail, collapsed): expected exactly 1 #show-sidebar, found {}",
                    toggles.len()
                );
            })
            .unwrap();

            if check_mail_sheets {
                assert_sheet_geometry(cx, window, &format!("{label} (collapsed)"));
            }

            // Settings normal view (collapsed): #settings-sheet mounted, exactly one #show-sidebar.
            in_app(cx, state, |s, cx| s.open_settings(cx));
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert!(
                    window.try_find("settings-sheet").is_some(),
                    "{label} (settings, collapsed): #settings-sheet must be mounted"
                );
                let toggles = window.find_all("show-sidebar");
                assert_eq!(
                    toggles.len(),
                    1,
                    "{label} (settings, collapsed): expected exactly 1 #show-sidebar, found {}",
                    toggles.len()
                );
            })
            .unwrap();

            // Settings config_error branch (collapsed): #settings-sheet + #settings-error mounted,
            // still exactly one #show-sidebar.
            in_app(cx, state, |s, cx| {
                s.backend.config_error = Some("simulated invalid config.toml".into());
                cx.notify();
            });
            cx.run_until_parked();
            cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("settings-sheet").is_some(),
                "{label} (settings config_error, collapsed): #settings-sheet must be mounted"
            );
            assert!(
                window.try_find("settings-error").is_some(),
                "{label} (settings config_error, collapsed): #settings-error must be mounted"
            );
            let toggles = window.find_all("show-sidebar");
            assert_eq!(
                toggles.len(),
                1,
                "{label} (settings config_error, collapsed): expected exactly 1 #show-sidebar, found {}",
                toggles.len()
            );
        })
        .unwrap();

            // Restore clean state and reopen sidebar.
            in_app(cx, state, |s, cx| {
                s.backend.config_error = None;
                s.show_settings = false;
                s.toggle_sidebar(cx);
            });
            cx.run_until_parked();
        };

    // ── 1. Single-account mode: scope bar absent, 6px sheet gutter, exact pane widths,
    //       grouped toolbar capsules, and custom gutter resize handle states ──
    let (window1, state1, _order1) = seeded_shell(Config::default(), cx);

    assert_sheet_geometry(cx, window1, "single-account open");

    cx.update_window(window1, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("account-scope-bar").is_none(),
            "single-account mode must not render #account-scope-bar"
        );

        let sidebar_w = window.find("sidebar").bounds().size.width.as_f32().round() as u32;
        let list_w = window
            .find("message-list")
            .bounds()
            .size
            .width
            .as_f32()
            .round() as u32;
        assert_eq!(sidebar_w, 184, "sidebar outer width must remain 184px");
        assert_eq!(list_w, 396, "message-list outer width must remain 396px");

        let reply_cap = window.find("toolbar-reply-capsule");
        let disp_cap = window.find("toolbar-disposition-capsule");
        assert!(
            reply_cap.path().contains(&ElementId::from("toolbar")),
            "#toolbar-reply-capsule must be mounted inside #toolbar"
        );
        assert!(
            disp_cap.path().contains(&ElementId::from("toolbar")),
            "#toolbar-disposition-capsule must be mounted inside #toolbar"
        );
        assert!(
            window
                .find((ElementId::from("tool"), "Reply"))
                .path()
                .contains(&ElementId::from("toolbar-reply-capsule")),
            "Reply button must live inside #toolbar-reply-capsule"
        );
        assert!(
            window
                .find((ElementId::from("tool"), "Delete"))
                .path()
                .contains(&ElementId::from("toolbar-disposition-capsule")),
            "Delete button must live inside #toolbar-disposition-capsule"
        );
    })
    .unwrap();

    // ── 2. Custom gutter resizer verification (Idle -> Hovered -> Pressed -> Dragging) ──
    let panes_line = (ElementId::from("gutter-resize-line"), "panes");
    let panes_pill = (ElementId::from("gutter-resize-pill"), "panes");
    let mail_line = (ElementId::from("gutter-resize-line"), "mail-panes");
    let mail_pill = (ElementId::from("gutter-resize-pill"), "mail-panes");

    cx.update_window(window1, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(panes_line.clone()).is_some(),
            "gutter-resize-line for 'panes' must be mounted at Idle"
        );
        assert!(
            window.try_find(mail_line.clone()).is_some(),
            "gutter-resize-line for 'mail-panes' must be mounted at Idle"
        );
        assert!(
            window.try_find(panes_pill.clone()).is_none(),
            "gutter-resize-pill for 'panes' must be absent at Idle"
        );
        assert!(
            window.try_find(mail_pill.clone()).is_none(),
            "gutter-resize-pill for 'mail-panes' must be absent at Idle"
        );
    })
    .unwrap();

    for (tag, is_sidebar) in [("panes", true), ("mail-panes", false)] {
        let line_id = (ElementId::from("gutter-resize-line"), tag);
        let pill_id = (ElementId::from("gutter-resize-pill"), tag);
        let before_width = cx.read(|cx| {
            let s = state1.read(cx);
            if is_sidebar {
                s.sidebar_width
            } else {
                s.list_width
            }
        });

        let center = cx
            .update_window(window1, |_, window, cx| {
                window.render_frame(cx);
                window.find(line_id.clone()).bounds().center()
            })
            .unwrap();

        // Hovered -> 20.0px pill
        cx.update_window(window1, |_, window, cx| {
            window.pointer_move(center, None, cx);
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .unwrap_or_else(|| panic!("gutter-resize-pill ({tag}) must mount on Hovered"));
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 20.0).abs() <= 0.5,
                "{tag} Hovered pill height expected 20.0px (±0.5px), got {h}px"
            );
        })
        .unwrap();

        // Pressed -> 28.0px pill
        cx.update_window(window1, |_, window, cx| {
            window.pointer_down(center, MouseButton::Left, cx);
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .unwrap_or_else(|| panic!("gutter-resize-pill ({tag}) must mount on Pressed"));
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 28.0).abs() <= 0.5,
                "{tag} Pressed pill height expected 28.0px (±0.5px), got {h}px"
            );
        })
        .unwrap();

        // Dragging -> 44.0px pill + pane resizes (first move starts drag, second moves panel)
        let mid = Point::new(center.x + px(15.0), center.y);
        let target = Point::new(center.x + px(30.0), center.y);
        cx.update_window(window1, |_, window, cx| {
            window.pointer_move(mid, Some(MouseButton::Left), cx);
            window.render_frame(cx);
            window.pointer_move(target, Some(MouseButton::Left), cx);
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .unwrap_or_else(|| panic!("gutter-resize-pill ({tag}) must mount on Dragging"));
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 44.0).abs() <= 0.5,
                "{tag} Dragging pill height expected 44.0px (±0.5px), got {h}px"
            );
            window.pointer_up(target, MouseButton::Left, cx);
            window.pointer_move(Point::new(px(10.0), px(10.0)), None, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();

        let after_width = cx.read(|cx| {
            let s = state1.read(cx);
            if is_sidebar {
                s.sidebar_width
            } else {
                s.list_width
            }
        });
        assert!(
            after_width >= before_width + 25 && after_width <= before_width + 35,
            "{tag} drag by +30px should resize width from {before_width} to ~{}, got {after_width}",
            before_width + 30
        );
        cx.update_window(window1, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(pill_id).is_none(),
                "{tag} gutter-resize-pill must disappear after returning to Idle"
            );
        })
        .unwrap();
    }

    // ── 3a. Collapsed sidebar + Settings toggle uniqueness (1 enabled account) ──
    assert_collapsed_toggle_uniqueness(cx, window1, &state1, true, "1-account");

    // ── 3b. Collapsed sidebar + Settings toggle uniqueness (0 enabled accounts) ──
    let mut cfg0 = Config::default();
    cfg0.sync.refresh_minutes = 0;
    cfg0.accounts[0].enabled = false;
    let mut ui0 = backend_with(cfg0);
    ui0.ui_test = true;
    let (window0, state0) = setup(ui0, cx);
    cx.update_window(window0, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("account-scope-bar").is_none(),
            "0-account mode must not render #account-scope-bar"
        );
    })
    .unwrap();
    assert_collapsed_toggle_uniqueness(cx, window0, &state0, true, "0-account");

    // ── 4. Multi-account scope strip + disclosure chevron stop-propagation (2 enabled accounts) ──
    let mut cfg2 = Config::default();
    cfg2.sync.refresh_minutes = 0;
    cfg2.accounts = vec![
        {
            let mut a = Account::new("a", "a@example.com");
            a.name = "Alpha".into();
            a
        },
        {
            let mut b = Account::new("b", "b@example.com");
            b.name = "Beta".into();
            b
        },
    ];
    let mut ui2 = backend_with(cfg2);
    ui2.ui_test = true;
    ui2.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "a".into(),
                id: "in-a".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 2,
                unread: 1,
            },
            Mailbox {
                account_id: "b".into(),
                id: "in-b".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 2,
                unread: 1,
            },
        ])
        .unwrap();

    let make_email = |acc: &str, id: &str, ts: &str, mb: &str, kw: &[&str]| EmailSummary {
        account_id: acc.into(),
        id: id.into(),
        thread_id: format!("t-{acc}-{id}"),
        received_at: ts.into(),
        from: vec![Address {
            name: Some(format!("Sender {acc}")),
            email: format!("{acc}@example.com"),
        }],
        to: vec![],
        cc: vec![],
        subject: format!("Subject {acc} {id}"),
        preview: format!("Preview {acc} {id}"),
        size: 128,
        has_attachment: false,
        mailbox_ids: vec![mb.into()],
        keywords: kw.iter().map(|s| (*s).to_string()).collect(),
    };

    ui2.store
        .upsert_emails(&[
            make_email("a", "a1", "2026-12-09T10:00:00Z", "in-a", &["$flagged"]),
            make_email("a", "a2", "2026-12-09T09:00:00Z", "in-a", &["$seen"]),
            make_email("b", "b1", "2026-12-09T11:00:00Z", "in-b", &["$flagged"]),
            make_email("b", "b2", "2026-12-09T08:00:00Z", "in-b", &["$seen"]),
        ])
        .unwrap();

    let (window2, state2) = setup(ui2, cx);

    assert_sheet_geometry(cx, window2, "2-account open");

    let scope_a = (ElementId::from("scope-account"), SharedString::from("a"));
    let scope_b = (ElementId::from("scope-account"), SharedString::from("b"));

    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("account-scope-bar").is_some());
        assert!(window.try_find("scope-all").is_some());
        assert!(window.try_find(scope_a.clone()).is_some());
        assert!(window.try_find(scope_b.clone()).is_some());
    })
    .unwrap();

    // Click account "b" scope pill -> scopes strictly to "b".
    cx.update_window(window2, |_, window, cx| {
        window.click(scope_b.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let s = state2.read(cx);
        assert_eq!(s.account_scope.as_deref(), Some("b"));
        assert_eq!(s.emails.len(), 2, "scoped account 'b' should list 2 emails");
        assert!(
            s.emails.iter().all(|e| e.account_id == "b"),
            "all listed emails must belong to scoped account 'b'"
        );
    });

    // Click #scope-all -> restores None and lists both accounts.
    cx.update_window(window2, |_, window, cx| {
        window.click("scope-all", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.read(|cx| {
        let s = state2.read(cx);
        assert_eq!(s.account_scope, None);
        assert_eq!(s.emails.len(), 4, "All Accounts should list all 4 emails");
        assert!(s.emails.iter().any(|e| e.account_id == "a"));
        assert!(s.emails.iter().any(|e| e.account_id == "b"));
    });

    // ── 3c. Collapsed sidebar + Settings toggle uniqueness (2 enabled accounts) ──
    assert_collapsed_toggle_uniqueness(cx, window2, &state2, true, "2-account");

    // ── 5. Disclosure chevron stop-propagation & single/double-click on group row ──
    in_app(cx, &state2, |s, cx| {
        s.select_mailbox(Folder::Triage, cx);
    });
    cx.run_until_parked();
    in_app(cx, &state2, |s, cx| {
        s.set_list_filter(ListFilter::Flagged, cx);
    });
    cx.run_until_parked();

    let first_triage_key = cx.read(|cx| {
        let order = state2.read(cx).list_order();
        assert!(
            !order.is_empty(),
            "Triage + Flagged must contain flagged messages"
        );
        order[0].clone()
    });
    in_app(cx, &state2, |s, cx| {
        s.click_email(&first_triage_key, Click::Plain, cx);
    });
    cx.run_until_parked();

    let (before_ref, before_gen) = cx.read(|cx| {
        let s = state2.read(cx);
        assert_eq!(s.selected_mailbox, Some(Folder::Triage));
        assert_eq!(s.list_filter, ListFilter::Flagged);
        let sel = s.selected_ref();
        assert!(sel.is_some());
        (sel, s.list_gen)
    });

    let toggle_inbox = (
        ElementId::from("folder-toggle"),
        SharedString::from("role:inbox"),
    );
    let sub_a = (
        ElementId::from("folder"),
        SharedString::from(format!(
            "{:?}",
            Folder::Mailbox {
                account_id: "a".into(),
                id: "in-a".into(),
            }
        )),
    );
    let sub_b = (
        ElementId::from("folder"),
        SharedString::from(format!(
            "{:?}",
            Folder::Mailbox {
                account_id: "b".into(),
                id: "in-b".into(),
            }
        )),
    );

    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(toggle_inbox.clone()).is_some());
        assert!(window.try_find(sub_a.clone()).is_none());
        assert!(window.try_find(sub_b.clone()).is_none());

        // Click disclosure chevron -> expands merged Inbox without changing folder/filter/selection/list_gen!
        window.click(toggle_inbox.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(sub_a.clone()).is_some(),
            "clicking folder-toggle must mount account 'a' sub-row"
        );
        assert!(
            window.try_find(sub_b.clone()).is_some(),
            "clicking folder-toggle must mount account 'b' sub-row"
        );
    })
    .unwrap();
    cx.read(|cx| {
        let s = state2.read(cx);
        assert!(s.expanded.contains("role:inbox"));
        assert_eq!(
            s.selected_mailbox,
            Some(Folder::Triage),
            "chevron click must not change selected_mailbox"
        );
        assert_eq!(
            s.list_filter,
            ListFilter::Flagged,
            "chevron click must not reset list_filter"
        );
        assert_eq!(
            s.selected_ref(),
            before_ref,
            "chevron click must not change message selection"
        );
        assert_eq!(
            s.list_gen, before_gen,
            "chevron click must not trigger a list reload (list_gen must stay unchanged)"
        );
    });

    // Click disclosure chevron again -> collapses merged Inbox while preserving everything.
    cx.update_window(window2, |_, window, cx| {
        window.click(toggle_inbox.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(sub_a.clone()).is_none(),
            "second chevron click must collapse account 'a' sub-row"
        );
        assert!(window.try_find(sub_b.clone()).is_none());
    })
    .unwrap();
    cx.read(|cx| {
        let s = state2.read(cx);
        assert!(!s.expanded.contains("role:inbox"));
        assert_eq!(s.selected_mailbox, Some(Folder::Triage));
        assert_eq!(s.list_filter, ListFilter::Flagged);
        assert_eq!(s.selected_ref(), before_ref);
        assert_eq!(s.list_gen, before_gen);
    });

    // Normal single-click on the Inbox row selects merged Inbox without expanding it.
    let folder_inbox = (ElementId::from("folder"), SharedString::from("role:inbox"));
    cx.update_window(window2, |_, window, cx| {
        window.click(folder_inbox.clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let s = state2.read(cx);
        assert_eq!(
            s.selected_mailbox,
            Some(Folder::Merged {
                key: "role:inbox".into()
            })
        );
        assert!(!s.expanded.contains("role:inbox"));
    });

    // Double-clicking the Inbox row toggles expansion.
    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        let center = window.find(folder_inbox.clone()).bounds().center();
        let _ = window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            }),
            cx,
        );
        let _ = window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: center,
                modifiers: Modifiers::default(),
                click_count: 2,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window2, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(sub_a).is_some(),
            "double-clicking merged Inbox row must expand its members"
        );
    })
    .unwrap();
    assert!(cx.read(|cx| state2.read(cx).expanded.contains("role:inbox")));
}

#[gpui_kit::test]
fn segmented_filter_bar_date_headers_and_aligned_unread_rows(cx: &mut TestAppContext) {
    use chrono::{Duration as ChronoDuration, Local, TimeZone as _};

    let today_date = Local::now().date_naive();
    let local_ts = |days_ago: i64, hour: u32, minute: u32, sec: u32| {
        let d = today_date - ChronoDuration::days(days_ago);
        let naive = d.and_hms_opt(hour, minute, sec).unwrap();
        Local
            .from_local_datetime(&naive)
            .earliest()
            .unwrap()
            .to_rfc3339()
    };

    let make_email = |account: &str,
                      id: &str,
                      received_at: String,
                      sender: &str,
                      subject: &str,
                      mb: &str,
                      kw: &[&str]| EmailSummary {
        account_id: account.into(),
        id: id.into(),
        thread_id: format!("t-{id}"),
        subject: subject.into(),
        from: vec![Address {
            name: Some(sender.into()),
            email: format!("{}@example.com", id),
        }],
        to: vec![Address {
            name: None,
            email: "me@example.com".into(),
        }],
        cc: Vec::new(),
        received_at,
        preview: format!("Preview for {id}"),
        size: 128,
        has_attachment: false,
        mailbox_ids: vec![mb.into()],
        keywords: kw.iter().map(|s| (*s).to_string()).collect(),
    };

    // ── Part 1: Single-account filter matrix, date headers, alignment, Triage vs Search,
    //            edge cases (0 rows, 1 row), overflowing scroll, and has_more pagination ──
    let mut cfg = Config::default();
    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);
    ui.ui_test = true;
    ui.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "default".into(),
                id: "mb-inbox".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 5,
                unread: 2,
            },
            Mailbox {
                account_id: "default".into(),
                id: "mb-empty".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "default".into(),
                id: "mb-one".into(),
                name: "Single".into(),
                role: None,
                parent_id: None,
                sort_order: 2,
                total: 1,
                unread: 0,
            },
            Mailbox {
                account_id: "default".into(),
                id: "mb-overflow".into(),
                name: "Overflow".into(),
                role: None,
                parent_id: None,
                sort_order: 3,
                total: i64::from(PAGE + 5),
                unread: 0,
            },
        ])
        .unwrap();

    let mut emails = vec![
        // 5-row non-overlapping Inbox fixture across all 4 date buckets:
        make_email(
            "default",
            "m-today-uf",
            local_ts(0, 12, 20, 0),
            "Alice Alpha",
            "MatchToken today unread flagged",
            "mb-inbox",
            &["$flagged"],
        ),
        make_email(
            "default",
            "m-today-u",
            local_ts(0, 12, 10, 0),
            "Bob Beta",
            "Today unread only",
            "mb-inbox",
            &[],
        ),
        make_email(
            "default",
            "m-yest-r",
            local_ts(1, 12, 0, 0),
            "Carol Gamma",
            "Yesterday read only",
            "mb-inbox",
            &["$seen"],
        ),
        make_email(
            "default",
            "m-week-r",
            local_ts(3, 12, 0, 0),
            "Dave Delta",
            "This week read only",
            "mb-inbox",
            &["$seen"],
        ),
        make_email(
            "default",
            "m-old-f",
            local_ts(14, 12, 0, 0),
            "Eve Epsilon",
            "MatchToken older read flagged",
            "mb-inbox",
            &["$seen", "$flagged"],
        ),
        // 1-row folder fixture:
        make_email(
            "default",
            "m-single-1",
            local_ts(1, 11, 0, 0),
            "Solo Sender",
            "Only message",
            "mb-one",
            &["$seen"],
        ),
    ];

    // Overflowing folder spanning all 4 buckets with PAGE + 5 (205) messages so
    // scroll_to_row must offset past all 4 date headers and Load more sits at items.len().
    for i in 0..8u32 {
        emails.push(make_email(
            "default",
            &format!("ov-today-{i:02}"),
            local_ts(0, 11, 50 - i, 0),
            "Today Sender",
            &format!("Overflow today {i}"),
            "mb-overflow",
            &["$seen"],
        ));
    }
    for i in 0..8u32 {
        emails.push(make_email(
            "default",
            &format!("ov-yest-{i:02}"),
            local_ts(1, 11, 50 - i, 0),
            "Yesterday Sender",
            &format!("Overflow yesterday {i}"),
            "mb-overflow",
            &["$seen"],
        ));
    }
    for i in 0..8u32 {
        emails.push(make_email(
            "default",
            &format!("ov-week-{i:02}"),
            local_ts(3, 11, 50 - i, 0),
            "Week Sender",
            &format!("Overflow week {i}"),
            "mb-overflow",
            &["$seen"],
        ));
    }
    for i in 0..(PAGE + 5 - 24) {
        let days = 10 + i64::from(i / 60);
        let minute = 59 - (i % 60);
        emails.push(make_email(
            "default",
            &format!("ov-old-{i:03}"),
            local_ts(days, 10, minute, 0),
            "Older Sender",
            &format!("Overflow older {i}"),
            "mb-overflow",
            &["$seen"],
        ));
    }

    ui.store.upsert_emails(&emails).unwrap();

    let (window, state) = setup(ui, cx);
    let message_list = cx
        .update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
                .read(cx)
                .message_list()
        })
        .unwrap();

    let date_header_id = |bucket: &str| {
        (
            ElementId::from("date-header"),
            SharedString::from(bucket.to_string()),
        )
    };
    let is_date_header_el = |el: &gpui_kit::test::ElementSnapshot| {
        matches!(
            el.path().last(),
            Some(ElementId::NamedChild(parent, _)) if **parent == ElementId::from("date-header")
        )
    };
    let click_seg = |cx: &mut TestAppContext, id: &'static str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    let listed_ids = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            state
                .read(cx)
                .emails
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        })
    };

    // 1a. Painted date headers + exact counts + prepared_item_index for m-old-f (8 = 4 headers + 4 rows).
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("filter-bar").is_some());
        assert_eq!(window.find("filter-all").selected(), Some(true));
        assert_eq!(window.find("filter-unread").selected(), Some(false));
        assert_eq!(window.find("filter-flagged").selected(), Some(false));
    })
    .unwrap();

    for (bucket, expected_upper, expected_count) in [
        ("Today", "TODAY", "2"),
        ("Yesterday", "YESTERDAY", "1"),
        ("This week", "THIS WEEK", "1"),
        ("Older", "OLDER", "1"),
    ] {
        let hdr_id = date_header_id(bucket);
        let texts = texts_in(cx, window, hdr_id);
        assert!(
            texts.iter().any(|t| t == expected_upper),
            "date header {bucket:?} missing uppercase eyebrow {expected_upper:?}: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == expected_count),
            "date header {bucket:?} missing section count {expected_count:?}: {texts:?}"
        );
    }
    assert_eq!(
        cx.read(|cx| message_list.read(cx).prepared_item_index("default/m-old-f")),
        Some(8),
        "m-old-f must sit at virtual index 8 (4 date headers + 4 preceding rows)"
    );

    // 1b. Razor-aligned rows: #row-unread left of #row-sender, unread & read sender X equal within 1px,
    //     and #row-divider X equals #row-sender X within 1px.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let unread_key = SharedString::from("default/m-today-u");
        let read_key = SharedString::from("default/m-yest-r");

        let avatar = window
            .find((ElementId::from("row-avatar"), unread_key.clone()))
            .bounds();
        let row = window
            .find((ElementId::from("row"), unread_key.clone()))
            .bounds();
        assert_eq!(avatar.size, size(px(28.0), px(28.0)));
        assert_eq!(avatar.left(), row.left() + px(12.0));
        assert_eq!(row.size.height, px(72.0));
        let dot_bounds = window
            .find((ElementId::from("row-unread"), unread_key.clone()))
            .bounds();
        let unread_sender_bounds = window
            .find((ElementId::from("row-sender"), unread_key))
            .bounds();
        let read_sender_bounds = window
            .find((ElementId::from("row-sender"), read_key.clone()))
            .bounds();
        let divider_bounds = window
            .find((ElementId::from("row-divider"), read_key))
            .bounds();

        assert!(
            dot_bounds.right() <= unread_sender_bounds.left(),
            "unread dot {dot_bounds:?} must sit left of sender text {unread_sender_bounds:?}"
        );
        assert!(
            (unread_sender_bounds.origin.x.as_f32() - read_sender_bounds.origin.x.as_f32()).abs()
                <= 1.0,
            "unread sender x ({}) must align with read sender x ({})",
            unread_sender_bounds.origin.x.as_f32(),
            read_sender_bounds.origin.x.as_f32()
        );
        assert!(
            (divider_bounds.origin.x.as_f32() - read_sender_bounds.origin.x.as_f32()).abs() <= 1.0,
            "inset row divider x ({}) must align with sender x ({})",
            divider_bounds.origin.x.as_f32(),
            read_sender_bounds.origin.x.as_f32()
        );
    })
    .unwrap();

    // 1b-ii. Unread-dot cutout ring matches hover_surface when hovering an unselected unread row,
    //        and retains active_surface when that unread row is selected (even while hovered).
    {
        use crate::theme::mix_hsla;
        use gpui_kit::Hsla;

        let hsla_close = |a: Hsla, b: Hsla| {
            (a.l - b.l).abs() <= 0.002 && (a.a - b.a).abs() <= 0.002 && (a.s - b.s).abs() <= 0.01
        };
        let unread_key = SharedString::from("default/m-today-u");
        let unread_row_id = (ElementId::from("row"), unread_key.clone());
        let unread_dot_id = (ElementId::from("row-unread"), unread_key.clone());

        let (hover_surface, active_surface, row_center) = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let theme = cx.theme();
                let hover_surface = mix_hsla(
                    theme.list_hover,
                    f64::from(theme.list_hover.a),
                    crate::theme::list_sheet_surface(theme),
                );
                let active_surface = mix_hsla(
                    theme.list_active,
                    f64::from(theme.list_active.a),
                    crate::theme::list_sheet_surface(theme),
                );
                let center = window.find(unread_row_id.clone()).bounds().center();
                (hover_surface, active_surface, center)
            })
            .unwrap();

        // Hover unselected unread row -> cutout ring paints hover_surface.
        cx.update_window(window, |_, window, cx| {
            window.pointer_move(row_center, None, cx);
            window.render_frame(cx);

            let dot_bounds = window
                .find(unread_dot_id.clone())
                .bounds()
                .scale(window.scale_factor());
            let dot_quad = window
                .painted_quads()
                .into_iter()
                .find(|q| {
                    q.border_widths.top.0 > 0.0
                        && (q.bounds.origin.x.0 - dot_bounds.origin.x.0).abs() <= 1.0
                        && (q.bounds.origin.y.0 - dot_bounds.origin.y.0).abs() <= 1.0
                        && (q.bounds.size.width.0 - dot_bounds.size.width.0).abs() <= 1.0
                        && (q.bounds.size.height.0 - dot_bounds.size.height.0).abs() <= 1.0
                })
                .expect("hovered unread row must paint row-unread border quad");
            assert!(
                hsla_close(dot_quad.border_color, hover_surface),
                "hovered inactive unread-dot border {:?} must match hover_surface {:?}",
                dot_quad.border_color,
                hover_surface
            );
        })
        .unwrap();

        // Select the unread row (making it active) while hovered -> cutout ring retains active_surface.
        in_app(cx, &state, |s, cx| {
            s.click_email("default/m-today-u", Click::Plain, cx);
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.pointer_move(row_center, None, cx);
            window.render_frame(cx);

            let dot_bounds = window
                .find(unread_dot_id.clone())
                .bounds()
                .scale(window.scale_factor());
            let dot_quad = window
                .painted_quads()
                .into_iter()
                .find(|q| {
                    q.border_widths.top.0 > 0.0
                        && (q.bounds.origin.x.0 - dot_bounds.origin.x.0).abs() <= 1.0
                        && (q.bounds.origin.y.0 - dot_bounds.origin.y.0).abs() <= 1.0
                        && (q.bounds.size.width.0 - dot_bounds.size.width.0).abs() <= 1.0
                        && (q.bounds.size.height.0 - dot_bounds.size.height.0).abs() <= 1.0
                })
                .expect("selected unread row must paint row-unread border quad");
            assert!(
                hsla_close(dot_quad.border_color, active_surface),
                "selected unread-dot border {:?} must retain active_surface {:?}",
                dot_quad.border_color,
                active_surface
            );

            // Move pointer away and restore neutral focus/selection.
            window.pointer_move(Point::new(px(1.0), px(1.0)), None, cx);
            window.render_frame(cx);
        })
        .unwrap();
        in_app(cx, &state, |s, cx| {
            s.selection = crate::selection::Selection::default();
            s.focus_root(cx);
        });
        cx.run_until_parked();
    }

    // 1c. Segmented filter bar clicks, focusability, Tab traversal, and Space/Enter activation.
    click_seg(cx, "filter-flagged");
    assert_eq!(
        listed_ids(cx),
        vec!["m-today-uf".to_string(), "m-old-f".to_string()],
        "Flagged filter must return exact ordered [m-today-uf, m-old-f]"
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-all").selected(), Some(false));
        assert_eq!(window.find("filter-unread").selected(), Some(false));
        assert_eq!(window.find("filter-flagged").selected(), Some(true));
    })
    .unwrap();

    click_seg(cx, "filter-unread");
    assert_eq!(
        listed_ids(cx),
        vec!["m-today-uf".to_string(), "m-today-u".to_string()],
        "Unread filter must return exact ordered [m-today-uf, m-today-u]"
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-all").selected(), Some(false));
        assert_eq!(window.find("filter-unread").selected(), Some(true));
        assert_eq!(window.find("filter-flagged").selected(), Some(false));
    })
    .unwrap();

    click_seg(cx, "filter-all");
    assert_eq!(
        listed_ids(cx),
        vec![
            "m-today-uf".to_string(),
            "m-today-u".to_string(),
            "m-yest-r".to_string(),
            "m-week-r".to_string(),
            "m-old-f".to_string(),
        ],
        "All filter must restore all 5 rows"
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-all").selected(), Some(true));
        assert_eq!(window.find("filter-unread").selected(), Some(false));
        assert_eq!(window.find("filter-flagged").selected(), Some(false));
    })
    .unwrap();

    // Keyboard focusability, Tab traversal across All -> Unread -> Flagged, and Space/Enter activation.
    cx.update_window(window, |_, window, cx| {
        window.activate_window();
        window.render_frame(cx);
        assert!(
            window.find("filter-all").focused().is_some(),
            "filter-all segment must expose keyboard focus state"
        );
        assert!(
            window.find("filter-unread").focused().is_some(),
            "filter-unread segment must expose keyboard focus state"
        );
        assert!(
            window.find("filter-flagged").focused().is_some(),
            "filter-flagged segment must expose keyboard focus state"
        );

        let mut reached_all = false;
        for _ in 0..32 {
            window.press("tab", cx);
            window.render_frame(cx);
            if window.find("filter-all").focused() == Some(true) {
                reached_all = true;
                break;
            }
        }
        assert!(reached_all, "Tab traversal must reach #filter-all segment");

        // Tab to #filter-unread and activate with Space.
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("filter-unread").focused(),
            Some(true),
            "Tab from #filter-all must focus #filter-unread"
        );
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).list_filter),
        ListFilter::Unread,
        "Space on focused #filter-unread must activate Unread filter"
    );
    assert_eq!(
        listed_ids(cx),
        vec!["m-today-uf".to_string(), "m-today-u".to_string()]
    );

    // Tab to #filter-flagged and activate with Enter.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("filter-unread").selected(), Some(true));
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("filter-flagged").focused(),
            Some(true),
            "Tab from #filter-unread must focus #filter-flagged"
        );
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).list_filter),
        ListFilter::Flagged,
        "Enter on focused #filter-flagged must activate Flagged filter"
    );
    assert_eq!(
        listed_ids(cx),
        vec!["m-today-uf".to_string(), "m-old-f".to_string()]
    );

    // Restore All filter and root focus before subsequent sections.
    click_seg(cx, "filter-all");
    in_app(cx, &state, |s, cx| s.focus_root(cx));
    cx.run_until_parked();

    // 1d. Triage omits date headers, while Search on top of Triage DOES show date headers.
    in_app(cx, &state, |s, cx| s.select_mailbox(Folder::Triage, cx));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let headers: Vec<_> = window
            .elements()
            .into_iter()
            .filter(is_date_header_el)
            .collect();
        assert!(
            headers.is_empty(),
            "non-search Triage must omit chronological date headers, found {}",
            headers.len()
        );
    })
    .unwrap();
    assert_eq!(
        cx.read(|cx| message_list.read(cx).prepared_item_index("default/m-old-f")),
        Some(0),
        "Triage lists oldest-first with no leading date headers"
    );

    in_app(cx, &state, |s, cx| {
        s.search_query = "MatchToken".into();
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find(date_header_id("Today")).is_some(),
            "Search while selected_mailbox == Triage must show Today date header"
        );
        assert!(
            window.try_find(date_header_id("Older")).is_some(),
            "Search while selected_mailbox == Triage must show Older date header"
        );
    })
    .unwrap();

    in_app(cx, &state, |s, cx| s.clear_search(cx));
    cx.run_until_parked();

    // 1e. Edge cases: 0-row empty list and 1-row list.
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "mb-empty".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let headers: Vec<_> = window
            .elements()
            .into_iter()
            .filter(is_date_header_el)
            .collect();
        assert!(headers.is_empty(), "empty list must render no date headers");
    })
    .unwrap();
    assert!(
        texts_in(cx, window, "message-list")
            .iter()
            .any(|t| t == "No messages")
    );

    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "mb-one".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(date_header_id("Yesterday")).is_some());
    })
    .unwrap();
    assert_eq!(
        cx.read(|cx| message_list
            .read(cx)
            .prepared_item_index("default/m-single-1")),
        Some(1),
        "1-row list must place its row at index 1 after its date header"
    );

    // 1f. Real overflowing scroll check across 4 date headers + has_more pagination check.
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "mb-overflow".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();

    let scroll_target_key = "default/ov-old-005";
    let scroll_target_id = (
        ElementId::from("row"),
        SharedString::from(scroll_target_key),
    );
    // 8 Today + 8 Yesterday + 8 This week + 5 Older preceding rows = bare row index 29,
    // plus 4 DateHeaders = virtual item index 33.
    assert_eq!(
        cx.read(|cx| message_list.read(cx).prepared_item_index(scroll_target_key)),
        Some(33),
        "ov-old-005 must sit at virtual index 33 (29 preceding rows + 4 date headers)"
    );

    // Verify target row is NOT visible inside #message-list before scrolling.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let list_bounds = window.find("message-list").bounds();
        let visible_before = window.try_find(scroll_target_id.clone()).is_some_and(|el| {
            let b = el.bounds();
            b.top() >= list_bounds.top() && b.bottom() <= list_bounds.bottom()
        });
        assert!(
            !visible_before,
            "ov-old-005 must start outside/unmounted in #message-list before scroll_to_row"
        );
    })
    .unwrap();

    // Trigger scroll_to_row and assert target row is mounted AND fully inside #message-list bounds.
    in_app(cx, &state, |s, cx| s.scroll_to_row(scroll_target_key, cx));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let list_bounds = window.find("message-list").bounds();
        let row_bounds = window
            .try_find(scroll_target_id.clone())
            .expect("ov-old-005 must be mounted after scroll_to_row")
            .bounds();
        assert!(
            row_bounds.top() >= list_bounds.top() && row_bounds.bottom() <= list_bounds.bottom(),
            "ov-old-005 bounds {row_bounds:?} must sit inside #message-list bounds {list_bounds:?}"
        );
    })
    .unwrap();

    // Verify has_more pagination: Load more sits at items.len() and is reachable at bottom.
    assert!(cx.read(|cx| state.read(cx).has_more));
    assert_eq!(
        cx.read(|cx| message_list
            .read(cx)
            .prepared_item_index("default/ov-old-175")),
        Some(PAGE as usize + 4 - 1),
        "last loaded row must sit at items.len() - 1 before trailing Load more"
    );
    cx.update(|cx| message_list.read(cx).scroll_handle().scroll_to_bottom());
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("load-more").is_some(),
            "Load more button must render cleanly at items.len()"
        );
    })
    .unwrap();

    // ── Part 2: Scope-aware list header titles & subtitles (2 accounts: Alpha & Beta) ──
    let mut cfg2 = Config::default();
    cfg2.sync.refresh_minutes = 0;
    cfg2.accounts[0].id = "a".into();
    cfg2.accounts[0].name = "Alpha".into();
    cfg2.accounts[0].email = "a@example.com".into();
    cfg2.add_account(Account::new("b", "b@example.com"))
        .unwrap();
    cfg2.accounts[1].name = "Beta".into();

    let mut ui2 = backend_with(cfg2);
    ui2.ui_test = true;
    ui2.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "a".into(),
                id: "in-a".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 10,
                unread: 4,
            },
            Mailbox {
                account_id: "b".into(),
                id: "in-b".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 6,
                unread: 2,
            },
            Mailbox {
                account_id: "a".into(),
                id: "ao-a".into(),
                name: "AlphaOnly".into(),
                role: None,
                parent_id: None,
                sort_order: 10,
                total: 3,
                unread: 1,
            },
            // Two overlapping "Receipts" mailboxes in account "a" to test multi-member summing.
            Mailbox {
                account_id: "a".into(),
                id: "rcpt-a1".into(),
                name: "Receipts".into(),
                role: None,
                parent_id: None,
                sort_order: 11,
                total: 7,
                unread: 2,
            },
            Mailbox {
                account_id: "a".into(),
                id: "rcpt-a2".into(),
                name: "Receipts".into(),
                role: None,
                parent_id: Some("ao-a".into()),
                sort_order: 12,
                total: 5,
                unread: 3,
            },
            Mailbox {
                account_id: "b".into(),
                id: "rcpt-b1".into(),
                name: "Receipts".into(),
                role: None,
                parent_id: None,
                sort_order: 11,
                total: 4,
                unread: 1,
            },
            Mailbox {
                account_id: "a".into(),
                id: "unsure-a".into(),
                name: "Unsure".into(),
                role: None,
                parent_id: None,
                sort_order: 20,
                total: 3,
                unread: 0,
            },
            Mailbox {
                account_id: "b".into(),
                id: "unsure-b".into(),
                name: "Unsure".into(),
                role: None,
                parent_id: None,
                sort_order: 20,
                total: 2,
                unread: 0,
            },
        ])
        .unwrap();

    let mut emails2 = Vec::new();
    let mut unsure2 = Vec::new();

    // 3 flagged inbox emails in "a", 2 flagged inbox emails in "b" -> Triage totals: 5 (All), 2 (Beta).
    // Also mark 3 in "a" and 2 in "b" as unsure -> Unsure totals: 5 (All), 2 (Beta).
    for i in 0..3u32 {
        let id = format!("a-tr-{i}");
        emails2.push(make_email(
            "a",
            &id,
            local_ts(0, 12, 10 - i, 0),
            "Alpha Sender",
            &format!("needle alpha {i}"),
            "in-a",
            &["$flagged"],
        ));
        unsure2.push(Classified {
            account_id: "a".into(),
            email_id: id,
            tray: "receipts".into(),
            probs: BTreeMap::from([("receipts".into(), 0.51), ("promotional".into(), 0.49)]),
            urgency: 2,
            personal: 0.1,
            action: 0.0,
            unsure: true,
            model: "jev-latest".into(),
            input_tokens: 50,
            classified_at: local_ts(0, 12, 10 - i, 0),
            corrected_tray: None,
            applied: false,
            apply_error: None,
        });
    }
    for i in 0..2u32 {
        let id = format!("b-tr-{i}");
        emails2.push(make_email(
            "b",
            &id,
            local_ts(0, 11, 10 - i, 0),
            "Beta Sender",
            &format!("needle beta {i}"),
            "in-b",
            &["$flagged"],
        ));
        unsure2.push(Classified {
            account_id: "b".into(),
            email_id: id,
            tray: "receipts".into(),
            probs: BTreeMap::from([("receipts".into(), 0.51), ("promotional".into(), 0.49)]),
            urgency: 2,
            personal: 0.1,
            action: 0.0,
            unsure: true,
            model: "jev-latest".into(),
            input_tokens: 50,
            classified_at: local_ts(0, 11, 10 - i, 0),
            corrected_tray: None,
            applied: false,
            apply_error: None,
        });
    }

    ui2.store.upsert_emails(&emails2).unwrap();
    for row in &unsure2 {
        ui2.store.put_classification(row).unwrap();
    }

    let (window2, state2) = setup(ui2, cx);

    let list_texts = |cx: &mut TestAppContext| {
        cx.update_window(window2, |_, window, cx| window.render_frame(cx))
            .unwrap();
        texts_in(cx, window2, "message-list-sheet")
    };

    // 2a. All Accounts on merged Inbox -> "All inboxes" and "16 messages and 6 unread".
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "All inboxes"),
        "expected 'All inboxes' title under All Accounts: {t:?}"
    );
    assert!(
        t.iter().any(|s| s == "16 messages") && t.iter().any(|s| s == "6 unread"),
        "expected combined merged Inbox counts '16 messages and 6 unread': {t:?}"
    );

    // 2b. Scoped to "b" on merged Inbox -> title "Inbox" (NOT "All inboxes", NOT "Beta") and "6 messages and 2 unread".
    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(Some("b".into()), cx)
    });
    cx.run_until_parked();
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "Inbox"),
        "scoped merged Inbox title must be 'Inbox': {t:?}"
    );
    assert!(
        !t.iter().any(|s| s == "All inboxes"),
        "scoped merged Inbox must not show 'All inboxes': {t:?}"
    );
    assert!(
        !t.iter().any(|s| s == "Beta"),
        "scoped merged Inbox must not show account display name as title or row caption: {t:?}"
    );
    assert!(
        t.iter().any(|s| s == "6 messages") && t.iter().any(|s| s == "2 unread"),
        "scoped merged Inbox counts must be '6 messages and 2 unread': {t:?}"
    );

    // 2c. Scoped to "b" on Search ("needle") -> title "Search", subtitle "2 results in Beta".
    in_app(cx, &state2, |s, cx| {
        s.search_query = "needle".into();
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "Search"),
        "scoped search title must be 'Search': {t:?}"
    );
    assert!(
        t.iter().any(|s| s == "2 results in Beta"),
        "scoped search subtitle must be '2 results in Beta': {t:?}"
    );

    in_app(cx, &state2, |s, cx| s.clear_search(cx));
    cx.run_until_parked();

    // 2d. Scoped to "b" on a label group with no member in "b" -> "0 messages and 0 unread".
    in_app(cx, &state2, |s, cx| {
        s.select_mailbox(
            Folder::Merged {
                key: "name:alphaonly".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "AlphaOnly"),
        "group title must be 'AlphaOnly': {t:?}"
    );
    assert!(
        t.iter().any(|s| s == "0 messages") && t.iter().any(|s| s == "0 unread"),
        "group with no member in scoped account must report '0 messages and 0 unread': {t:?}"
    );

    // 2e. Scoped to "a" on merged label group with 2 overlapping mailboxes in "a" -> "12 messages and 5 unread".
    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(Some("a".into()), cx);
        s.select_mailbox(
            Folder::Merged {
                key: "name:receipts".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "Receipts"),
        "group title must be 'Receipts': {t:?}"
    );
    assert!(
        t.iter().any(|s| s == "12 messages") && t.iter().any(|s| s == "5 unread"),
        "scoped merged group with 2 overlapping mailboxes must sum them to '12 messages and 5 unread': {t:?}"
    );

    // 2f. Triage and Unsure headers show scope totals (NOT loaded page length) under All Accounts and Some("b").
    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(None, cx);
        s.select_mailbox(Folder::Triage, cx);
    });
    cx.run_until_parked();
    // Shorten list_limit to 1 so loaded page (1) < total owed (5).
    in_app(cx, &state2, |s, cx| {
        s.list_limit = 1;
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state2.read(cx).emails.len()), 1);
    assert_eq!(cx.read(|cx| state2.read(cx).triage_count_for_scope()), 5);
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "5 to deal with"),
        "All Accounts Triage subtitle must show total 5, not loaded 1: {t:?}"
    );

    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(Some("b".into()), cx);
    });
    cx.run_until_parked();
    in_app(cx, &state2, |s, cx| {
        s.list_limit = 1;
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state2.read(cx).emails.len()), 1);
    assert_eq!(cx.read(|cx| state2.read(cx).triage_count_for_scope()), 2);
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "2 to deal with"),
        "Scoped Beta Triage subtitle must show total 2, not loaded 1: {t:?}"
    );

    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(None, cx);
        s.select_mailbox(Folder::Unsure, cx);
    });
    cx.run_until_parked();
    in_app(cx, &state2, |s, cx| {
        s.list_limit = 1;
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state2.read(cx).emails.len()), 1);
    assert_eq!(cx.read(|cx| state2.read(cx).unsure_count_for_scope()), 5);
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "5 messages to review"),
        "All Accounts Unsure subtitle must show total 5, not loaded 1: {t:?}"
    );

    in_app(cx, &state2, |s, cx| {
        s.set_account_scope(Some("b".into()), cx);
    });
    cx.run_until_parked();
    in_app(cx, &state2, |s, cx| {
        s.list_limit = 1;
        s.reload_list(cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(cx.read(|cx| state2.read(cx).emails.len()), 1);
    assert_eq!(cx.read(|cx| state2.read(cx).unsure_count_for_scope()), 2);
    let t = list_texts(cx);
    assert!(
        t.iter().any(|s| s == "2 messages to review"),
        "Scoped Beta Unsure subtitle must show total 2, not loaded 1: {t:?}"
    );
}
