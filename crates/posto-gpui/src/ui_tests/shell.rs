//! Shell layout, keybinding context, focus net, and theme UI tests.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::{ActiveTheme as _, try_parse_color};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Point, TestAppContext, px};
use posto_core::config::Config;
use posto_core::theme::Theme;

use crate::app::AppState;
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
