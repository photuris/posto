//! Mail Markdown rendering adapter for [`super::reader::ReaderView`],
//! delegating styling, custom surfaces (`card`, `footnote`), keyboard-accessible
//! interactive blocks, and raster-only image handling to the shared
//! [`mail_view`] crate while routing links through Posto's [`link_action`].

use std::sync::Arc;

use gpui_kit::base::text::{MarkdownExtensions, TextView, TextViewStyle};
use gpui_kit::component::Theme as KitTheme;
use gpui_kit::{App, ElementId, Entity, SharedString};
use mail_view::{MailViewOptions, MailViewStyleVariant};
pub use mail_view::{resolve_banner_bg, resolve_button_colors};

use crate::app::AppState;
use crate::views::reader::{LinkAction, link_action};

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

fn variant_for(reader_mode: bool) -> MailViewStyleVariant {
    if reader_mode {
        MailViewStyleVariant::Reader
    } else {
        MailViewStyleVariant::Normal
    }
}

fn options_for(state: Entity<AppState>, reader_mode: bool) -> MailViewOptions {
    MailViewOptions::new(
        variant_for(reader_mode),
        Arc::new(move |url, cx| dispatch_link(&state, url, cx)),
    )
}

/// Builds a themed [`TextViewStyle`] for normal mail view or Reader Mode
/// explicitly from [`TextViewStyle::default`] and GPUI Kit's component theme
/// (preserving Posto's `theme.table_head` / `theme.table_head_foreground` slots).
pub fn mail_text_view_style(theme: &KitTheme, reader_mode: bool) -> TextViewStyle {
    mail_view::mail_text_view_style(theme, variant_for(reader_mode))
}

/// Builds the [`MarkdownExtensions`] registry for rendered mail documents.
pub fn mail_markdown_extensions(state: Entity<AppState>, reader_mode: bool) -> MarkdownExtensions {
    mail_view::mail_markdown_extensions(&options_for(state, reader_mode))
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
    mail_view::build_mail_text_view(id, markdown, options_for(state, reader_mode), cx)
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::ActiveTheme as _;
    use gpui_kit::{AbsoluteLength, DefiniteLength, Hsla, Overflow, Rgba, hsla, px, rems};

    use super::*;
    use crate::theme::contrast_ratio;
    use crate::views::RADIUS_MD;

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
    fn mail_text_view_style_scales_headings_and_preserves_table_head_slots() {
        let mut theme = KitTheme::default();
        theme.table_head = hsla(0.55, 0.45, 0.25, 1.0);
        theme.table_head_foreground = hsla(0.15, 0.75, 0.85, 1.0);
        theme.secondary = hsla(0.85, 0.35, 0.35, 1.0);
        theme.foreground = hsla(0.35, 0.55, 0.90, 1.0);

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
        for (label, style) in [("normal", &normal), ("reader", &reader)] {
            assert_eq!(
                style.table_head().background,
                Some(theme.table_head.into()),
                "{label}: Posto must use theme.table_head"
            );
            assert_eq!(
                style.table_head().text.color,
                Some(theme.table_head_foreground),
                "{label}: Posto must use theme.table_head_foreground"
            );
        }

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
