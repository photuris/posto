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

    if let Some(chrome) = get(&["dark_background", "darker_background", "background"]) {
        out.insert("sidebar", chrome.to_string());
    }

    if let Some(raised) = get(&["lighter_background", "background"]) {
        out.insert("secondary", raised.to_string());
        out.insert("popover", raised.to_string());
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
        out.insert("primary.background", accent.to_string());
        out.insert("ring", accent.to_string());
        out.insert("sidebar.primary.background", accent.to_string());

        if let Some(on) = on_color(accent) {
            out.insert("primary.foreground", on.to_string());
            out.insert("sidebar.primary.foreground", on.to_string());
        }
    }

    if let Some(link) = get(&["blue", "color4", "accent"]) {
        out.insert("link", link.to_string());
    }

    if let Some(ok) = get(&["green", "color2"]) {
        out.insert("success", ok.to_string());
        if let Some(on) = on_color(ok) {
            out.insert("success.foreground", on.to_string());
        }
    }

    if let Some(warn) = get(&["yellow", "orange", "color3"]) {
        out.insert("warning", warn.to_string());
        if let Some(on) = on_color(warn) {
            out.insert("warning.foreground", on.to_string());
        }
    }

    if let Some(err) = get(&["red", "color1"]) {
        out.insert("danger", err.to_string());
        if let Some(on) = on_color(err) {
            out.insert("danger.foreground", on.to_string());
        }
    }

    if let Some(info) = get(&["blue", "color4"]) {
        out.insert("info", info.to_string());
        if let Some(on) = on_color(info) {
            out.insert("info.foreground", on.to_string());
        }
    }

    if let Some(c1) = get(&["blue", "color4"]) {
        out.insert("chart.1", c1.to_string());
    }

    if let Some(c2) = get(&["cyan", "color6"]) {
        out.insert("chart.2", c2.to_string());
    }

    if let Some(c3) = get(&["green", "color2"]) {
        out.insert("chart.3", c3.to_string());
    }

    if let Some(c4) = get(&["magenta", "color5"]) {
        out.insert("chart.4", c4.to_string());
    }

    if let Some(c5) = get(&["yellow", "color3"]) {
        out.insert("chart.5", c5.to_string());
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
pub(crate) fn mix_hsla(a: Hsla, p: f64, b: Hsla) -> Hsla {
    let p = p.clamp(0.0, 1.0);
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

/// Keep dark sheets above the chrome even when a theme supplies a brighter sidebar.
pub(crate) fn list_sheet_surface(theme: &KitTheme) -> Hsla {
    if !theme.is_dark() {
        return mix_hsla(theme.sidebar, 0.45, theme.background);
    }

    let list = mix_hsla(theme.secondary, 0.32, theme.background);
    if relative_luminance(list) > relative_luminance(theme.sidebar) {
        list
    } else {
        mix_hsla(theme.secondary, 0.35, theme.sidebar)
    }
}

/// The reading canvas and active filter sit one step above the message list.
pub(crate) fn reader_sheet_surface(theme: &KitTheme) -> Hsla {
    if !theme.is_dark() {
        return theme.background;
    }

    let reader = mix_hsla(theme.secondary, 0.64, theme.background);
    if relative_luminance(reader) > relative_luminance(list_sheet_surface(theme)) {
        reader
    } else {
        mix_hsla(theme.secondary, 0.65, theme.sidebar)
    }
}

/// Adjusts `fg` toward the most contrasting monochrome ink across `surfaces` in
/// 2% steps until its WCAG contrast ratio against every surface in `surfaces`
/// is at least `target`. Returns `fg` unchanged when `surfaces` is empty,
/// `target <= 1.0`, or `fg` already satisfies `target` on every surface.
pub(crate) fn ensure_contrast_on(fg: Hsla, surfaces: &[Hsla], target: f64) -> Hsla {
    if surfaces.is_empty()
        || target <= 1.0
        || target.is_nan()
        || surfaces.iter().all(|&s| contrast_ratio(fg, s) >= target)
    {
        return fg;
    }

    let black = Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 1.0,
    };
    let white = Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: 1.0,
    };
    let min_contrast = |ink: Hsla| {
        surfaces
            .iter()
            .map(|&s| contrast_ratio(ink, s))
            .fold(f64::INFINITY, f64::min)
    };
    let ink = if min_contrast(black) > min_contrast(white) {
        black
    } else {
        white
    };

    for step in 1..=50 {
        let candidate = mix_hsla(ink, f64::from(step) * 0.02, fg);
        if surfaces
            .iter()
            .all(|&s| contrast_ratio(candidate, s) >= target)
        {
            return candidate;
        }
    }

    ink
}

/// Adjusts `fg` toward `on_hsla(bg)` in 2% steps until its WCAG contrast ratio
/// against `bg` is at least `target`. Returns `fg` unchanged when
/// `target <= 1.0` or `fg` already satisfies `target`.
pub(crate) fn ensure_contrast(fg: Hsla, bg: Hsla, target: f64) -> Hsla {
    ensure_contrast_on(fg, &[bg], target)
}

/// WCAG relative luminance of `color`.
pub(crate) fn relative_luminance(color: Hsla) -> f64 {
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

/// Base ANSI hue overrides parsed from an Omarchy theme.
#[derive(Default)]
struct BaseHues {
    red: Option<Hsla>,
    green: Option<Hsla>,
    blue: Option<Hsla>,
    yellow: Option<Hsla>,
    magenta: Option<Hsla>,
    cyan: Option<Hsla>,
}

impl BaseHues {
    fn from_theme(t: &Theme) -> Self {
        let parse = |keys: &[&str]| -> Option<Hsla> {
            keys.iter()
                .find_map(|k| t.colors.get(*k))
                .and_then(|hex| try_parse_color(hex).ok())
        };

        Self {
            red: parse(&["red", "color1"]),
            green: parse(&["green", "color2"]),
            blue: parse(&["blue", "color4"]),
            yellow: parse(&["yellow", "color3"]),
            magenta: parse(&["magenta", "color5"]),
            cyan: parse(&["cyan", "color6"]),
        }
    }
}

/// Applies `theme` (when present) or the kit's default theme for `appearance`
/// onto GPUI Kit's global theme, mapping the full semantic palette, ensuring
/// 3-step surface elevation, WCAG link contrast, hairline `border`, 3:1 `input`
/// edges, and 14 px font size / 8 px radius.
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
    let is_custom = theme.is_some();
    let (config, list_active, base_hues) = match theme {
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
            let base_hues = BaseHues::from_theme(&clean);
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
                    "sidebar.primary.background" => {
                        config.colors.sidebar_primary = value;
                    }
                    "sidebar.primary.foreground" => {
                        config.colors.sidebar_primary_foreground = value;
                    }
                    "secondary" => config.colors.secondary = value,
                    "popover" => config.colors.popover = value,
                    "list.active" => config.colors.list_active = value,
                    "link" => config.colors.link = value,
                    "success" => config.colors.success = value,
                    "success.foreground" => {
                        config.colors.success_foreground = value;
                    }
                    "warning" => config.colors.warning = value,
                    "warning.foreground" => {
                        config.colors.warning_foreground = value;
                    }
                    "danger" => config.colors.danger = value,
                    "danger.foreground" => {
                        config.colors.danger_foreground = value;
                    }
                    "info" => config.colors.info = value,
                    "info.foreground" => {
                        config.colors.info_foreground = value;
                    }
                    "chart.1" => config.colors.chart_1 = value,
                    "chart.2" => config.colors.chart_2 = value,
                    "chart.3" => config.colors.chart_3 = value,
                    "chart.4" => config.colors.chart_4 = value,
                    "chart.5" => config.colors.chart_5 = value,
                    other => {
                        debug_assert!(false, "unmapped gpui token: {other}");
                    }
                }
            }

            let list_active = tokens.get("list.active").cloned();

            (Rc::new(config), list_active, base_hues)
        }
        None => (
            Rc::new((*default_config).clone()),
            None,
            BaseHues::default(),
        ),
    };

    KitTheme::update(cx, |kit| {
        kit.apply_config(&config);

        // Preserve GPUI Kit's default semantic palette hues when an Omarchy
        // theme ships near-monochrome ANSI slots (saturation < 0.08), so
        // account pills, labels, role icons, and avatars stay visually
        // distinguishable even on monochrome themes.
        const MIN_CHROMA: f32 = 0.08;
        if let Some(c) = base_hues.red.filter(|c| c.s >= MIN_CHROMA) {
            kit.red = c;
            kit.tokens.red = c.into();
        }
        if let Some(c) = base_hues.green.filter(|c| c.s >= MIN_CHROMA) {
            kit.green = c;
            kit.tokens.green = c.into();
        }
        if let Some(c) = base_hues.blue.filter(|c| c.s >= MIN_CHROMA) {
            kit.blue = c;
            kit.tokens.blue = c.into();
        }
        if let Some(c) = base_hues.yellow.filter(|c| c.s >= MIN_CHROMA) {
            kit.yellow = c;
            kit.tokens.yellow = c.into();
        }
        if let Some(c) = base_hues.magenta.filter(|c| c.s >= MIN_CHROMA) {
            kit.magenta = c;
            kit.tokens.magenta = c.into();
        }
        if let Some(c) = base_hues.cyan.filter(|c| c.s >= MIN_CHROMA) {
            kit.cyan = c;
            kit.tokens.cyan = c.into();
        }

        let bg = kit.background;
        let fg = kit.foreground;
        let black = Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.0,
            a: 1.0,
        };
        let white = Hsla {
            h: 0.0,
            s: 0.0,
            l: 1.0,
            a: 1.0,
        };

        // 3-step surface hierarchy: ensure sidebar (recessed chrome) and
        // secondary (raised surface) step visibly off background.
        if kit.sidebar == bg {
            let target = if kit.is_dark() { black } else { fg };
            let candidate = mix_hsla(target, if kit.is_dark() { 0.25 } else { 0.04 }, bg);
            let sidebar = if candidate != bg {
                candidate
            } else {
                mix_hsla(on_hsla(bg), 0.04, bg)
            };
            kit.sidebar = sidebar;
            kit.tokens.sidebar = sidebar.into();
        }

        if kit.secondary == bg {
            let candidate = if kit.is_dark() {
                mix_hsla(fg, 0.08, bg)
            } else {
                let lighter = mix_hsla(white, 0.06, bg);
                if lighter != bg {
                    lighter
                } else {
                    mix_hsla(fg, 0.06, bg)
                }
            };
            let secondary = if candidate != bg {
                candidate
            } else {
                mix_hsla(on_hsla(bg), 0.06, bg)
            };
            kit.secondary = secondary;
            kit.tokens.secondary = secondary.into();
        }

        if kit.popover == bg {
            kit.popover = kit.secondary;
            kit.tokens.popover = kit.secondary.into();
        }

        if is_custom {
            let muted = mix_hsla(fg, 0.08, bg);
            kit.muted = muted;
            kit.tokens.muted = muted.into();
            kit.skeleton = muted;
            kit.tokens.skeleton = muted.into();

            // GPUI Kit `accent` is a subtle hover surface fill, not the brand fill.
            let hover = mix_hsla(fg, 0.08, bg);
            kit.accent = hover;
            kit.tokens.accent = hover.into();
            kit.accent_foreground = fg;
            kit.tokens.accent_foreground = fg.into();
            kit.list_hover = hover;
            kit.tokens.list_hover = hover.into();
            kit.table_hover = hover;
            kit.tokens.table_hover = hover.into();
            kit.sidebar_accent = hover;
            kit.tokens.sidebar_accent = hover.into();
            kit.sidebar_accent_foreground = fg;
            kit.tokens.sidebar_accent_foreground = fg.into();
            kit.sidebar_foreground = fg;
            kit.tokens.sidebar_foreground = fg.into();
            kit.secondary_foreground = fg;
            kit.tokens.secondary_foreground = fg.into();
            kit.popover_foreground = fg;
            kit.tokens.popover_foreground = fg.into();

            let active = match list_active.and_then(|sel| try_parse_color(&sel).ok()) {
                Some(color) if contrast_ratio(color, bg) > 2.0 => mix_hsla(color, 0.22, bg),
                Some(color) => color,
                None => mix_hsla(kit.primary, 0.14, bg),
            };
            kit.list_active = active;
            kit.tokens.list_active = active.into();
        }

        let link = ensure_contrast_on(kit.link, &[bg, kit.secondary], 4.5);
        kit.link = link;
        kit.tokens.link = link.into();
        kit.link_active = link;
        kit.tokens.link_active = link.into();
        kit.link_hover = link;
        kit.tokens.link_hover = link.into();

        let border = mix_hsla(fg, 0.14, bg);
        let mut input = mix_hsla(fg, 1.0, bg);

        for step in 1..=100 {
            let candidate = mix_hsla(fg, f64::from(step) / 100.0, bg);

            if contrast_ratio(candidate, bg) >= 3.0 {
                input = candidate;
                break;
            }
        }

        kit.border = border;
        kit.tokens.border = border.into();
        kit.sidebar_border = border;
        kit.tokens.sidebar_border = border.into();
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
        assert_eq!(tokens.get("accent"), None);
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

    #[gpui_kit::test]
    fn omarchy_semantic_palette_and_surface_elevation_applied(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let full_dark = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#141311".to_string()),
                ("background".to_string(), "#1b1a18".to_string()),
                ("lighter_background".to_string(), "#262421".to_string()),
                ("foreground".to_string(), "#e6e1d6".to_string()),
                ("muted".to_string(), "#9b9486".to_string()),
                ("accent".to_string(), "#CC785C".to_string()),
                ("selection".to_string(), "#3d332c".to_string()),
                ("red".to_string(), "#e06c75".to_string()),
                ("green".to_string(), "#98c379".to_string()),
                ("blue".to_string(), "#2b50a8".to_string()),
                ("yellow".to_string(), "#e5c07b".to_string()),
                ("magenta".to_string(), "#c678dd".to_string()),
                ("cyan".to_string(), "#56b6c2".to_string()),
            ]),
        };

        let full_light = Theme {
            mode: "light".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#e6e9ef".to_string()),
                ("background".to_string(), "#eff1f5".to_string()),
                ("lighter_background".to_string(), "#ffffff".to_string()),
                ("foreground".to_string(), "#4c4f69".to_string()),
                ("muted".to_string(), "#7c7f93".to_string()),
                ("accent".to_string(), "#fe640b".to_string()),
                ("red".to_string(), "#d20f39".to_string()),
                ("green".to_string(), "#40a02b".to_string()),
                ("blue".to_string(), "#1e66f5".to_string()),
                ("yellow".to_string(), "#df8e1d".to_string()),
                ("magenta".to_string(), "#8839ef".to_string()),
                ("cyan".to_string(), "#04a5e5".to_string()),
            ]),
        };

        let minimal = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("background".to_string(), "#1a1b26".to_string()),
                ("foreground".to_string(), "#a9b1d6".to_string()),
            ]),
        };

        for (label, theme, appearance, check_hues) in [
            ("full dark", &full_dark, WindowAppearance::Dark, true),
            ("full light", &full_light, WindowAppearance::Light, true),
            ("minimal", &minimal, WindowAppearance::Dark, false),
        ] {
            cx.update(|cx| {
                apply(Some(theme), appearance, cx);
                let kit = cx.theme();

                if check_hues {
                    let expect = |key: &str| try_parse_color(&theme.colors[key]).unwrap();
                    assert_eq!(kit.red, expect("red"), "{label}: kit.red mismatch");
                    assert_eq!(kit.green, expect("green"), "{label}: kit.green mismatch");
                    assert_eq!(kit.blue, expect("blue"), "{label}: kit.blue mismatch");
                    assert_eq!(kit.yellow, expect("yellow"), "{label}: kit.yellow mismatch");
                    assert_eq!(
                        kit.magenta,
                        expect("magenta"),
                        "{label}: kit.magenta mismatch"
                    );
                    assert_eq!(kit.cyan, expect("cyan"), "{label}: kit.cyan mismatch");
                }

                assert_ne!(
                    kit.sidebar, kit.background,
                    "{label}: sidebar must step off background"
                );
                assert_ne!(
                    kit.secondary, kit.background,
                    "{label}: secondary must step off background"
                );
                let link_bg_ratio = contrast_ratio(kit.link, kit.background);
                assert!(
                    link_bg_ratio >= 4.5,
                    "{label}: link contrast ratio on background {link_bg_ratio:.2} is below 4.5"
                );
                let link_card_ratio = contrast_ratio(kit.link, kit.secondary);
                assert!(
                    link_card_ratio >= 4.5,
                    "{label}: link contrast ratio on secondary {link_card_ratio:.2} is below 4.5"
                );
                assert_ne!(
                    kit.accent, kit.primary,
                    "{label}: kit.accent (hover fill) must not equal kit.primary (brand fill)"
                );
            });
        }
    }

    #[test]
    fn ensure_contrast_edge_inputs_and_wcag() {
        let white = try_parse_color("#ffffff").unwrap();
        let black = try_parse_color("#000000").unwrap();
        let dark_bg = try_parse_color("#1b1a18").unwrap();
        let light_bg = try_parse_color("#eff1f5").unwrap();
        let mid_gray = try_parse_color("#777777").unwrap();

        // 1. Already-contrasting pair returns fg unchanged.
        assert_eq!(ensure_contrast(white, black, 4.5), white);

        // 2. Zero-contrast identical fg == bg converges to >= 4.5.
        for bg in [dark_bg, light_bg, mid_gray] {
            let adjusted = ensure_contrast(bg, bg, 4.5);
            let ratio = contrast_ratio(adjusted, bg);
            assert!(
                ratio >= 4.5,
                "expected >= 4.5 for same-color input, got {ratio:.2}"
            );
            assert_ne!(adjusted, bg);
        }

        // 3. Degenerate threshold target <= 1.0 returns fg unchanged immediately.
        for target in [1.0, 0.5, 0.0, -3.0] {
            assert_eq!(ensure_contrast(dark_bg, dark_bg, target), dark_bg);
        }

        // 4. Multi-surface contrast lifts fg to satisfy both canvas and card.
        let card_bg = try_parse_color("#262421").unwrap();
        let dark_blue = try_parse_color("#2b50a8").unwrap();
        assert_eq!(ensure_contrast_on(dark_blue, &[], 4.5), dark_blue);
        let multi = ensure_contrast_on(dark_blue, &[dark_bg, card_bg], 4.5);
        assert!(contrast_ratio(multi, dark_bg) >= 4.5);
        assert!(contrast_ratio(multi, card_bg) >= 4.5);
    }

    #[gpui_kit::test]
    fn monochrome_omarchy_theme_preserves_chromatic_semantic_hues(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let mono_dark = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("background".to_string(), "#111111".to_string()),
                ("foreground".to_string(), "#e5e5e5".to_string()),
                ("red".to_string(), "#777777".to_string()),
                ("green".to_string(), "#888888".to_string()),
                ("blue".to_string(), "#999999".to_string()),
                ("yellow".to_string(), "#aaaaaa".to_string()),
                ("magenta".to_string(), "#bbbbbb".to_string()),
                ("cyan".to_string(), "#cccccc".to_string()),
            ]),
        };

        cx.update(|cx| {
            apply(Some(&mono_dark), WindowAppearance::Dark, cx);
            let kit = cx.theme();

            for (name, color) in [
                ("red", kit.red),
                ("green", kit.green),
                ("blue", kit.blue),
                ("yellow", kit.yellow),
                ("magenta", kit.magenta),
                ("cyan", kit.cyan),
            ] {
                assert!(
                    color.s >= 0.08,
                    "monochrome Omarchy theme must preserve chromatic default for {name}, got s={}",
                    color.s
                );
            }
        });
    }
}
