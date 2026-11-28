//! Shell layout, keybinding context, focus net, and theme UI tests.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use gpui_kit::component::{ActiveTheme as _, try_parse_color};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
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
