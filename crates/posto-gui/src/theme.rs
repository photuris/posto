//! GPUI Kit token mapping and theme application over [`posto_core::theme::Theme`].

use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::{
    App, Hsla, Rgba, SharedString, WindowAppearance,
    component::{Theme as KitTheme, ThemeMode, ThemeRegistry, try_parse_color},
    px,
};
use posto_core::theme::Theme;

/// Maps Omarchy `colors.toml` keys onto GPUI Kit `ThemeConfig` dot-notation
/// color tokens. Pass the resulting map into a `ThemeConfig` (or apply onto
/// `gpui_kit::component::Theme` on the foreground thread). Omarchy themes do
/// not ship separate `border` / `input` tokens; derive those from `foreground`
/// and `background` when applying the theme, holding control boundaries
/// (`input`) to at least 3:1 contrast in both modes.
pub fn gpui_tokens(t: &Theme) -> BTreeMap<&'static str, String> {
    let mut out = BTreeMap::new();
    let get = |keys: &[&str]| -> Option<&str> {
        keys.iter()
            .find_map(|k| t.colors.get(*k).map(String::as_str))
    };

    if let Some(bg) = get(&["background"]) {
        out.insert("background", bg.to_string());
    }

    if let Some(chrome) = get(&["dark_background", "background"]) {
        out.insert("sidebar", chrome.to_string());
    }

    if let Some(raised) = get(&["lighter_background", "background"]) {
        out.insert("secondary", raised.to_string());
    }

    if let Some(fg) = get(&["foreground"]) {
        out.insert("foreground", fg.to_string());
    }

    if let Some(muted) = get(&["muted", "color8"]) {
        out.insert("muted.foreground", muted.to_string());
    }

    if let Some(sel) = get(&["selection", "selection_background"]) {
        out.insert("list.active", sel.to_string());
    }

    if let Some(accent) = get(&["accent"]) {
        out.insert("accent", accent.to_string());
        out.insert("primary.background", accent.to_string());
        out.insert("ring", accent.to_string());

        if let Some(on) = on_color(accent) {
            out.insert("primary.foreground", on.to_string());
        }
    }

    if let Some(ok) = get(&["green", "color2"]) {
        out.insert("success", ok.to_string());
    }

    if let Some(warn) = get(&["yellow", "color3"]) {
        out.insert("warning", warn.to_string());
    }

    if let Some(err) = get(&["red", "color1"]) {
        out.insert("danger", err.to_string());
    }

    if let Some(info) = get(&["blue", "color4"]) {
        out.insert("info", info.to_string());
    }

    out
}

/// `#000000` or `#ffffff`, whichever contrasts more with `hex` (`#rrggbb`);
/// `None` when `hex` is not that shape. Uses the WCAG relative luminance
/// with the 0.179 crossover, where black and white contrast equally.
pub fn on_color(hex: &str) -> Option<&'static str> {
    // The channel slices below index bytes, so a multi-byte character must
    // be refused here and not split there.
    if !is_hex6(hex) {
        return None;
    }

    let hex = &hex[1..];

    let channel = |i: usize| -> Option<f64> {
        let c = f64::from(u8::from_str_radix(&hex[i..i + 2], 16).ok()?) / 255.0;

        Some(if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        })
    };
    let luminance = 0.2126 * channel(0)? + 0.7152 * channel(2)? + 0.0722 * channel(4)?;

    Some(if luminance > 0.179 {
        "#000000"
    } else {
        "#ffffff"
    })
}

/// Whether `value` is `#` followed by exactly six ASCII hex digits.
fn is_hex6(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Extracts the rounded 8-bit sRGB channels of `color`.
fn hsla_to_rgb8(color: Hsla) -> (u8, u8, u8) {
    let rgb = color.to_rgb();
    let byte = |c: f32| (f64::from(c) * 255.0).round().clamp(0.0, 255.0) as u8;

    (byte(rgb.r), byte(rgb.g), byte(rgb.b))
}

/// Mixes `a` and `b` per 0..=255 sRGB channel: `a * p + b * (1 - p)`,
/// rounded to the nearest whole number, with alpha 1.
fn mix(a: Hsla, p: f64, b: Hsla) -> Hsla {
    let (ar, ag, ab) = hsla_to_rgb8(a);
    let (br, bg, bb) = hsla_to_rgb8(b);
    let blend = |ca: u8, cb: u8| {
        let mixed = (f64::from(ca) * p + f64::from(cb) * (1.0 - p)).round() as u8;

        f32::from(mixed) / 255.0
    };

    Rgba {
        r: blend(ar, br),
        g: blend(ag, bg),
        b: blend(ab, bb),
        a: 1.0,
    }
    .into()
}

/// WCAG relative luminance of `color`.
fn relative_luminance(color: Hsla) -> f64 {
    let (r, g, b) = hsla_to_rgb8(color);
    let linear = |channel: u8| -> f64 {
        let c = f64::from(channel) / 255.0;

        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };

    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// Black or white ink, whichever contrasts more with `bg` by WCAG relative
/// luminance (delegating to [`on_color`]).
pub(crate) fn on_hsla(bg: Hsla) -> Hsla {
    let (r, g, b) = hsla_to_rgb8(bg);
    let hex = format!("#{r:02x}{g:02x}{b:02x}");

    match on_color(&hex) {
        Some("#000000") => Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 1.0,
        },
        _ => Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        },
    }
}

/// WCAG contrast ratio between `a` and `b`.
pub(crate) fn contrast_ratio(a: Hsla, b: Hsla) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };

    (hi + 0.05) / (lo + 0.05)
}

/// Applies `theme` (when present) or the kit's default theme for `appearance`
/// onto GPUI Kit's global theme, deriving hairline `border` and 3:1 contrast
/// `input` edges and setting the 14 px font size and 8 px radius.
pub fn apply(theme: Option<&Theme>, appearance: WindowAppearance, cx: &mut App) {
    let mode = match theme {
        Some(t) if t.mode == "dark" => ThemeMode::Dark,
        Some(_) => ThemeMode::Light,
        None => ThemeMode::from(appearance),
    };
    let default_config = if mode.is_dark() {
        ThemeRegistry::global(cx).default_dark_theme().clone()
    } else {
        ThemeRegistry::global(cx).default_light_theme().clone()
    };
    let (config, list_active) = match theme {
        Some(t) => {
            let clean = Theme {
                mode: t.mode.clone(),
                colors: t
                    .colors
                    .iter()
                    .filter(|(_, v)| is_hex6(v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            };
            let tokens = gpui_tokens(&clean);
            let mut config = (*default_config).clone();

            config.mode = mode;

            for (key, value) in &tokens {
                let value = Some(SharedString::from(value.clone()));

                match *key {
                    "background" => config.colors.background = value,
                    "foreground" => config.colors.foreground = value,
                    "muted.foreground" => {
                        config.colors.muted_foreground = value;
                    }
                    "primary.background" => config.colors.primary = value,
                    "primary.foreground" => {
                        config.colors.primary_foreground = value;
                    }
                    "ring" => config.colors.ring = value,
                    "sidebar" => config.colors.sidebar = value,
                    "secondary" => config.colors.secondary = value,
                    "accent" => config.colors.accent = value,
                    "list.active" => config.colors.list_active = value,
                    "success" => config.colors.success = value,
                    "warning" => config.colors.warning = value,
                    "danger" => config.colors.danger = value,
                    "info" => config.colors.info = value,
                    other => {
                        debug_assert!(false, "unmapped gpui token: {other}");
                    }
                }
            }

            let list_active = tokens.get("list.active").cloned();

            (Rc::new(config), list_active)
        }
        None => (Rc::new((*default_config).clone()), None),
    };

    KitTheme::update(cx, |kit| {
        kit.apply_config(&config);

        if let Some(sel) = list_active
            && let Ok(color) = try_parse_color(&sel)
        {
            kit.list_active = color;
            kit.tokens.list_active = color.into();
        }

        let bg = kit.background;
        let fg = kit.foreground;
        let border = mix(fg, 0.14, bg);
        let mut input = mix(fg, 1.0, bg);

        for step in 1..=100 {
            let candidate = mix(fg, f64::from(step) / 100.0, bg);

            if contrast_ratio(candidate, bg) >= 3.0 {
                input = candidate;
                break;
            }
        }

        kit.border = border;
        kit.tokens.border = border.into();
        kit.input = input;
        kit.tokens.input = input.into();
        kit.font_size = px(14.);
        kit.radius = px(8.);
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use gpui_kit::component::ActiveTheme as _;
    use posto_core::theme::detect_at;

    use super::*;

    #[test]
    fn gpui_tokens_from_toml() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colors.toml");

        std::fs::write(
            &path,
            "mode = \"dark\"\naccent = \"#CC785C\"\ndark_background = \"#141311\"\nbackground = \"#1b1a18\"\nsize = 3\n",
        )
        .unwrap();

        let theme = detect_at(&path).unwrap();

        assert_eq!(theme.colors.len(), 3, "non-string values are ignored");

        let tokens = gpui_tokens(&theme);

        assert_eq!(
            tokens.get("background").map(String::as_str),
            Some("#1b1a18")
        );
        assert_eq!(tokens.get("sidebar").map(String::as_str), Some("#141311"));
        assert_eq!(
            tokens.get("primary.background").map(String::as_str),
            Some("#CC785C")
        );
        assert_eq!(
            tokens.get("primary.foreground").map(String::as_str),
            Some("#000000")
        );
    }

    #[test]
    fn on_color_picks_black_for_light_accents() {
        assert_eq!(on_color("#CC785C"), Some("#000000"));
        assert_eq!(on_color("#1e66f5"), Some("#ffffff"));
        assert_eq!(on_color("#f9e2af"), Some("#000000"));
        assert_eq!(on_color("#000000"), Some("#ffffff"));
        assert_eq!(on_color("#ffffff"), Some("#000000"));
        assert_eq!(on_color("CC785C"), None);
        assert_eq!(on_color("#fff"), None);
        assert_eq!(on_color("#zzzzzz"), None);
        // Six bytes after `#`, but not six ASCII characters.
        assert_eq!(on_color("#a\u{e9}\u{e9}a"), None);
    }

    #[gpui_kit::test]
    fn input_edge_meets_three_to_one_on_kit_defaults(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let omarchy = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("background".to_string(), "#1a1b26".to_string()),
                ("foreground".to_string(), "#a9b1d6".to_string()),
            ]),
        };

        for (label, theme, appearance) in [
            ("kit light", None, WindowAppearance::Light),
            ("kit dark", None, WindowAppearance::Dark),
            ("omarchy dark", Some(&omarchy), WindowAppearance::Dark),
        ] {
            cx.update(|cx| {
                apply(theme, appearance, cx);
                let kit = cx.theme();
                let ratio = contrast_ratio(kit.input, kit.background);

                assert!(
                    ratio >= 3.0,
                    "{label}: input/background contrast ratio {ratio:.2} is below 3.0"
                );
            });
        }
    }
}
