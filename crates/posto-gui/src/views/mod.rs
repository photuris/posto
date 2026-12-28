//! Shared UI views, sizing constants, and colour helpers.

pub mod composer;
pub mod confirm;
pub mod context_menu;
pub mod input;
pub mod mail_view;
pub mod message_list;
pub mod palette;
pub mod pickers;
pub mod reader;
pub mod settings;
pub mod sidebar;
pub mod text;
pub mod toolbar;

use std::rc::Rc;

use gpui_kit::base::{ResizeHandleContext, ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::{ActiveTheme as _, Theme as KitTheme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Hsla, InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _,
    Pixels, Styled as _, TestSupportExt as _, Window, div, hsla, px,
};

/// Returns the fixed key bindings owned by modal overlays, popup menus, and
/// reader body scrolling.
pub fn layer_bindings() -> Vec<KeyBinding> {
    let mut bindings = confirm::bindings();

    bindings.extend(context_menu::bindings());
    bindings.extend(pickers::bindings());
    bindings.extend(composer::bindings());
    bindings.extend(reader::bindings());
    bindings
}

/// Standard list/sidebar row height in pixels.
pub const ROW: f32 = 32.0;
/// Standard interactive control height in pixels.
pub const CONTROL: f32 = 28.0;
/// Shared header bar height across sidebar, list, and toolbar in pixels.
pub const HEAD: f32 = 44.0;
/// Standard page gutter / section gap in pixels.
pub const GAP: f32 = 16.0;
/// Base UI body text size in pixels.
pub const TEXT: f32 = 14.0;

/// Small corner radius for controls, inputs, and compact rows.
pub const RADIUS_SM: f32 = 6.0;
/// Medium corner radius for message rows, setting rows, menus, and toasts.
pub const RADIUS_MD: f32 = 8.0;
/// Large corner radius for modal surfaces (composer, pickers, dialogs).
pub const RADIUS_LG: f32 = 12.0;
/// Corner radius for inset rounded paper sheets over recessed chrome.
pub const SHEET_RADIUS: f32 = 10.0;
/// Gap in pixels between inset sheets and the outer chrome tray edges.
pub const TRAY_GAP: f32 = 6.0;
/// Tray gutter plus the sheet hairline, shared by the sidebar and scope strip.
pub const SHEET_INSET: f32 = TRAY_GAP + 1.0;
/// Equal top and left margins for the sidebar toggle in window coordinates.
pub const TOGGLE_INSET: f32 = 12.0;

/// Minimum sidebar width in pixels.
pub const SIDEBAR_MIN_WIDTH: f32 = 180.0;
/// Default sidebar width in pixels.
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 184.0;
/// Maximum sidebar width in pixels.
pub const SIDEBAR_MAX_WIDTH: f32 = 480.0;

/// Minimum message list width in pixels.
pub const LIST_MIN_WIDTH: f32 = 240.0;
/// Default message list width in pixels.
pub const LIST_DEFAULT_WIDTH: f32 = 396.0;
/// Maximum message list width in pixels.
pub const LIST_MAX_WIDTH: f32 = 800.0;

/// Minimum reader width in pixels before the sidebar folds away.
pub const READER_MIN_WIDTH: f32 = 360.0;
/// Minimum space for side-by-side mail panes.
pub const MAIL_SPLIT_MIN_WIDTH: f32 = LIST_MIN_WIDTH + READER_MIN_WIDTH;
/// Maximum reading column width in pixels for long-form mail text.
pub const READER_MAX_WIDTH: f32 = 680.0;

/// Settings navigation column width in pixels.
pub const SETTINGS_NAV_WIDTH: f32 = 180.0;
/// Maximum settings content column width in pixels.
pub const SETTINGS_MAX_WIDTH: f32 = 760.0;

/// Picker dialog width in pixels.
pub const PICKER_WIDTH: f32 = 320.0;
/// Command palette dialog width in pixels.
pub const PALETTE_WIDTH: f32 = 440.0;
/// Maximum confirmation dialog width in pixels.
pub const DIALOG_MAX_WIDTH: f32 = 460.0;
/// Minimum context menu width in pixels.
pub const MENU_MIN_WIDTH: f32 = 150.0;
/// Maximum composer overlay width in pixels.
pub const COMPOSER_MAX_WIDTH: f32 = 980.0;
/// Maximum composer overlay height in pixels.
pub const COMPOSER_MAX_HEIGHT: f32 = 720.0;

/// GPUI rounds the tray and border separately at fractional display scales.
fn sheet_inset(window: &Window) -> Pixels {
    window.pixel_snap(px(TRAY_GAP)) + window.pixel_snap(px(1.0))
}

fn sheet_toggle_inset(window: &Window) -> Pixels {
    window.pixel_snap(px(TOGGLE_INSET)) - sheet_inset(window)
}

/// Computes an accent colour for an avatar or label chip from its 0..360 degree
/// `hue`.
#[allow(dead_code)]
pub fn hue_color(hue: u16) -> Hsla {
    hsla(f32::from(hue) / 360.0, 0.55, 0.45, 1.0)
}

/// Contrasting black or white ink painted over a [`hue_color`] avatar fill.
#[allow(dead_code)]
pub fn on_hue_color(hue: u16) -> Hsla {
    crate::theme::on_hsla(hue_color(hue))
}

/// Semantic icon/accent color for a mailbox role from the active theme.
pub fn role_color(role: Option<&str>, theme: &KitTheme) -> Hsla {
    let Some(role) = role.map(str::trim).filter(|s| !s.is_empty()) else {
        return theme.muted_foreground;
    };

    match role.to_ascii_lowercase().as_str() {
        "inbox" => theme.blue,
        "drafts" => theme.magenta,
        "sent" => theme.cyan,
        "archive" => theme.green,
        "junk" => theme.warning,
        "trash" => theme.danger,
        _ => theme.muted_foreground,
    }
}

/// Semantic accent color for a classifier tray key (case-insensitive, trimmed).
///
/// Covers all [`posto_core::config::ClassifyConfig::default`] keys plus common
/// synonyms, falling back to [`categorical_color`] for custom trays and
/// `theme.muted_foreground` for blank input.
pub fn tray_color(tray_key: &str, theme: &KitTheme) -> Hsla {
    let normalized = tray_key.trim().to_lowercase();
    if normalized.is_empty() {
        return theme.muted_foreground;
    }

    match normalized.as_str() {
        "needs_reply" | "action" => theme.primary,
        "personal" | "newsletters" | "reading" => theme.blue,
        "alerts" | "notifications" | "updates" | "social" => theme.cyan,
        "receipts" | "finance" => theme.green,
        "promotional" | "promotions" | "marketing" | "deals" => theme.magenta,
        "spam" | "junk" => theme.danger,
        "unsure" => theme.warning,
        _ => categorical_color(tray_key, theme),
    }
}

/// Six distinct semantic/categorical hues from the active theme, ordered so
/// adjacent accounts and labels separate cleanly without duplicating
/// `theme.primary` when it matches `theme.blue`.
fn categorical_palette(theme: &KitTheme) -> [Hsla; 6] {
    [
        theme.blue,
        theme.magenta,
        theme.yellow,
        theme.green,
        theme.cyan,
        theme.red,
    ]
}

/// Deterministic FNV-1a categorical color chosen from the active theme's
/// 6-hue harmonized palette. Blank inputs return `theme.muted_foreground`.
pub fn categorical_color(key: &str, theme: &KitTheme) -> Hsla {
    let normalized = key.trim().to_lowercase();
    if normalized.is_empty() {
        return theme.muted_foreground;
    }

    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut hash = FNV_OFFSET;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }

    let palette = categorical_palette(theme);

    palette[(hash as usize) % palette.len()]
}

/// Collision-free semantic color for `account_id` based on its position among
/// `enabled_ids`, falling back to [`categorical_color`] when absent.
pub fn account_color(account_id: &str, enabled_ids: &[&str], theme: &KitTheme) -> Hsla {
    let palette = categorical_palette(theme);

    if let Some(pos) = enabled_ids.iter().position(|id| *id == account_id) {
        palette[pos % palette.len()]
    } else {
        categorical_color(account_id, theme)
    }
}

/// Tinted surface, hairline border, and WCAG-verified foreground for a pill,
/// chip, or avatar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillColors {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// Computes the calm hairline border color for inset rounded sheets over the
/// recessed chrome surface.
pub fn sheet_border_color(theme: &KitTheme) -> Hsla {
    crate::theme::mix_hsla(theme.border, 0.72, theme.sidebar)
}

/// Computes softly tinted pill colors from `accent` over `surface` with a
/// foreground guaranteed to reach at least 4.5:1 WCAG AA contrast against `bg`.
/// Uses slightly stronger tints on dark surfaces so colors remain distinct.
pub fn pill_colors(accent: Hsla, surface: Hsla) -> PillColors {
    let dark = crate::theme::relative_luminance(surface) < 0.2;
    let bg = crate::theme::mix_hsla(accent, if dark { 0.22 } else { 0.14 }, surface);
    let border = crate::theme::mix_hsla(accent, if dark { 0.42 } else { 0.32 }, surface);
    let fg = crate::theme::ensure_contrast(accent, bg, 4.5);

    PillColors { bg, border, fg }
}

/// Computes borderless soft chip colors from `accent` over `surface` with a
/// transparent border and a foreground guaranteed to reach at least 4.5:1 WCAG
/// AA contrast against `bg`. Uses a slightly stronger tint on dark surfaces so
/// category and account chips read clearly without harsh borders.
pub fn soft_chip_colors(accent: Hsla, surface: Hsla) -> PillColors {
    let dark = crate::theme::relative_luminance(surface) < 0.2;
    let bg = crate::theme::mix_hsla(accent, if dark { 0.22 } else { 0.14 }, surface);
    let border = Hsla::transparent_black();
    let fg = crate::theme::ensure_contrast(accent, bg, 4.5);

    PillColors { bg, border, fg }
}

/// Returns `(length_px, opacity)` for the primary gutter resize pill across
/// [`ResizeHandleState`] states, or `None` when the handle is at rest.
pub fn gutter_resize_pill(state: ResizeHandleState) -> Option<(f32, f32)> {
    match state {
        ResizeHandleState::Idle => None,
        ResizeHandleState::Hovered => Some((20.0, 0.45)),
        ResizeHandleState::Pressed => Some((28.0, 0.70)),
        ResizeHandleState::Dragging => Some((44.0, 0.95)),
    }
}

/// Builds a [`ResizeHandleRenderer`] for chrome gutters between inset sheets.
///
/// Always returns `Some(...)` (returning `None` in GPUI Base restores the
/// default resting hairline). At rest (`Idle`), renders a transparent 1px line
/// with no pill child; on `Hovered`, `Pressed`, and `Dragging`, mounts a
/// centered primary-tinted pill sized and faded by [`gutter_resize_pill`].
pub fn gutter_resize_handle_appearance(tag: &'static str) -> ResizeHandleRenderer {
    Rc::new(
        move |handle: &ResizeHandleContext, _window: &mut Window, cx: &mut App| {
            let pill = gutter_resize_pill(handle.state());
            let primary = cx.theme().primary;

            Some(
                div()
                    .id((ElementId::from("gutter-resize-line"), tag))
                    .test_support()
                    .flex_none()
                    .w(px(1.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .when_some(pill, move |this, (len, alpha)| {
                        this.child(
                            div()
                                .id((ElementId::from("gutter-resize-pill"), tag))
                                .test_support()
                                .flex_none()
                                .w(px(3.0))
                                .h(px(len))
                                .ml(px(-1.0))
                                .rounded_full()
                                .bg(primary.opacity(alpha)),
                        )
                    })
                    .into_any_element(),
            )
        },
    )
}

/// Computes theme-harmonized avatar colors over the surface behind the avatar.
pub fn avatar_colors(seed: &str, surface: Hsla, theme: &KitTheme) -> PillColors {
    pill_colors(categorical_color(seed, theme), surface)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui_kit::{TestAppContext, WindowAppearance};
    use posto_core::config::ClassifyConfig;
    use posto_core::theme::Theme;

    use super::*;
    use crate::theme::{apply, contrast_ratio};

    #[test]
    fn avatar_ink_contrasts_with_every_hue() {
        for hue in 0..360 {
            let bg = hue_color(hue);
            let fg = on_hue_color(hue);
            let ratio = contrast_ratio(bg, fg);

            assert!(
                ratio >= 4.5,
                "hue {hue}: contrast ratio {ratio:.2} is below 4.5"
            );
        }
    }

    #[gpui_kit::test]
    fn semantic_and_categorical_colors_meet_wcag_across_themes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let omarchy_dark = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#141311".to_string()),
                ("background".to_string(), "#1b1a18".to_string()),
                ("lighter_background".to_string(), "#262421".to_string()),
                ("foreground".to_string(), "#e6e1d6".to_string()),
                ("muted".to_string(), "#9b9486".to_string()),
                ("accent".to_string(), "#CC785C".to_string()),
                ("red".to_string(), "#e06c75".to_string()),
                ("green".to_string(), "#98c379".to_string()),
                ("blue".to_string(), "#61afef".to_string()),
                ("yellow".to_string(), "#e5c07b".to_string()),
                ("magenta".to_string(), "#c678dd".to_string()),
                ("cyan".to_string(), "#56b6c2".to_string()),
            ]),
        };

        let default_trays = ClassifyConfig::default().trays;

        for (label, theme_opt, appearance) in [
            ("kit light", None, WindowAppearance::Light),
            ("kit dark", None, WindowAppearance::Dark),
            ("omarchy dark", Some(&omarchy_dark), WindowAppearance::Dark),
        ] {
            cx.update(|cx| {
                apply(theme_opt, appearance, cx);
                let theme = cx.theme();

                // All 6 standard mailbox roles + blank/unknown fallback.
                assert_eq!(role_color(Some("inbox"), theme), theme.blue, "{label}");
                assert_eq!(role_color(Some("drafts"), theme), theme.magenta, "{label}");
                assert_eq!(role_color(Some("sent"), theme), theme.cyan, "{label}");
                assert_eq!(role_color(Some("archive"), theme), theme.green, "{label}");
                assert_eq!(role_color(Some("junk"), theme), theme.warning, "{label}");
                assert_eq!(role_color(Some("trash"), theme), theme.danger, "{label}");
                for missing in [None, Some(""), Some("   "), Some("other")] {
                    assert_eq!(
                        role_color(missing, theme),
                        theme.muted_foreground,
                        "{label}: expected muted_foreground for role {missing:?}"
                    );
                }

                // Every ClassifyConfig::default() tray key + synonyms + spam/unsure/custom/blank.
                let expected_defaults = [
                    ("needs_reply", theme.primary),
                    ("personal", theme.blue),
                    ("alerts", theme.cyan),
                    ("receipts", theme.green),
                    ("newsletters", theme.blue),
                    ("promotional", theme.magenta),
                    ("social", theme.cyan),
                ];
                assert_eq!(default_trays.len(), expected_defaults.len());
                for (key, expected) in expected_defaults {
                    assert!(default_trays.contains_key(key), "missing default key {key}");
                    assert_eq!(
                        tray_color(key, theme),
                        expected,
                        "{label}: tray_color({key:?})"
                    );
                }
                assert_eq!(
                    tray_color("  PROMOTIONAL ", theme),
                    theme.magenta,
                    "{label}"
                );
                assert_eq!(tray_color("action", theme), theme.primary, "{label}");
                assert_eq!(tray_color("notifications", theme), theme.cyan, "{label}");
                assert_eq!(tray_color("updates", theme), theme.cyan, "{label}");
                assert_eq!(tray_color("finance", theme), theme.green, "{label}");
                assert_eq!(tray_color("reading", theme), theme.blue, "{label}");
                assert_eq!(tray_color("promotions", theme), theme.magenta, "{label}");
                assert_eq!(tray_color("marketing", theme), theme.magenta, "{label}");
                assert_eq!(tray_color("deals", theme), theme.magenta, "{label}");
                assert_eq!(tray_color("spam", theme), theme.danger, "{label}");
                assert_eq!(tray_color("junk", theme), theme.danger, "{label}");
                assert_eq!(tray_color("unsure", theme), theme.warning, "{label}");
                assert_eq!(tray_color("", theme), theme.muted_foreground, "{label}");
                assert_eq!(tray_color("   ", theme), theme.muted_foreground, "{label}");
                assert_eq!(
                    tray_color("bills", theme),
                    categorical_color("bills", theme),
                    "{label}"
                );

                // Categorical edge inputs.
                assert_eq!(
                    categorical_color("", theme),
                    theme.muted_foreground,
                    "{label}"
                );
                assert_eq!(
                    categorical_color("   ", theme),
                    theme.muted_foreground,
                    "{label}"
                );
                assert_eq!(
                    categorical_color("Finance", theme),
                    categorical_color("  finance  ", theme),
                    "{label}"
                );
                assert_eq!(
                    categorical_color("Work", theme),
                    categorical_color("  work  ", theme),
                    "{label}"
                );

                // Pill and avatar WCAG >= 4.5:1 legibility across all hues and seeds.
                for accent in [
                    theme.blue,
                    theme.cyan,
                    theme.green,
                    theme.magenta,
                    theme.yellow,
                    theme.primary,
                    theme.danger,
                    theme.warning,
                    theme.muted_foreground,
                ] {
                    for surface in [theme.background, theme.secondary, theme.sidebar] {
                        let pill = pill_colors(accent, surface);
                        let ratio = contrast_ratio(pill.fg, pill.bg);
                        assert!(
                            ratio >= 4.5,
                            "{label}: pill contrast {ratio:.2} is below 4.5"
                        );
                    }
                }

                for seed in [
                    "",
                    "   ",
                    "alice@example.com",
                    "Work",
                    "Finance",
                    "Newsletters",
                    "Urgent",
                ] {
                    let avatar =
                        avatar_colors(seed, crate::theme::list_sheet_surface(theme), theme);
                    let ratio = contrast_ratio(avatar.fg, avatar.bg);
                    assert!(
                        ratio >= 4.5,
                        "{label}: avatar contrast for {seed:?} is {ratio:.2} (< 4.5)"
                    );
                }
                // Account colors remain distinct across enabled accounts even when
                // `primary` matches `blue` (common in Omarchy dark themes).
                let ids = ["default", "proton", "firefly777"];
                let c0 = account_color("default", &ids, theme);
                let c1 = account_color("proton", &ids, theme);
                let c2 = account_color("firefly777", &ids, theme);
                assert_ne!(c0, c1, "{label}: account 0 and 1 must differ");
                assert_ne!(c1, c2, "{label}: account 1 and 2 must differ");
                assert_ne!(c0, c2, "{label}: account 0 and 2 must differ");
                assert_eq!(
                    account_color("unknown", &ids, theme),
                    categorical_color("unknown", theme),
                    "{label}: unknown account falls back to categorical_color"
                );
            });
        }
    }

    #[gpui_kit::test]
    fn soft_chip_colors_has_transparent_border_and_wcag_aa_contrast(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let omarchy_dark = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#141311".to_string()),
                ("background".to_string(), "#1b1a18".to_string()),
                ("lighter_background".to_string(), "#262421".to_string()),
                ("foreground".to_string(), "#e6e1d6".to_string()),
                ("muted".to_string(), "#9b9486".to_string()),
                ("accent".to_string(), "#CC785C".to_string()),
                ("red".to_string(), "#e06c75".to_string()),
                ("green".to_string(), "#98c379".to_string()),
                ("blue".to_string(), "#61afef".to_string()),
                ("yellow".to_string(), "#e5c07b".to_string()),
                ("magenta".to_string(), "#c678dd".to_string()),
                ("cyan".to_string(), "#56b6c2".to_string()),
            ]),
        };

        for (label, theme_opt, appearance) in [
            ("kit light", None, WindowAppearance::Light),
            ("kit dark", None, WindowAppearance::Dark),
            ("omarchy dark", Some(&omarchy_dark), WindowAppearance::Dark),
        ] {
            cx.update(|cx| {
                apply(theme_opt, appearance, cx);
                let theme = cx.theme();

                for accent in [
                    theme.blue,
                    theme.cyan,
                    theme.green,
                    theme.magenta,
                    theme.yellow,
                    theme.primary,
                    theme.danger,
                    theme.warning,
                    theme.muted_foreground,
                ] {
                    for surface in [theme.background, theme.secondary, theme.sidebar] {
                        let chip = soft_chip_colors(accent, surface);
                        assert_eq!(
                            chip.border.a, 0.0,
                            "{label}: soft_chip_colors border must be transparent"
                        );
                        let ratio = contrast_ratio(chip.fg, chip.bg);
                        assert!(
                            ratio >= 4.5,
                            "{label}: soft_chip_colors contrast {ratio:.2} is below 4.5"
                        );
                    }
                }
            });
        }
    }

    #[gpui_kit::test]
    fn gutter_resize_pill_covers_all_four_states(cx: &mut TestAppContext) {
        use gpui_kit::component::resizable::{h_resizable, resizable_panel};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Context, Modifiers, MouseButton, Render, point};

        assert_eq!(gutter_resize_pill(ResizeHandleState::Idle), None);
        assert_eq!(
            gutter_resize_pill(ResizeHandleState::Hovered),
            Some((20.0, 0.45))
        );
        assert_eq!(
            gutter_resize_pill(ResizeHandleState::Pressed),
            Some((28.0, 0.70))
        );
        assert_eq!(
            gutter_resize_pill(ResizeHandleState::Dragging),
            Some((44.0, 0.95))
        );

        cx.update(gpui_kit::init);

        struct GutterHarness;

        impl Render for GutterHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().relative().w(px(400.0)).h(px(100.0)).child(
                    h_resizable("test-gutter")
                        .with_handle_appearance(gutter_resize_handle_appearance("test"))
                        .child(
                            resizable_panel()
                                .size(px(150.0))
                                .child(div().id("left-pane").test_support().size_full()),
                        )
                        .child(
                            resizable_panel()
                                .size(px(250.0))
                                .child(div().id("right-pane").test_support().size_full()),
                        ),
                )
            }
        }

        let (_view, visual_cx) = cx.add_window_view(|_, _| GutterHarness);

        // Render two frames so GPUI Base finishes initial panel layout.
        visual_cx.update(|window, cx| window.render_frame(cx));
        visual_cx.update(|window, cx| window.render_frame(cx));

        let line_id = (ElementId::from("gutter-resize-line"), "test");
        let pill_id = (ElementId::from("gutter-resize-pill"), "test");

        // 1. Idle: line MUST be mounted (returns Some at Idle), pill MUST NOT be mounted.
        let handle_point = visual_cx.update(|window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find(line_id.clone()).is_some(),
                "gutter-resize-line must be mounted at Idle so GPUI Base does not draw its default hairline"
            );
            assert!(
                window.try_find(pill_id.clone()).is_none(),
                "gutter-resize-pill must not be mounted at Idle"
            );
            let right_bounds = window.find("right-pane").bounds();
            point(right_bounds.left() - px(1.0), right_bounds.center().y)
        });

        // 2. Hovered: move pointer onto handle -> pill mounts with height 20px (±0.5px).
        visual_cx.simulate_mouse_move(handle_point, None, Modifiers::default());
        visual_cx.update(|window, cx| {
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .expect("gutter-resize-pill must be mounted on Hovered");
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 20.0).abs() <= 0.5,
                "Hovered pill height expected 20.0px (±0.5px), got {h}px"
            );
        });

        // 3. Pressed: mouse down on handle -> pill height 28px (±0.5px).
        visual_cx.simulate_mouse_down(handle_point, MouseButton::Left, Modifiers::default());
        visual_cx.update(|window, cx| {
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .expect("gutter-resize-pill must be mounted on Pressed");
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 28.0).abs() <= 0.5,
                "Pressed pill height expected 28.0px (±0.5px), got {h}px"
            );
        });

        // 4. Dragging: move pointer while holding left button -> pill height 44px (±0.5px).
        let drag_point = point(handle_point.x + px(40.0), handle_point.y);
        visual_cx.simulate_mouse_move(drag_point, Some(MouseButton::Left), Modifiers::default());
        visual_cx.update(|window, cx| {
            window.render_frame(cx);
            let pill = window
                .try_find(pill_id.clone())
                .expect("gutter-resize-pill must be mounted on Dragging");
            let h = pill.bounds().size.height.as_f32();
            assert!(
                (h - 44.0).abs() <= 0.5,
                "Dragging pill height expected 44.0px (±0.5px), got {h}px"
            );
        });

        // Release pointer after checking all four states.
        visual_cx.simulate_mouse_up(drag_point, MouseButton::Left, Modifiers::default());
    }
}
