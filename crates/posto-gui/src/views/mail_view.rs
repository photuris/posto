//! Mail Markdown rendering helpers for [`super::reader::ReaderView`]: themed
//! [`TextViewStyle`], custom Posto surfaces (`card`, `footnote`), keyboard-accessible
//! CTA button and hero image blocks, and authoritative image/link handling.

use gpui_kit::base::text::{
    MarkdownExtensions, MarkdownNode, TextView, TextViewStyle, markdown_ast,
};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, Theme as KitTheme, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ElementId, Entity, HighlightStyle, Hsla, InteractiveElement as _, IntoElement, ObjectFit,
    Overflow, ParentElement as _, Rgba, SharedString, SharedUri, StyleRefinement, Styled as _,
    StyledImage as _, TestSupportExt as _, div, img, px, relative, rems,
};
use posto_core::mail_doc::{
    BUTTON_LANG, CARD_SURFACE, FOOTNOTE_SURFACE, ICON_ROW_LANG, IMAGE_LANG, MailButton,
    MailIconRow, MailImage,
};

use crate::app::AppState;
use crate::theme::{mix_hsla, on_hsla};
use crate::views::reader::{LinkAction, link_action, mail_image_source};
use crate::views::{RADIUS_LG, RADIUS_MD, text};

/// Dispatches a clicked mail link through [`link_action`].
fn dispatch_link(state: &Entity<AppState>, url: &str, cx: &mut App) {
    let ui_test = state.read(cx).backend.ui_test;

    match link_action(url, ui_test) {
        LinkAction::Open(target) => cx.open_url(&target),
        LinkAction::Toast(msg) => {
            state.update(cx, |s, cx| s.set_status(msg, cx));
        }
    }
}

/// WCAG relative luminance of `color`, computed from rounded 8-bit sRGB channels.
fn relative_luminance(color: Hsla) -> f64 {
    let rgb = color.to_rgb();
    let linear = |channel: f32| -> f64 {
        let c = (f64::from(channel) * 255.0).round().clamp(0.0, 255.0) / 255.0;

        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };

    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

/// Builds a themed [`TextViewStyle`] for normal mail view or Reader Mode
/// explicitly from [`TextViewStyle::default`] and GPUI Kit's component theme.
pub fn mail_text_view_style(theme: &KitTheme, reader_mode: bool) -> TextViewStyle {
    let muted = theme.muted_foreground;
    let mut table = StyleRefinement::default().rounded(px(RADIUS_MD));
    table.overflow.x = Some(Overflow::Scroll);

    TextViewStyle::default()
        .with_foreground(theme.foreground)
        .with_muted_foreground(theme.muted_foreground)
        .with_link(theme.link)
        .with_selection(theme.selection)
        .with_code_background(theme.muted)
        .with_border(theme.border)
        .with_inline_code(HighlightStyle {
            background_color: Some(theme.muted),
            ..Default::default()
        })
        .with_blockquote_style(
            StyleRefinement::default()
                .border_l(px(3.0))
                .border_color(mix_hsla(theme.primary, 0.35, theme.border)),
        )
        .with_dark(theme.is_dark())
        .with_paragraph_gap(rems(if reader_mode { 0.95 } else { 0.85 }))
        .with_table(table)
        .with_table_head(
            StyleRefinement::default()
                .bg(theme.table_head)
                .text_color(theme.table_head_foreground),
        )
        .with_table_row_hover(theme.table_hover)
        .with_heading(move |level| match (reader_mode, level) {
            (false, 1) => StyleRefinement::default()
                .text_size(px(24.0))
                .font_bold()
                .line_height(relative(1.2)),
            (false, 2) => StyleRefinement::default()
                .text_size(px(20.0))
                .font_bold()
                .line_height(relative(1.3)),
            (false, 3) => StyleRefinement::default()
                .text_size(px(17.0))
                .font_semibold()
                .line_height(relative(1.35)),
            (false, 4) => StyleRefinement::default()
                .text_size(px(15.0))
                .font_semibold()
                .line_height(relative(1.4)),
            (false, 5) => StyleRefinement::default()
                .text_size(px(14.0))
                .font_semibold()
                .line_height(relative(1.4)),
            (false, 6) => StyleRefinement::default()
                .text_size(px(13.0))
                .font_semibold()
                .line_height(relative(1.4))
                .text_color(muted),
            (true, 1) => StyleRefinement::default()
                .text_size(px(26.0))
                .font_bold()
                .line_height(relative(1.25)),
            (true, 2) => StyleRefinement::default()
                .text_size(px(22.0))
                .font_bold()
                .line_height(relative(1.3)),
            (true, 3) => StyleRefinement::default()
                .text_size(px(18.0))
                .font_semibold()
                .line_height(relative(1.35)),
            (true, 4) => StyleRefinement::default()
                .text_size(px(16.0))
                .font_semibold()
                .line_height(relative(1.4)),
            (true, 5) => StyleRefinement::default()
                .text_size(px(15.0))
                .font_semibold()
                .line_height(relative(1.4)),
            (true, 6) => StyleRefinement::default()
                .text_size(px(14.0))
                .font_semibold()
                .line_height(relative(1.4))
                .text_color(muted),
            _ => StyleRefinement::default(),
        })
}

/// Parses a trimmed 7-byte `#rrggbb` hex string into an [`Hsla`] color.
fn parse_hex6(raw: &str) -> Option<(&str, Hsla)> {
    let hex = raw.trim();

    if hex.len() != 7
        || !hex.starts_with('#')
        || !hex.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return None;
    }

    let rgba = Rgba::try_from(hex).ok()?;

    Some((hex, rgba.into()))
}

/// Resolves CTA button background and contrasting ink colors.
///
/// Accepts only trimmed 7-byte `#rrggbb` hex strings whose WCAG relative
/// luminance lies within `0.02..=0.80`; all other inputs fall back to
/// `(primary, primary_fg)`.
pub fn resolve_button_colors(
    bg_hex: Option<&str>,
    primary: Hsla,
    primary_fg: Hsla,
) -> (Hsla, Hsla) {
    let Some(raw) = bg_hex else {
        return (primary, primary_fg);
    };
    let Some((_, bg)) = parse_hex6(raw) else {
        return (primary, primary_fg);
    };
    let lum = relative_luminance(bg);

    if !(0.02..=0.80).contains(&lum) {
        return (primary, primary_fg);
    }

    (bg, on_hsla(bg))
}

/// Resolves an optional brand banner plate background color from a trimmed
/// 7-byte `#rrggbb` hex string, rejecting neutral white surfaces (`#ffffff`,
/// `#fefefe`, `#fdfdfd`).
pub fn resolve_banner_bg(bg_hex: Option<&str>) -> Option<Hsla> {
    let raw = bg_hex?;
    let (hex, bg) = parse_hex6(raw)?;
    let lower = hex.to_ascii_lowercase();

    if matches!(lower.as_str(), "#ffffff" | "#fefefe" | "#fdfdfd") {
        return None;
    }

    Some(bg)
}

/// Builds the [`MarkdownExtensions`] registry for rendered mail documents.
///
/// Raw HTML parsing is always disabled. Rich mail mode registers Posto's `card`
/// and `footnote` surfaces plus `posto-button`, `posto-image`, and
/// `posto-icon-row` custom blocks; Reader Mode disables custom blocks and
/// surfaces.
pub fn mail_markdown_extensions(state: Entity<AppState>, reader_mode: bool) -> MarkdownExtensions {
    let ext = MarkdownExtensions::default()
        .raw_html(false)
        .parser_revision(if reader_mode { 2 } else { 1 });

    if reader_mode {
        return ext;
    }

    let btn_state = state.clone();
    let img_state = state.clone();
    let icon_state = state;

    ext.block_surface(CARD_SURFACE, |_, cx| {
        div()
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(px(RADIUS_LG))
            .px(px(20.0))
            .py(px(16.0))
    })
    .block_surface(FOOTNOTE_SURFACE, |_, cx| {
        div()
            .text_size(px(12.5))
            .line_height(relative(1.45))
            .text_color(cx.theme().muted_foreground)
    })
    .block_parser(|node, _| {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if code.lang.as_deref() != Some(BUTTON_LANG) {
            return None;
        }
        let btn: MailButton = serde_json::from_str(&code.value).ok()?;
        if btn.label.trim().is_empty() {
            return None;
        }
        let label = btn.label.clone();

        Some(
            MarkdownNode::new(BUTTON_LANG, btn)
                .text(label.clone())
                .accessibility_label(label),
        )
    })
    .block_renderer(BUTTON_LANG, move |node, _, cx| {
        let Some(btn) = node.data::<MailButton>() else {
            return div().into_any_element();
        };
        let occ: usize = node.source_range().map_or(0, |r| r.start);
        let (bg, fg) = resolve_button_colors(
            btn.bg.as_deref(),
            cx.theme().primary,
            cx.theme().primary_foreground,
        );
        let url = btn.url.clone();
        let state = btn_state.clone();
        let label = btn.label.clone();

        let variant = ButtonCustomVariant::new(cx)
            .color(bg)
            .foreground(fg)
            .hover(bg.opacity(0.9))
            .active(bg.opacity(0.85));

        h_flex()
            .key_context("MailButton")
            .child(text::labelled(
                Button::new(("mail-cta-btn", occ))
                    .custom(variant)
                    .tab_stop(true)
                    .h_auto()
                    .px(px(18.0))
                    .py(px(10.0))
                    .rounded(px(RADIUS_MD))
                    .bg(bg)
                    .text_color(fg)
                    .text_size(px(14.0))
                    .font_semibold()
                    .label(label.clone())
                    .tooltip(url.clone())
                    .on_click(move |_, _, cx| {
                        dispatch_link(&state, &url, cx);
                    }),
                label,
            ))
            .into_any_element()
    })
    .block_parser(|node, _| {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if code.lang.as_deref() != Some(IMAGE_LANG) {
            return None;
        }
        let img_data: MailImage = serde_json::from_str(&code.value).ok()?;
        if img_data.url.trim().is_empty() {
            return None;
        }
        let alt = img_data.alt.clone();

        Some(
            MarkdownNode::new(IMAGE_LANG, img_data)
                .text(alt.clone())
                .accessibility_label(alt),
        )
    })
    .block_renderer(IMAGE_LANG, move |node, _, _| {
        let Some(img_data) = node.data::<MailImage>() else {
            return div().into_any_element();
        };
        let occ: usize = node.source_range().map_or(0, |r| r.start);
        let source = mail_image_source(&SharedUri::from(img_data.url.clone()));
        let image_el = img(source)
            .id(("mail-hero-img", occ))
            .object_fit(ObjectFit::Contain)
            .max_w(relative(1.0))
            .when_some(img_data.width, |el, w| el.w(px(w as f32)))
            .when_some(img_data.height, |el, h| {
                if img_data.width.is_some() {
                    el.max_h(px(h as f32))
                } else {
                    el.h(px(h as f32))
                }
            })
            .when(img_data.rounded, |el| el.rounded(px(RADIUS_LG)))
            .test_support();
        let banner_bg = resolve_banner_bg(img_data.bg.as_deref());
        let visual = if let Some(banner_bg) = banner_bg {
            h_flex()
                .id(("mail-banner", occ))
                .test_support()
                .w_full()
                .justify_center()
                .items_center()
                .bg(banner_bg)
                .rounded(px(RADIUS_MD))
                .px(px(16.0))
                .py(px(12.0))
                .child(image_el)
                .into_any_element()
        } else {
            image_el.into_any_element()
        };

        if let Some(href) = img_data.link.clone() {
            let state = img_state.clone();
            let a11y = if img_data.alt.trim().is_empty() {
                href.clone()
            } else {
                img_data.alt.clone()
            };
            let click_href = href.clone();
            let btn = Button::new(("mail-hero-link", occ))
                .ghost()
                .tab_stop(true)
                .h_auto()
                .p_0()
                .max_w(relative(1.0))
                .when(banner_bg.is_some(), |el| el.w_full())
                .accessibility_label(a11y)
                .tooltip(href)
                .on_click(move |_, _, cx| {
                    dispatch_link(&state, &click_href, cx);
                })
                .child(visual);

            if banner_bg.is_some() {
                div()
                    .key_context("MailButton")
                    .w_full()
                    .child(btn)
                    .into_any_element()
            } else {
                h_flex()
                    .key_context("MailButton")
                    .child(btn)
                    .into_any_element()
            }
        } else {
            visual
        }
    })
    .block_parser(|node, _| {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if code.lang.as_deref() != Some(ICON_ROW_LANG) {
            return None;
        }
        let mut row: MailIconRow = serde_json::from_str(&code.value).ok()?;
        row.icons.retain(|icon| !icon.url.trim().is_empty());
        if row.icons.is_empty() {
            return None;
        }
        let a11y: String = row
            .icons
            .iter()
            .map(|icon| icon.alt.trim())
            .filter(|alt| !alt.is_empty())
            .collect::<Vec<_>>()
            .join(", ");

        Some(
            MarkdownNode::new(ICON_ROW_LANG, row)
                .text(a11y.clone())
                .accessibility_label(a11y),
        )
    })
    .block_renderer(ICON_ROW_LANG, move |node, _, _| {
        let Some(row) = node.data::<MailIconRow>() else {
            return div().into_any_element();
        };
        let occ: usize = node.source_range().map_or(0, |r| r.start);

        h_flex()
            .id(("mail-icon-row", occ))
            .test_support()
            .flex_wrap()
            .items_center()
            .gap(px(12.0))
            .children(row.icons.iter().enumerate().map(|(idx, icon)| {
                let w = icon.width.unwrap_or(20).clamp(8, 48) as f32;
                let h = icon.height.unwrap_or(20).clamp(8, 48) as f32;
                let source = mail_image_source(&SharedUri::from(icon.url.clone()));
                let icon_img = img(source)
                    .id(("mail-icon-img", occ.wrapping_mul(31).wrapping_add(idx)))
                    .object_fit(ObjectFit::Contain)
                    .w(px(w))
                    .h(px(h))
                    .when(icon.rounded, |el| el.rounded(px(4.0)));

                if let Some(href) = icon.link.clone() {
                    let state = icon_state.clone();
                    let a11y = if icon.alt.trim().is_empty() {
                        href.clone()
                    } else {
                        icon.alt.clone()
                    };
                    let click_href = href.clone();

                    div()
                        .key_context("MailButton")
                        .child(
                            Button::new(("mail-icon-link", occ.wrapping_mul(31).wrapping_add(idx)))
                                .ghost()
                                .tab_stop(true)
                                .h_auto()
                                .p_0()
                                .accessibility_label(a11y)
                                .tooltip(href)
                                .on_click(move |_, _, cx| {
                                    dispatch_link(&state, &click_href, cx);
                                })
                                .child(icon_img),
                        )
                        .into_any_element()
                } else {
                    icon_img.into_any_element()
                }
            }))
            .into_any_element()
    })
}

/// Authoritative [`TextView`] constructor for rendered mail Markdown in both
/// normal view and Reader Mode.
pub fn build_mail_text_view(
    id: impl Into<ElementId>,
    markdown: SharedString,
    state: Entity<AppState>,
    reader_mode: bool,
    cx: &App,
) -> TextView {
    let click_state = state.clone();

    TextView::markdown(id, markdown)
        .selectable(true)
        .style(mail_text_view_style(cx.theme(), reader_mode))
        .markdown_extensions(mail_markdown_extensions(state, reader_mode))
        .markdown_raw_html(false)
        .image_source(mail_image_source)
        .on_link_click(move |url, _, _, cx| {
            dispatch_link(&click_state, url.as_ref(), cx);
        })
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AbsoluteLength, DefiniteLength, hsla};

    use super::*;
    use crate::theme::contrast_ratio;

    #[test]
    fn button_color_resolution_enforces_contrast() {
        let primary = hsla(0.6, 0.7, 0.45, 1.0);
        let primary_fg = hsla(0.0, 0.0, 1.0, 1.0);

        for rejected in [
            None,
            Some(""),
            Some("   "),
            Some("#fff"),
            Some("16745e"),
            Some("#zzzzzz"),
            Some("#16745eff"),
            Some("#ffffff"),
            Some("#fefefe"),
            Some("#000000"),
            Some("#111111"),
        ] {
            assert_eq!(
                resolve_button_colors(rejected, primary, primary_fg),
                (primary, primary_fg),
                "expected fallback for {rejected:?}"
            );
        }

        let first = resolve_button_colors(Some("#16745e"), primary, primary_fg);
        let second = resolve_button_colors(Some("  #16745e  "), primary, primary_fg);

        assert_eq!(first, second, "resolution must be deterministic");
        assert_ne!(first.0, primary, "valid brand hex must override primary");

        let ratio = contrast_ratio(first.0, first.1);
        assert!(
            ratio >= 4.5,
            "contrast ratio {ratio:.2} for #16745e is below 4.5"
        );
    }

    #[test]
    fn banner_bg_resolution_rejects_neutral_whites_and_malformed() {
        for rejected in [
            None,
            Some(""),
            Some("   "),
            Some("#ffffff"),
            Some("#FFFFFF"),
            Some("#fefefe"),
            Some("#fdfdfd"),
            Some("#FDFDFD"),
            Some("#fff"),
            Some("1a2b3c"),
            Some("#zzzzzz"),
            Some("#1a2b3cff"),
        ] {
            assert_eq!(
                resolve_banner_bg(rejected),
                None,
                "expected None for banner bg {rejected:?}"
            );
        }

        let first = resolve_banner_bg(Some("#1a2b3c"));
        let second = resolve_banner_bg(Some("  #1a2b3c  "));
        let expected: Hsla = Rgba::try_from("#1a2b3c").unwrap().into();

        assert_eq!(first, Some(expected));
        assert_eq!(first, second, "banner bg resolution must be deterministic");
    }

    #[test]
    fn mail_text_view_style_scales_headings_and_scrolls_tables() {
        let theme = KitTheme::default();
        let normal = mail_text_view_style(&theme, false);
        let reader = mail_text_view_style(&theme, true);

        assert_eq!(normal.paragraph_gap(), rems(0.85));
        assert_eq!(reader.paragraph_gap(), rems(0.95));
        assert_ne!(normal.paragraph_gap(), reader.paragraph_gap());

        assert_eq!(normal.table().overflow.x, Some(Overflow::Scroll));
        assert_eq!(reader.table().overflow.x, Some(Overflow::Scroll));
        assert_eq!(
            normal.table().corner_radii.top_left,
            Some(AbsoluteLength::Pixels(px(RADIUS_MD)))
        );

        let expect_px = |style: &TextViewStyle, level: u8, expected: f32| {
            let h = style.heading(level);
            assert_eq!(
                h.text.font_size,
                Some(AbsoluteLength::Pixels(px(expected))),
                "heading h{level} font size mismatch"
            );
        };

        expect_px(&normal, 1, 24.0);
        expect_px(&normal, 2, 20.0);
        expect_px(&normal, 3, 17.0);
        expect_px(&normal, 4, 15.0);
        expect_px(&normal, 5, 14.0);
        expect_px(&normal, 6, 13.0);

        expect_px(&reader, 1, 26.0);
        expect_px(&reader, 2, 22.0);
        expect_px(&reader, 3, 18.0);
        expect_px(&reader, 4, 16.0);
        expect_px(&reader, 5, 15.0);
        expect_px(&reader, 6, 14.0);

        assert_eq!(normal.heading(6).text.color, Some(theme.muted_foreground));
        assert_eq!(reader.heading(6).text.color, Some(theme.muted_foreground));
        assert_eq!(
            normal.heading(1).text.line_height,
            Some(DefiniteLength::Fraction(1.2))
        );
        assert_eq!(
            reader.heading(1).text.line_height,
            Some(DefiniteLength::Fraction(1.25))
        );
        assert_ne!(
            normal.heading(1).text.font_size,
            reader.heading(1).text.font_size
        );
    }

    #[gpui_kit::test]
    fn inline_code_uses_muted_surface_not_primary(cx: &mut gpui_kit::TestAppContext) {
        use std::collections::BTreeMap;

        use gpui_kit::WindowAppearance;
        use posto_core::theme::Theme;

        cx.update(gpui_kit::init);

        let omarchy = Theme {
            mode: "dark".to_string(),
            colors: BTreeMap::from([
                ("dark_background".to_string(), "#141311".to_string()),
                ("background".to_string(), "#1b1a18".to_string()),
                ("lighter_background".to_string(), "#262421".to_string()),
                ("foreground".to_string(), "#e6e1d6".to_string()),
                ("accent".to_string(), "#CC785C".to_string()),
                ("blue".to_string(), "#2b50a8".to_string()),
            ]),
        };

        cx.update(|cx| {
            crate::theme::apply(Some(&omarchy), WindowAppearance::Dark, cx);
            let theme = cx.theme();

            for reader_mode in [false, true] {
                let style = mail_text_view_style(theme, reader_mode);
                assert_eq!(
                    style.inline_code().background_color,
                    Some(theme.muted),
                    "reader_mode={reader_mode}: inline code background must use theme.muted"
                );
                assert_ne!(
                    style.inline_code().background_color,
                    Some(theme.primary),
                    "reader_mode={reader_mode}: inline code background must not use theme.primary"
                );
                assert_eq!(style.link(), theme.link);
                let bg_ratio = contrast_ratio(style.link(), theme.background);
                assert!(
                    bg_ratio >= 4.5,
                    "reader_mode={reader_mode}: link contrast on background {bg_ratio:.2} must be >= 4.5"
                );
                let card_ratio = contrast_ratio(style.link(), theme.secondary);
                assert!(
                    card_ratio >= 4.5,
                    "reader_mode={reader_mode}: link contrast on secondary {card_ratio:.2} must be >= 4.5"
                );
            }
        });
    }
}
