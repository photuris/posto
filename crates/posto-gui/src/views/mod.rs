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

use gpui_kit::{Hsla, KeyBinding, component::Theme as KitTheme, hsla};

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
pub const ROW: f32 = 28.0;
/// Standard interactive control height in pixels.
pub const CONTROL: f32 = 32.0;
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

/// Minimum sidebar width in pixels.
pub const SIDEBAR_MIN_WIDTH: f32 = 180.0;
/// Default sidebar width in pixels.
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 220.0;
/// Maximum sidebar width in pixels.
pub const SIDEBAR_MAX_WIDTH: f32 = 480.0;

/// Minimum message list width in pixels.
pub const LIST_MIN_WIDTH: f32 = 240.0;
/// Default message list width in pixels.
pub const LIST_DEFAULT_WIDTH: f32 = 360.0;
/// Maximum message list width in pixels.
pub const LIST_MAX_WIDTH: f32 = 800.0;

/// Minimum reader width in pixels before the sidebar folds away.
pub const READER_MIN_WIDTH: f32 = 360.0;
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

    let palette = [
        theme.blue,
        theme.cyan,
        theme.green,
        theme.magenta,
        theme.yellow,
        theme.primary,
    ];

    palette[(hash as usize) % palette.len()]
}

/// Tinted surface, hairline border, and WCAG-verified foreground for a pill,
/// chip, or avatar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillColors {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// Computes softly tinted pill colors from `accent` over `surface` with a
/// foreground guaranteed to reach at least 4.5:1 WCAG AA contrast against `bg`.
pub fn pill_colors(accent: Hsla, surface: Hsla) -> PillColors {
    let bg = crate::theme::mix_hsla(accent, 0.14, surface);
    let border = crate::theme::mix_hsla(accent, 0.32, surface);
    let fg = crate::theme::ensure_contrast(accent, bg, 4.5);

    PillColors { bg, border, fg }
}

/// Computes theme-harmonized avatar colors for `seed` over the active canvas
/// background.
pub fn avatar_colors(seed: &str, theme: &KitTheme) -> PillColors {
    pill_colors(categorical_color(seed, theme), theme.background)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui_kit::component::ActiveTheme as _;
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
                    let avatar = avatar_colors(seed, theme);
                    let ratio = contrast_ratio(avatar.fg, avatar.bg);
                    assert!(
                        ratio >= 4.5,
                        "{label}: avatar contrast for {seed:?} is {ratio:.2} (< 4.5)"
                    );
                }
            });
        }
    }
}
