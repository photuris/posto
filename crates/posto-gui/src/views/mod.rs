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

use gpui_kit::{Hsla, KeyBinding, hsla};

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
pub fn hue_color(hue: u16) -> Hsla {
    hsla(f32::from(hue) / 360.0, 0.55, 0.45, 1.0)
}

/// Contrasting black or white ink painted over a [`hue_color`] avatar fill.
pub fn on_hue_color(hue: u16) -> Hsla {
    crate::theme::on_hsla(hue_color(hue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::contrast_ratio;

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
}
