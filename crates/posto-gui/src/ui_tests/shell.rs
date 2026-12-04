//! Shell layout, keybinding context, focus net, and theme UI tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::Root;
use gpui_kit::component::{ActiveTheme as _, try_parse_color};
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Point, SharedString, TestAppContext, px,
    size,
};
use posto_core::config::Config;
use posto_core::store::{Address, EmailSummary, Mailbox};
use posto_core::theme::Theme;

use crate::app::{AppState, PAGE, Shell};
use crate::selection::Click;
use crate::ui_tests::{WAIT, backend_with, in_app, setup, setup_with_theme_path, value_of};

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
        window.click("search", cx);
        assert_eq!(window.find("search").focused(), Some(true));
        window.press("j", cx);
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

    assert_eq!(cx.read(|cx| state.read(cx).sidebar_width), 220);
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 360);
    assert_eq!(pane_widths(cx), (220, 360));

    // Drag the sidebar divider right by 50 px: only sidebar_width changes and saves.
    drag_handle(cx, 0, 50.0);

    let after_sidebar_right = cx.read(|cx| state.read(cx).sidebar_width);

    assert!(
        (268..=272).contains(&after_sidebar_right),
        "sidebar_width after +50 px drag: {after_sidebar_right}"
    );
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 360);
    assert_eq!(pane_widths(cx), (after_sidebar_right, 360));
    assert_eq!(saved.borrow().len(), 1);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_right
    );
    assert_eq!(saved.borrow().last().unwrap().ui.list_width, 360);

    // Drag the sidebar divider left by 30 px: only sidebar_width changes and saves.
    drag_handle(cx, 0, -30.0);

    let after_sidebar_left = cx.read(|cx| state.read(cx).sidebar_width);

    assert!(
        (238..=242).contains(&after_sidebar_left),
        "sidebar_width after -30 px drag: {after_sidebar_left}"
    );
    assert_eq!(cx.read(|cx| state.read(cx).list_width), 360);
    assert_eq!(pane_widths(cx), (after_sidebar_left, 360));
    assert_eq!(saved.borrow().len(), 2);
    assert_eq!(
        saved.borrow().last().unwrap().ui.sidebar_width,
        after_sidebar_left
    );
    assert_eq!(saved.borrow().last().unwrap().ui.list_width, 360);

    // Drag the message-list divider right by 50 px: only list_width changes and saves.
    drag_handle(cx, 1, 50.0);

    let after_list_right = cx.read(|cx| state.read(cx).list_width);

    assert!(
        (408..=412).contains(&after_list_right),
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
        (378..=382).contains(&after_list_left),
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
    let narrow_bounds = cx
        .update_window(window, |_, window, cx| {
            window.resize(size(px(760.0), px(900.0)));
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
