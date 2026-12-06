//! `posto-gui`: GPUI Kit desktop client over `posto_core`.

pub mod app;
pub mod bridge;
pub mod format;
pub mod keymap;
pub mod menu;
pub mod selection;
pub mod state;
pub mod theme;
pub mod views;

#[cfg(test)]
mod ui_tests;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AppContext as _, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, px, size,
};
use posto_core::shortcuts::Keymap;

/// Installs the log subscriber. `RUST_LOG` overrides the default, which is
/// `info` with noisy HTML parser diagnostics lowered to `error`.
fn init_logging() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,html5ever=error"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Runs the desktop application until the event loop exits.
pub fn run() {
    init_logging();

    let exit_after_ms = std::env::var("POSTO_EXIT_AFTER_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());

    let backend = match state::Backend::from_env() {
        Ok(backend) => backend,
        Err(e) => {
            eprintln!("posto-gui: {e}");
            std::process::exit(1);
        }
    };

    bridge::install_panic_hook();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("posto-gui: {e}");
            std::process::exit(1);
        }
    };

    tracing::info!(ui_test = backend.ui_test, "starting");

    let tokio = bridge::Tokio::new(runtime.handle().clone());

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_action(|_: &app::Quit, cx| cx.quit());
            cx.set_http_client(Arc::new(bridge::MailImages::new(
                tokio.clone(),
                backend.ui_test,
            )));

            let kit_bindings = cx
                .key_bindings()
                .borrow()
                .bindings()
                .cloned()
                .collect::<Vec<_>>();
            cx.set_global(app::KitBindings(kit_bindings));

            let keymap =
                Keymap::from_config(&backend.cfg.shortcuts).unwrap_or_else(|_| Keymap::defaults());
            cx.bind_keys(app::keymap_bindings(&keymap, cx));
            cx.bind_keys(views::layer_bindings());

            let menus = menu::build();
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            cx.set_menus(menus);
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let _ = menus;

            let theme_path = posto_core::theme::omarchy_theme_path();
            let detected = posto_core::theme::detect_at(&theme_path);
            let appearance = cx.window_appearance();
            theme::apply(detected.as_ref(), appearance, cx);

            let decorated = want_decorations(&backend.cfg.ui.decorations);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(
                    None,
                    size(px(1400.0), px(900.0)),
                    cx,
                )),
                titlebar: Some(TitlebarOptions {
                    title: Some("Posto".into()),
                    appears_transparent: !decorated,
                    ..Default::default()
                }),
                app_id: Some("posto".into()),
                window_min_size: Some(size(px(360.0), px(320.0))),
                window_decorations: Some(if decorated {
                    WindowDecorations::Server
                } else {
                    WindowDecorations::Client
                }),
                ..Default::default()
            };

            let opened = gpui_kit::open_window(options, cx, |window, cx| {
                let state = cx.new(|_| {
                    app::AppState::new_with_theme(backend, tokio, Some(theme_path), detected, true)
                });
                cx.new(|cx| app::Shell::new(state, true, window, cx))
            });

            if let Err(e) = opened {
                tracing::error!(error = %e, "open window failed");
                eprintln!("posto-gui: {e}");
                std::process::exit(1);
            }

            if let Some(ms) = exit_after_ms {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms))
                        .await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });

    drop(runtime);
}

/// Whether the window should carry a title bar. Config `"on"`/`"off"` wins;
/// `"auto"` keeps native decorations on macOS and Windows, and on Linux turns
/// them off only under a tiling compositor.
fn want_decorations(setting: &str) -> bool {
    match setting {
        "on" => true,
        "off" => false,
        _ => {
            if !cfg!(target_os = "linux") {
                return true;
            }
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
            let socket = |k: &str| std::env::var_os(k).is_some();
            !is_tiling_session(
                &desktop,
                socket("HYPRLAND_INSTANCE_SIGNATURE") || socket("SWAYSOCK") || socket("I3SOCK"),
            )
        }
    }
}

/// Heuristic: the session is a tiling window manager when a known tiler socket
/// is set or `XDG_CURRENT_DESKTOP` names one. Unknown desktops count as a DE
/// (decorations stay on).
fn is_tiling_session(xdg_current_desktop: &str, tiler_socket: bool) -> bool {
    const TILERS: &[&str] = &[
        "hyprland",
        "sway",
        "i3",
        "river",
        "niri",
        "bspwm",
        "dwm",
        "qtile",
        "xmonad",
        "awesome",
        "herbstluftwm",
        "leftwm",
        "mango",
        "wayfire",
    ];
    tiler_socket
        || xdg_current_desktop
            .split(':')
            .map(|s| s.trim().to_ascii_lowercase())
            .any(|s| TILERS.contains(&s.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiling_detection() {
        assert!(is_tiling_session("Hyprland", false));
        assert!(is_tiling_session("sway", false));
        assert!(is_tiling_session("", true));
        assert!(!is_tiling_session("GNOME", false));
        assert!(!is_tiling_session("KDE", false));
        assert!(!is_tiling_session("COSMIC", false));
        assert!(!is_tiling_session("", false));
        assert!(is_tiling_session("ubuntu:GNOME:i3", false));
    }

    #[test]
    fn explicit_setting_wins() {
        assert!(want_decorations("on"));
        assert!(!want_decorations("off"));
    }
}
