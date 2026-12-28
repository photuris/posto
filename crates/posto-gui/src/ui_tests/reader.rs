//! Headless UI tests for the reader pane, remote-content consent and image
//! loading, confirmation modal, pickers, and context menu.

#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
#[cfg(unix)]
use std::process::Command;
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use gpui_kit::base::{Root, ScrollbarHandle};
use gpui_kit::http_client::http::HeaderValue;
use gpui_kit::http_client::{AsyncBody, HttpClient as _, Method, Request, Response, Url};
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, ElementId, Entity, IntoElement, Keystroke,
    MouseButton, ParentElement as _, Point, Render, Role, SharedString, Styled as _,
    TestAppContext, Window, WindowBounds, WindowOptions, div, point, px, size,
};
use posto_core::config::Config;
use posto_core::mail_doc::{MailIcon, MailIconRow, MailImage};
use posto_core::shortcuts::{Action, Keymap};
use posto_core::store::{Address, Classified, EmailBody, EmailSummary, Mailbox, MsgRef};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::app::{AppState, Menu, MenuKind, Shell};
use crate::bridge::{MailImages, Tokio};
use crate::selection::{Click, Selection};
use crate::state::Folder;
use crate::ui_tests::{
    WAIT, backend_with, button, drive, has_text, in_app, runtime, setup, texts_in,
};
use crate::views::context_menu::message_menu_items;
use crate::views::mail_view;

/// Minimal valid 1×1 transparent RGBA PNG used by remote-image tests.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

/// Gzip-compressed `<svg>` document referencing a local path, used to verify
/// that compressed SVGs disguised as raster images are refused.
const GZIP_SVG: &[u8] = &[
    0x1F, 0x8B, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xFF, 0x15, 0xCA, 0xC1, 0x0D, 0x80, 0x20,
    0x0C, 0x00, 0xC0, 0x55, 0x4C, 0x07, 0xA0, 0x44, 0x7F, 0x06, 0xD8, 0xC5, 0x47, 0x2D, 0x24, 0x50,
    0x09, 0x34, 0xD6, 0xF1, 0xD5, 0x7B, 0x5F, 0x98, 0x37, 0x2F, 0x4F, 0xAB, 0x32, 0x23, 0x64, 0xD5,
    0xBE, 0x23, 0x9A, 0x99, 0xB3, 0xCD, 0x5D, 0x83, 0x71, 0xF5, 0xDE, 0xE3, 0x37, 0x20, 0x85, 0xD2,
    0x0E, 0xA6, 0x25, 0x0F, 0x3A, 0x23, 0xA0, 0xB6, 0x8E, 0x93, 0x44, 0x8B, 0x50, 0x75, 0x5D, 0x18,
    0x30, 0x85, 0xFF, 0xA5, 0x17, 0x9C, 0x80, 0xF2, 0x82, 0x4F, 0x00, 0x00, 0x00,
];

/// Builds a minimal [`EmailBody`] with optional plain text and HTML parts.
fn make_body(text: Option<&str>, html: Option<&str>) -> EmailBody {
    EmailBody {
        email_id: String::new(),
        text: text.map(String::from),
        html: html.map(String::from),
        attachments: Vec::new(),
        message_id: Vec::new(),
        in_reply_to: Vec::new(),
        references: Vec::new(),
        reply_to: Vec::new(),
        unsubscribe: None,
    }
}

/// Opens a seeded UI-test window and returns the window, state, and inbox row keys.
fn seeded(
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

/// Selects the first inbox message and waits for its body to load.
fn select_first_with_body(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    state: &Entity<AppState>,
    key: &str,
    mut body: EmailBody,
) -> MsgRef {
    let msg_ref = MsgRef::parse(key).unwrap();
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    body.email_id = msg_ref.id.clone();
    store.put_body(&msg_ref.account_id, &body).unwrap();

    in_app(cx, state, |s, cx| s.click_email(key, Click::Plain, cx));
    drive(cx, window, state, |s| {
        s.body.as_ref().is_some_and(|(r, _)| *r == msg_ref)
    });

    msg_ref
}

/// Drains queued tasks, advances the test clock past short UI delays, and
/// renders a frame before checking that something is absent.
fn settle_absence(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

/// Clicks the single visible button with accessible `label` at its centre.
fn click_button(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    let center = button(cx, window, label).bounds().center();

    cx.update_window(window, |_, window, cx| {
        window.pointer_down(center, MouseButton::Left, cx);
        window.pointer_up(center, MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn html_mail_draws_through_the_text_view(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(
            None,
            Some(r#"<p>Hello <b>there</b></p><p><a href="https://example.com/x">link</a></p>"#),
        ),
    );

    let texts = texts_in(cx, window, "reader-body");
    let joined = texts.concat();

    assert!(
        joined.contains("Hello there"),
        "expected 'Hello there' in reader-body texts: {texts:?}"
    );
    assert!(
        joined.contains("link"),
        "expected 'link' in reader-body texts: {texts:?}"
    );
    assert!(
        !joined.contains("<p>"),
        "raw HTML tag leaked into painted text: {texts:?}"
    );
}

#[gpui_kit::test]
fn reader_actions_and_palette_fit_narrow_windows(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);
    select_first_with_body(cx, window, &state, &order[0], make_body(Some("Body"), None));

    for width in [1440.0, 760.0, 640.0, 375.0, 1440.0] {
        cx.simulate_window_resize(window, size(px(width), px(800.0)));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(window.viewport_size().width, px(width));
            window.render_frame(cx);
            window.render_frame(cx);
            let reader = window.find("reader").bounds();

            let avatar = window.find("reader-avatar").bounds();
            let subject = window.find("reader-subject").bounds();
            let sender = window.find("reader-sender").bounds();
            assert_eq!(avatar.size, size(px(32.0), px(32.0)));
            assert_eq!(subject.left(), reader.left() + px(20.0));
            assert_eq!(avatar.left(), subject.left());
            assert_eq!(sender.left(), avatar.right() + px(12.0));
            assert_eq!(sender.top(), subject.bottom() + px(8.0));
            let toolbar = window.find("toolbar").bounds();
            let sync = window.find((ElementId::from("tool"), "Sync")).bounds();
            assert!(
                sync.right() <= toolbar.right(),
                "{sync:?} outside {toolbar:?}"
            );
            assert_eq!(sync.size, size(px(28.0), px(28.0)));
            let list = window.find("message-list").bounds();
            let sheet = window.find("reader-sheet").bounds();
            assert!(
                sheet.right() <= px(width),
                "reader clipped at {width}: {sheet:?}"
            );
            if width == 375.0 {
                assert_eq!(list.size.width, px(width));
                assert!(list.bottom() <= sheet.top());
                assert!(window.find("reader-body").bounds().size.height > px(0.0));
            } else {
                assert_eq!(
                    list.size.width,
                    px(if width == 640.0 { 280.0 } else { 396.0 })
                );
                assert!(list.right() <= sheet.left());
            }
            if width < 1440.0 {
                let compose = window.find((ElementId::from("tool"), "Compose")).bounds();
                assert_eq!(compose.size, size(px(28.0), px(28.0)));
                assert!(compose.left() >= toolbar.left());
            }
            for id in ["reader-mode", "reader-labels", "reader-classify"] {
                let action = window.find(id).bounds();
                assert!(
                    action.left() >= reader.left() && action.right() <= reader.right(),
                    "{id} at {action:?} outside {reader:?}"
                );
            }
        })
        .unwrap();
    }

    cx.simulate_window_resize(window, size(px(375.0), px(800.0)));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        assert_eq!(window.viewport_size().width, px(375.0));
        window.render_frame(cx);
        window.click((ElementId::from("tool"), "Compose"), cx);
        window.render_frame(cx);
        let composer = window.find("composer").bounds();
        for id in ["composer-close", "composer-send", "composer-send-archive"] {
            let bounds = window.find(id).bounds();
            assert!(
                bounds.left() >= composer.left() && bounds.right() <= composer.right(),
                "{id}: {bounds:?} outside {composer:?}"
            );
            assert_eq!(bounds.size.height, px(28.0));
        }
        window.press("escape", cx);
        window.render_frame(cx);
        window.press("ctrl-k", cx);
        window.render_frame(cx);
        let palette = window.find("palette").bounds();
        assert!(
            palette.left() >= px(0.0) && palette.right() <= px(375.0),
            "{palette:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn reader_mode_draws_the_reader_html(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some(r#"<p style="color:red">Readable paragraph</p>"#)),
    );

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("mail-html").is_some());
        assert!(window.try_find("reader-column").is_none());
    })
    .unwrap();

    click_button(cx, window, "Reader mode");

    cx.update_window(window, |_, window, _cx| {
        assert!(window.try_find("reader-column").is_some());
        assert!(window.try_find("mail-html").is_none());
    })
    .unwrap();

    let reader_texts = texts_in(cx, window, "reader-column").concat();

    assert!(
        reader_texts.contains("Readable paragraph"),
        "reader-column did not hold body text: {reader_texts:?}"
    );

    click_button(cx, window, "Reader mode");

    cx.update_window(window, |_, window, _cx| {
        assert!(window.try_find("mail-html").is_some());
        assert!(window.try_find("reader-column").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn plain_text_mail_draws_as_text(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(Some("Plain line one\nPlain line two"), None),
    );

    for reader_mode in [false, true] {
        in_app(cx, &state, |s, cx| {
            s.reader_mode = reader_mode;
            cx.notify();
        });
        cx.run_until_parked();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("reader-text").is_some(),
                "reader-text missing when reader_mode={reader_mode}"
            );
            assert!(window.try_find("mail-html").is_none());
            assert!(window.try_find("reader-column").is_none());
        })
        .unwrap();

        let texts = texts_in(cx, window, "reader-text").concat();

        assert!(
            texts.contains("Plain line one\nPlain line two"),
            "reader-text missing plain content (reader_mode={reader_mode}): {texts:?}"
        );
        assert!(
            !has_text(cx, window, "Loading…"),
            "Loading… shown alongside plain text (reader_mode={reader_mode})"
        );
    }
}

#[gpui_kit::test]
fn remote_bar_shows_only_when_remote_content_was_dropped(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);

    // Body without remote content never shows the remote bar.
    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some("<p>Local only</p>")),
    );
    settle_absence(cx, window);
    assert!(!has_text(cx, window, "Remote images blocked"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("remote-bar").is_none());
    })
    .unwrap();

    // Body with a remote image shows the remote bar when allow_remote is false,
    // inset 20px on both left and right edges inside #reader, with trust-sender-domain.
    select_first_with_body(
        cx,
        window,
        &state,
        &order[1],
        make_body(
            None,
            Some(r#"<p>Hi</p><img src="http://127.0.0.1:9/p.png">"#),
        ),
    );
    assert!(has_text(cx, window, "Remote images blocked"));
    assert!(has_text(cx, window, "Load once"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let reader_bounds = window.find("reader").bounds();
        let bar_bounds = window.find("remote-bar").bounds();
        let bar_w = bar_bounds.size.width.as_f32();
        let bar_h = bar_bounds.size.height.as_f32();
        assert!(
            bar_w > 0.0 && bar_h > 0.0,
            "remote-bar must have positive size: {bar_bounds:?}"
        );
        assert!(
            bar_bounds.left() >= reader_bounds.left()
                && bar_bounds.right() <= reader_bounds.right()
                && bar_bounds.top() >= reader_bounds.top()
                && bar_bounds.bottom() <= reader_bounds.bottom(),
            "remote-bar {bar_bounds:?} must be contained within reader {reader_bounds:?}"
        );
        let left_inset = bar_bounds.origin.x.as_f32() - reader_bounds.origin.x.as_f32();
        let right_inset = (reader_bounds.origin.x.as_f32() + reader_bounds.size.width.as_f32())
            - (bar_bounds.origin.x.as_f32() + bar_bounds.size.width.as_f32());
        assert!(
            (left_inset - 20.0).abs() <= 2.0,
            "remote-bar left inset expected 20.0px (±2.0px), got {left_inset:.2}px"
        );
        assert!(
            (right_inset - 20.0).abs() <= 2.0,
            "remote-bar right inset expected 20.0px (±2.0px), got {right_inset:.2}px"
        );
        assert!(
            window.try_find("load-remote-content").is_some(),
            "load-remote-content button must be mounted"
        );
        assert!(
            window.try_find("trust-sender-domain").is_some(),
            "trust-sender-domain button must be mounted when sender has a domain"
        );
    })
    .unwrap();

    // In Reader Mode the remote bar is hidden.
    in_app(cx, &state, |s, cx| {
        s.reader_mode = true;
        cx.notify();
    });
    settle_absence(cx, window);
    assert!(!has_text(cx, window, "Remote images blocked"));

    // Back out of Reader Mode: bar returns until Load once is clicked.
    in_app(cx, &state, |s, cx| {
        s.reader_mode = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(has_text(cx, window, "Remote images blocked"));

    click_button(cx, window, "Load once");
    settle_absence(cx, window);
    assert!(!has_text(cx, window, "Remote images blocked"));

    // Sender with an empty domain shows #remote-bar and #load-remote-content,
    // but omits #trust-sender-domain.
    let store = cx.read(|cx| state.read(cx).backend.store.clone());
    let inbox_id = cx.read(|cx| {
        state
            .read(cx)
            .mailboxes
            .iter()
            .find(|m| m.role.as_deref() == Some("inbox"))
            .map(|m| m.id.clone())
            .unwrap()
    });
    store
        .upsert_emails(&[EmailSummary {
            account_id: "default".into(),
            id: "no-domain-remote".into(),
            thread_id: "t-no-domain".into(),
            subject: "No domain sender".into(),
            from: vec![Address {
                name: Some("Local Daemon".into()),
                email: String::new(),
            }],
            to: vec![Address {
                name: None,
                email: "me@example.com".into(),
            }],
            cc: Vec::new(),
            received_at: "2026-12-09T12:00:00Z".into(),
            preview: "No domain".into(),
            size: 64,
            has_attachment: false,
            mailbox_ids: vec![inbox_id],
            keywords: Vec::new(),
        }])
        .unwrap();
    in_app(cx, &state, |s, cx| s.reload_list(cx).detach());
    cx.run_until_parked();
    select_first_with_body(
        cx,
        window,
        &state,
        "default/no-domain-remote",
        make_body(
            None,
            Some(r#"<p>Hi</p><img src="http://127.0.0.1:9/no-domain.png">"#),
        ),
    );
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("remote-bar").is_some(),
            "remote-bar must still render when sender domain is empty"
        );
        assert!(
            window.try_find("load-remote-content").is_some(),
            "load-remote-content must still render when sender domain is empty"
        );
        assert!(
            window.try_find("trust-sender-domain").is_none(),
            "trust-sender-domain must be omitted when sender domain is empty"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_replaced_body_recomputes_the_remote_bar(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);
    let msg_ref = select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some("<p>Clean body</p>")),
    );

    assert!(!cx.read(|cx| state.read(cx).allow_remote));
    settle_absence(cx, window);
    assert!(!has_text(cx, window, "Remote images blocked"));

    // Replace the body under the same MsgRef with one containing a remote image.
    in_app(cx, &state, |s, cx| {
        s.set_body(
            msg_ref.clone(),
            make_body(
                None,
                Some(r#"<p>Now remote</p><img src="http://127.0.0.1:9/p.png">"#),
            ),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!cx.read(|cx| state.read(cx).allow_remote));
    assert!(has_text(cx, window, "Remote images blocked"));

    // Replace back to a body without remote content.
    in_app(cx, &state, |s, cx| {
        s.set_body(msg_ref, make_body(None, Some("<p>Clean again</p>")));
        cx.notify();
    });
    settle_absence(cx, window);
    assert!(!cx.read(|cx| state.read(cx).allow_remote));
    assert!(!has_text(cx, window, "Remote images blocked"));
}

#[gpui_kit::test]
fn remote_images_load_only_after_consent(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let server = runtime().block_on(async {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/p.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(PNG_1X1),
            )
            .mount(&server)
            .await;

        server
    });
    let (window, state, order) = seeded(Config::default(), cx);

    cx.update(|cx| {
        cx.set_http_client(Arc::new(MailImages::new(
            Tokio::new(runtime().handle().clone()),
            false,
        )));
    });

    let img_url = format!("{}/p.png", server.uri());

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(
            None,
            Some(&format!(
                r#"<p>Image</p><img src="{img_url}"><img src="cid:abc">"#
            )),
        ),
    );
    settle_absence(cx, window);

    let before = runtime().block_on(server.received_requests()).unwrap();

    assert_eq!(
        before.len(),
        0,
        "remote image fetched before consent: {before:?}"
    );

    click_button(cx, window, "Load once");

    let deadline = Instant::now() + WAIT;
    let after = loop {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        let reqs = runtime().block_on(server.received_requests()).unwrap();

        if !reqs.is_empty() || Instant::now() >= deadline {
            break reqs;
        }

        std::thread::sleep(Duration::from_millis(10));
    };

    assert_eq!(
        after.len(),
        1,
        "expected exactly one request after consent: {after:?}"
    );
    assert_eq!(after[0].method.as_str(), "GET");
    assert_eq!(after[0].url.path(), "/p.png");
    assert!(
        !after.iter().any(|r| r.url.as_str().contains("cid")),
        "cid URL reached HTTP client: {after:?}"
    );
}

#[test]
fn mail_images_fetch_only_get_over_http() {
    use futures_util::AsyncReadExt as _;

    let rt = runtime();
    let server = rt.block_on(async {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/p.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(PNG_1X1.to_vec()),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/big.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(vec![0x41u8; 10 * 1024 * 1024 + 1]),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/icon.svg"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/svg+xml; charset=utf-8")
                    .set_body_bytes(PNG_1X1.to_vec()),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/disguised.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(b"  <svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec()),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/gzip.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(GZIP_SVG.to_vec()),
            )
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/random.png"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(b"not-an-image-at-all-0123456789".to_vec()),
            )
            .mount(&server)
            .await;

        server
    });
    let client = MailImages::new(Tokio::new(rt.handle().clone()), false);
    let url = format!("{}/p.png", server.uri());

    rt.block_on(async {
        let req = Request::builder()
            .method(Method::GET)
            .uri(&url)
            .body(AsyncBody::empty())
            .unwrap();
        let mut resp = client.send(req).await.expect("GET /p.png succeeded");
        let mut body = Vec::new();

        resp.body_mut().read_to_end(&mut body).await.unwrap();

        assert_eq!(resp.status(), 200);
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(body, PNG_1X1);

        let received = server.received_requests().await.unwrap();

        assert_eq!(received.len(), 1);
        assert_eq!(received[0].method.as_str(), "GET");
        assert_eq!(received[0].url.path(), "/p.png");
        assert!(
            !received[0]
                .headers
                .iter()
                .any(|(k, _)| k.as_str().eq_ignore_ascii_case("cookie")),
            "Cookie header was sent: {:?}",
            received[0].headers
        );

        let post_req = Request::builder()
            .method(Method::POST)
            .uri(&url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(client.send(post_req).await.is_err());

        let ftp_req = Request::builder()
            .method(Method::GET)
            .uri("ftp://127.0.0.1/p.png")
            .body(AsyncBody::empty())
            .unwrap();

        assert!(client.send(ftp_req).await.is_err());

        let after_refused = server.received_requests().await.unwrap();

        assert_eq!(
            after_refused.len(),
            1,
            "refused requests must not hit the server"
        );

        let big_url = format!("{}/big.png", server.uri());
        let big_req = Request::builder()
            .method(Method::GET)
            .uri(&big_url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(client.send(big_req).await.is_err());

        let svg_url = format!("{}/icon.svg", server.uri());
        let svg_req = Request::builder()
            .method(Method::GET)
            .uri(&svg_url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(
            client.send(svg_req).await.is_err(),
            "image/svg+xml Content-Type must be refused"
        );

        let gzip_url = format!("{}/gzip.png", server.uri());
        let gzip_req = Request::builder()
            .method(Method::GET)
            .uri(&gzip_url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(
            client.send(gzip_req).await.is_err(),
            "gzip-compressed SVG served as image/png must be refused"
        );

        let random_url = format!("{}/random.png", server.uri());
        let random_req = Request::builder()
            .method(Method::GET)
            .uri(&random_url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(
            client.send(random_req).await.is_err(),
            "non-image bytes served as image/png must be refused"
        );

        let disguised_url = format!("{}/disguised.png", server.uri());
        let disguised_req = Request::builder()
            .method(Method::GET)
            .uri(&disguised_url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(
            client.send(disguised_req).await.is_err(),
            "<svg body served as image/png must be refused"
        );

        let denied = MailImages::new(Tokio::new(rt.handle().clone()), true);
        let denied_req = Request::builder()
            .method(Method::GET)
            .uri(&url)
            .body(AsyncBody::empty())
            .unwrap();

        assert!(denied.send(denied_req).await.is_err());
    });
}

/// Counting [`gpui_kit::http_client::HttpClient`] that refuses every request
/// and records how many reached it.
struct CountingRefusingClient(Arc<AtomicUsize>);

impl gpui_kit::http_client::HttpClient for CountingRefusingClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        _req: Request<AsyncBody>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = anyhow::Result<Response<AsyncBody>>> + Send + 'static>,
    > {
        self.0.fetch_add(1, Ordering::SeqCst);

        Box::pin(async { Err(anyhow::anyhow!("refused in test")) })
    }
}

#[cfg(unix)]
#[gpui_kit::test]
fn an_svg_mail_image_opens_no_local_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("sentinel.png");
    let status = Command::new("mkfifo").arg(&sentinel).status().unwrap();

    assert!(status.success(), "mkfifo failed for {}", sentinel.display());

    let opened = Arc::new(AtomicBool::new(false));
    let teardown = Arc::new(AtomicBool::new(false));
    let watcher_path = sentinel.clone();
    let watcher_opened = Arc::clone(&opened);
    let watcher_teardown = Arc::clone(&teardown);
    // Opening a POSIX FIFO for writing with O_NONBLOCK returns ENXIO while no
    // reader is present and succeeds as soon as a reader opens `sentinel`, so
    // any local read flips `opened` immediately and teardown never blocks.
    let watcher = std::thread::spawn(move || {
        while !watcher_teardown.load(Ordering::SeqCst) {
            match OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&watcher_path)
            {
                Ok(mut writer) => {
                    watcher_opened.store(true, Ordering::SeqCst);
                    let _ = writer.write_all(PNG_1X1);
                }
                Err(err) if err.raw_os_error() == Some(libc::ENXIO) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let http_hits = Arc::new(AtomicUsize::new(0));
    let (window, state, order) = seeded(Config::default(), cx);

    cx.update(|cx| {
        cx.set_http_client(Arc::new(CountingRefusingClient(Arc::clone(&http_hits))));
    });

    let sentinel_str = sentinel.to_string_lossy();
    let raw_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20"><image width="20" height="20" xlink:href="{sentinel_str}"/></svg>"#
    );
    let encoded_svg =
        percent_encoding::utf8_percent_encode(&raw_svg, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    let svg_body = format!(r#"<p>SVG</p><img src="data:image/svg+xml,{encoded_svg}">"#);
    let file_body = format!(r#"<p>File</p><img src="file://{sentinel_str}">"#);

    for (ix, html) in [svg_body, file_body].into_iter().enumerate() {
        for reader_mode in [false, true] {
            in_app(cx, &state, |s, cx| {
                s.reader_mode = reader_mode;
                cx.notify();
            });
            select_first_with_body(cx, window, &state, &order[ix], make_body(None, Some(&html)));

            for _ in 0..5 {
                cx.run_until_parked();
                cx.update_window(window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    teardown.store(true, Ordering::SeqCst);
    watcher.join().unwrap();

    assert!(
        !opened.load(Ordering::SeqCst),
        "mail image opened local sentinel file {}",
        sentinel.display()
    );
    assert_eq!(
        http_hits.load(Ordering::SeqCst),
        0,
        "mail SVG or file:// image reached HTTP client"
    );
}

#[gpui_kit::test]
fn confirm_takes_the_focus_and_escape_cancels(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);

    assert!(
        order.len() >= 4,
        "fixture inbox must have at least 4 messages"
    );

    let open_delete_confirm =
        |cx: &mut TestAppContext, window: AnyWindowHandle, state: &Entity<AppState>| {
            let current = cx.read(|cx| state.read(cx).list_order());

            in_app(cx, state, |s, cx| {
                s.click_email(&current[0], Click::Plain, cx);
                s.click_email(&current[1], Click::Toggle, cx);
            });
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.press("#", cx);
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };

    // 1. Open delete confirm for 2 rows: card has focus, `e` archives nothing,
    //    `enter` accepts and removes those 2 rows.
    let first_two = [order[0].clone(), order[1].clone()];

    open_delete_confirm(cx, window, &state);
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("confirm").focused(), Some(true));
        window.press("e", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm").is_some());
    })
    .unwrap();
    cx.run_until_parked();

    let after_e = cx.read(|cx| state.read(cx).list_order());

    assert!(after_e.contains(&first_two[0]) && after_e.contains(&first_two[1]));

    cx.update_window(window, |_, window, cx| {
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let after_enter = cx.read(|cx| state.read(cx).list_order());

    assert!(!after_enter.contains(&first_two[0]));
    assert!(!after_enter.contains(&first_two[1]));
    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));

    // 2. Opened again: Cancel button cancels and rows stay.
    let remaining = cx.read(|cx| state.read(cx).list_order());

    open_delete_confirm(cx, window, &state);
    click_button(cx, window, "Cancel");
    cx.run_until_parked();

    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));
    assert_eq!(cx.read(|cx| state.read(cx).list_order()), remaining);

    // 3. Opened again: clicking the scrim outside the card cancels.
    open_delete_confirm(cx, window, &state);
    cx.update_window(window, |_, window, cx| {
        window.pointer_down(point(px(10.0), px(10.0)), MouseButton::Left, cx);
        window.pointer_up(point(px(10.0), px(10.0)), MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));
    assert_eq!(cx.read(|cx| state.read(cx).list_order()), remaining);

    // 4. Opened again: literal `escape` cancels.
    open_delete_confirm(cx, window, &state);
    cx.update_window(window, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));
    assert_eq!(cx.read(|cx| state.read(cx).list_order()), remaining);

    // 5. Opened again: Tab to `confirm-cancel`, Space cancels and rows stay.
    open_delete_confirm(cx, window, &state);
    cx.update_window(window, |_, window, cx| {
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(window.find("confirm-cancel").focused(), Some(true));
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));
    assert_eq!(cx.read(|cx| state.read(cx).list_order()), remaining);

    // 6. Opened again: Tab to `confirm-cancel`, Enter still accepts and deletes the rows.
    let next_two = [remaining[0].clone(), remaining[1].clone()];

    open_delete_confirm(cx, window, &state);
    cx.update_window(window, |_, window, cx| {
        window.press("tab", cx);
        window.render_frame(cx);
        assert_eq!(window.find("confirm-cancel").focused(), Some(true));
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let after_tab_enter = cx.read(|cx| state.read(cx).list_order());

    assert!(!after_tab_enter.contains(&next_two[0]));
    assert!(!after_tab_enter.contains(&next_two[1]));
    assert!(cx.read(|cx| state.read(cx).confirm.is_none()));

    // 7. With `[shortcuts] escape = "q"`, `q` does not close the prompt and
    //    literal `escape` still does.
    let mut cfg_q = Config::default();

    cfg_q.shortcuts.insert("escape".into(), "q".into());

    let (window_q, state_q, _order_q) = seeded(cfg_q, cx);

    open_delete_confirm(cx, window_q, &state_q);
    cx.update_window(window_q, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("confirm").focused(), Some(true));
        window.press("q", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm").is_some());
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| state_q.read(cx).confirm.is_some()));

    cx.update_window(window_q, |_, window, cx| {
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("confirm").is_none());
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| state_q.read(cx).confirm.is_none()));
}

#[gpui_kit::test]
fn picker_arrows_and_enter_pick_the_active_row(cx: &mut TestAppContext) {
    let mut cfg = Config::default();

    cfg.accounts[0].name = "Home".into();

    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    ui.store
        .upsert_mailboxes(&[
            posto_core::store::Mailbox {
                account_id: "default".into(),
                id: "inbox".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 1,
                unread: 1,
            },
            posto_core::store::Mailbox {
                account_id: "default".into(),
                id: "archive".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 0,
                unread: 0,
            },
        ])
        .unwrap();
    let folders: Vec<_> = (0..25)
        .map(|i| Mailbox {
            account_id: "default".into(),
            id: format!("label-{i}"),
            name: format!("Label {i:02}"),
            role: None,
            parent_id: None,
            sort_order: i + 2,
            total: 0,
            unread: 0,
        })
        .collect();
    ui.store.upsert_mailboxes(&folders).unwrap();
    ui.store
        .upsert_emails(&[posto_core::store::EmailSummary {
            account_id: "default".into(),
            id: "m1".into(),
            thread_id: "t1".into(),
            received_at: "2026-10-12T10:00:00Z".into(),
            from: vec![],
            to: vec![],
            cc: vec![],
            subject: "Move me".into(),
            preview: String::new(),
            size: 10,
            has_attachment: false,
            mailbox_ids: vec!["inbox".into()],
            keywords: vec![],
        }])
        .unwrap();

    let store = ui.store.clone();
    let (window, state) = setup(ui, cx);

    in_app(cx, &state, |s, cx| {
        s.click_email("default/m1", Click::Plain, cx);
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.press("m", cx);
        window.render_frame(cx);
        assert!(window.try_find("picker").is_some());
        for _ in 0..26 {
            window.press("down", cx);
        }
        window.render_frame(cx);
        window.render_frame(cx);
        let viewport = window.find("picker-rows").bounds();
        let last = window
            .find((ElementId::from("picker-row"), "name:label 24"))
            .bounds();
        assert!(last.top() >= viewport.top() && last.bottom() <= viewport.bottom());

        for _ in 0..26 {
            window.press("up", cx);
        }
        window.press("down", cx);
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!cx.read(|cx| state.read(cx).show_move_picker));
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Moved 1 message"
    );
    assert_eq!(
        store.email("default", "m1").unwrap().unwrap().mailbox_ids,
        vec!["archive".to_string()]
    );
}

#[gpui_kit::test]
fn context_menu_stays_inside_the_window(cx: &mut TestAppContext) {
    let (window, state, _order) = seeded(Config::default(), cx);

    in_app(cx, &state, |s, cx| {
        s.menu = Some(Menu {
            x: 1395.0,
            y: 895.0,
            kind: MenuKind::Messages,
        });
        cx.notify();
    });
    cx.run_until_parked();

    let bounds = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find("context-menu").bounds()
        })
        .unwrap();

    assert!(bounds.origin.x >= px(0.0), "left overflow: {bounds:?}");
    assert!(bounds.origin.y >= px(0.0), "top overflow: {bounds:?}");
    assert!(
        bounds.right() <= px(1400.0),
        "right overflow past 1400: {bounds:?}"
    );
    assert!(
        bounds.bottom() <= px(900.0),
        "bottom overflow past 900: {bounds:?}"
    );
}

#[gpui_kit::test]
fn reader_cache_skips_recompute_on_unrelated_state_notify(cx: &mut TestAppContext) {
    let (window, state, order) = seeded(Config::default(), cx);
    let key = order[0].clone();
    let msg_ref = MsgRef::parse(&key).unwrap();
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    let mut remote_body = make_body(
        None,
        Some(r#"<p style="color:red">Hello</p><img src="http://127.0.0.1:9/pixel.png">"#),
    );
    remote_body.email_id = msg_ref.id.clone();
    store.put_body(&msg_ref.account_id, &remote_body).unwrap();

    // 1. Select an HTML message with remote image in Mail mode: off-thread
    //    load_body performs 1 worker clean, and foreground render hits RenderCache with 0 cleans.
    let worker_before = cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst));

    in_app(cx, &state, |s, cx| s.click_email(&key, Click::Plain, cx));
    cx.run_until_parked();

    let worker_after = cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst));
    assert_eq!(
        worker_after - worker_before,
        1,
        "off-thread load_body pre-render must perform a single ammonia clean pass"
    );

    let (has_remote_bar, cleans) = posto_core::html::count_cleans_on_thread(|| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("remote-bar").is_some()
        })
        .unwrap()
    });
    assert!(cx.read(|cx| {
        state
            .read(cx)
            .body
            .as_ref()
            .is_some_and(|(r, _)| *r == msg_ref)
    }));
    assert_eq!(
        cleans, 0,
        "Mail mode render after off-thread pre-render must perform 0 foreground cleans"
    );
    assert!(has_remote_bar, "remote-bar should appear for remote image");

    // 2. Unrelated AppState update -> 0 cleans on re-render.
    let ((), cleans) = posto_core::html::count_cleans_on_thread(|| {
        in_app(cx, &state, |s, cx| s.set_status("hi", cx));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    });
    assert_eq!(
        cleans, 0,
        "unrelated state notification must not re-sanitise the body"
    );

    // 3. Toggle reader_mode = true -> 1 clean pass (first render of reader variant).
    let ((), cleans) = posto_core::html::count_cleans_on_thread(|| {
        in_app(cx, &state, |s, cx| {
            s.reader_mode = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    });
    assert_eq!(
        cleans, 1,
        "reader mode render must perform a single ammonia clean pass"
    );

    // Return to Mail mode -> 0 cleans (LRU RenderCache hit!) and remote-bar returns.
    let (has_remote_bar, cleans) = posto_core::html::count_cleans_on_thread(|| {
        in_app(cx, &state, |s, cx| {
            s.reader_mode = false;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("remote-bar").is_some()
        })
        .unwrap()
    });
    assert_eq!(
        cleans, 0,
        "toggling back to Mail mode must hit RenderCache with 0 cleans"
    );
    assert!(has_remote_bar);

    // 4. Replace body under the same MsgRef via set_body -> 1 clean pass and remote-bar disappears.
    let (has_remote_bar, cleans) = posto_core::html::count_cleans_on_thread(|| {
        in_app(cx, &state, |s, cx| {
            s.set_body(
                msg_ref.clone(),
                make_body(None, Some("<p>No remote content now</p>")),
            );
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find("remote-bar").is_some()
        })
        .unwrap()
    });
    assert_eq!(
        cleans, 1,
        "set_body for same MsgRef must invalidate cache via body_content_rev"
    );
    assert!(
        !has_remote_bar,
        "remote-bar must disappear after replacing with a local-only body"
    );
}

#[gpui_kit::test]
fn reader_scroll_reset_keyboard_scroll_and_applied_badge(cx: &mut TestAppContext) {
    use std::collections::BTreeMap;

    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    ui.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "default".into(),
                id: "inbox".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 3,
                unread: 3,
            },
            Mailbox {
                account_id: "default".into(),
                id: "archive".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 0,
                unread: 0,
            },
        ])
        .unwrap();

    let make_email = |id: &str, ts: &str, subject: &str| EmailSummary {
        account_id: "default".into(),
        id: id.into(),
        thread_id: format!("t-{id}"),
        received_at: ts.into(),
        from: vec![Address {
            name: Some("Alice".into()),
            email: "alice@example.com".into(),
        }],
        to: vec![Address {
            name: None,
            email: "me@example.com".into(),
        }],
        cc: vec![],
        subject: subject.into(),
        preview: String::new(),
        size: 100,
        has_attachment: false,
        mailbox_ids: vec!["inbox".into()],
        keywords: vec![],
    };

    ui.store
        .upsert_emails(&[
            make_email("e1", "2026-10-12T12:00:00Z", "Long classified message"),
            make_email("e2", "2026-10-12T11:00:00Z", "Long unclassified message"),
            make_email("e3", "2026-10-12T10:00:00Z", "Short message"),
        ])
        .unwrap();

    let long_body = |tag: &str| -> String {
        (0..100)
            .map(|i| format!("{tag} line {i:03} with enough content to overflow the reader pane"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    for (id, text) in [
        ("e1", long_body("First")),
        ("e2", long_body("Second")),
        ("e3", "Just one short line.".to_string()),
    ] {
        let mut body = make_body(Some(&text), None);
        body.email_id = id.into();
        ui.store.put_body("default", &body).unwrap();
    }

    // Seed an APPLIED classification on e1; leave e2 unclassified.
    ui.store
        .put_classification(&Classified {
            account_id: "default".into(),
            email_id: "e1".into(),
            tray: "receipts".into(),
            probs: BTreeMap::from([("receipts".into(), 0.88), ("promotional".into(), 0.12)]),
            urgency: 2,
            personal: 0.1,
            action: 0.1,
            unsure: false,
            model: "jev-latest".into(),
            input_tokens: 120,
            classified_at: "2026-10-12T12:01:00Z".into(),
            corrected_tray: None,
            applied: true,
            apply_error: None,
        })
        .unwrap();

    let (window, state) = setup(ui, cx);
    let reader = cx
        .update_window(window, |_, window, cx| {
            Root::read(window, cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("window root view is Shell")
                .read(cx)
                .reader()
        })
        .unwrap();

    let scroll_metrics = |cx: &mut TestAppContext| {
        cx.read(|cx| {
            let r = reader.read(cx);
            let handle = r.body_scroll();

            (
                handle.offset().y,
                ScrollbarHandle::viewport_bounds(handle).size.height,
                ScrollbarHandle::content_size(handle).height,
            )
        })
    };
    let select_msg = |cx: &mut TestAppContext, key: &str| {
        let msg_ref = MsgRef::parse(key).unwrap();

        in_app(cx, &state, |s, cx| s.click_email(key, Click::Plain, cx));
        drive(cx, window, &state, |s| {
            s.body.as_ref().is_some_and(|(r, _)| *r == msg_ref)
        });
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    let focus_body = |cx: &mut TestAppContext| {
        cx.update_window(window, |_, window, cx| {
            let handle = reader.read(cx).body_focus_handle().clone();

            window.focus(&handle, cx);
            window.render_frame(cx);
            assert_eq!(window.find("reader-body").focused(), Some(true));
        })
        .unwrap();
    };

    // 1. Select e1: applied classification badge renders and body overflows viewport.
    select_msg(cx, "default/e1");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("reader-classification").is_some(),
            "applied classification badge must render in reader header"
        );
    })
    .unwrap();
    assert!(
        texts_in(cx, window, "reader-classification")
            .concat()
            .contains("Receipts · 88%")
    );

    let (y0, vp_h, content_h) = scroll_metrics(cx);
    assert_eq!(y0, px(0.0));
    assert!(
        content_h > vp_h && vp_h > px(0.0),
        "long body must overflow viewport: content={content_h:?} viewport={vp_h:?}"
    );

    // 2. Focus reader-body, press Space -> scrolls down; unrelated AppState notify keeps offset.
    focus_body(cx);
    cx.update_window(window, |_, window, cx| {
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (y_after_space, _, _) = scroll_metrics(cx);
    assert!(
        y_after_space < px(0.0),
        "Space in ReaderBody must scroll down, got {y_after_space:?}"
    );

    in_app(cx, &state, |s, cx| s.set_status("unrelated status", cx));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(
        scroll_metrics(cx).0,
        y_after_space,
        "unrelated AppState notify must not reset reader scroll offset"
    );

    // 3. Press PageDown / Space repeatedly until bottom -> clamps exactly at -max_scroll.
    for i in 0..40 {
        let key = if i % 2 == 0 { "pagedown" } else { "space" };

        cx.update_window(window, |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
    }

    let (y_bottom, vp_h, content_h) = scroll_metrics(cx);
    let max_scroll = (content_h - vp_h).max(px(0.0));

    assert!(max_scroll > px(0.0));
    assert_eq!(
        y_bottom, -max_scroll,
        "bottom scroll must clamp exactly at -max_scroll ({:?}), got {y_bottom:?}",
        -max_scroll
    );

    // Extra PageDown at bottom stays clamped at exact -max_scroll immediately
    // inside the same window update, before any render/layout re-clamp.
    cx.update_window(window, |_, window, cx| {
        let keystroke = Keystroke::parse("pagedown").unwrap();
        assert!(
            window.dispatch_keystroke(keystroke, cx),
            "PageDown keystroke must be handled by ReaderBody"
        );
        assert_eq!(
            reader.read(cx).body_scroll().offset().y,
            -max_scroll,
            "extra PageDown at bottom must clamp inside scroll_page without overshooting"
        );
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(scroll_metrics(cx).0, -max_scroll);

    // 4. Press Shift+Space / PageUp repeatedly -> moves up and clamps at px(0.0).
    cx.update_window(window, |_, window, cx| {
        window.press("shift-space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    let y_up_one = scroll_metrics(cx).0;
    assert!(
        y_up_one > y_bottom,
        "Shift+Space must scroll up from {y_bottom:?}, got {y_up_one:?}"
    );

    for i in 0..40 {
        let key = if i % 2 == 0 { "pageup" } else { "shift-space" };

        cx.update_window(window, |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    assert_eq!(
        scroll_metrics(cx).0,
        px(0.0),
        "PageUp/Shift+Space must clamp at px(0.0)"
    );

    // 5. Scroll down on long e1, then switch directly to long e2 (with e2's body
    //    already ready before the next frame, so no intermediate Loading frame
    //    clamps scroll) -> scroll resets to 0.0 and badge is absent.
    let e2_ref = MsgRef::new("default", "e2");
    let e2_body = cx
        .read(|cx| state.read(cx).backend.store.body("default", "e2").unwrap())
        .unwrap();

    cx.update_window(window, |_, window, cx| {
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(scroll_metrics(cx).0 < px(0.0));

    in_app(cx, &state, |s, cx| {
        s.click_email("default/e2", Click::Plain, cx);
        s.set_body(e2_ref.clone(), e2_body.clone());
        cx.notify();
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("reader-classification").is_none(),
            "unclassified message must not show classification badge"
        );
    })
    .unwrap();
    assert_eq!(
        scroll_metrics(cx).0,
        px(0.0),
        "switching to another long message must reset scroll offset to 0.0"
    );

    // 6. Scroll down on long e2, clear selection (None), reselect e2 with body ready -> resets to 0.0.
    focus_body(cx);
    cx.update_window(window, |_, window, cx| {
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(scroll_metrics(cx).0 < px(0.0));

    in_app(cx, &state, |s, cx| {
        s.selection = Selection::default();
        cx.notify();
    });
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("reader-body").is_none());
    })
    .unwrap();

    in_app(cx, &state, |s, cx| {
        s.click_email("default/e2", Click::Plain, cx);
        s.set_body(e2_ref, e2_body);
        cx.notify();
    });
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(
        scroll_metrics(cx).0,
        px(0.0),
        "clearing selection and reselecting the same message must reset scroll offset to 0.0"
    );

    // 7. Short 1-line body stays at 0.0 for all four scroll keys.
    select_msg(cx, "default/e3");
    focus_body(cx);
    for key in ["space", "pagedown", "shift-space", "pageup"] {
        cx.update_window(window, |_, window, cx| {
            window.press(key, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(
            scroll_metrics(cx).0,
            px(0.0),
            "short body must stay at 0.0 after pressing {key}"
        );
    }

    // 8. Space in focused search Input or Space/PageDown in an open Modal never scrolls reader-body.
    select_msg(cx, "default/e1");
    assert_eq!(scroll_metrics(cx).0, px(0.0));

    cx.update_window(window, |_, window, cx| {
        window.click("search", cx);
        assert_eq!(window.find("search").focused(), Some(true));
        window.press("space", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        scroll_metrics(cx).0,
        px(0.0),
        "Space inside search Input must not scroll reader-body"
    );

    in_app(cx, &state, |s, cx| {
        s.clear_search(cx);
        s.dispatch(Action::Move, false, cx);
    });
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("picker").is_some());
        window.press("space", cx);
        window.press("pagedown", cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        scroll_metrics(cx).0,
        px(0.0),
        "Space/PageDown while a modal is open must not scroll reader-body"
    );
}

#[gpui_kit::test]
fn context_menu_handles_single_mixed_and_short_viewport(cx: &mut TestAppContext) {
    // Part 1: Pure helper assertions for 0, 1 (unread/unflagged & read/flagged),
    // and 2 (mixed & all read+flagged) selections.
    let km = Keymap::defaults();
    let email = |id: &str, read: bool, flagged: bool| {
        let mut keywords = Vec::new();
        if read {
            keywords.push("$seen".into());
        }
        if flagged {
            keywords.push("$flagged".into());
        }

        EmailSummary {
            account_id: "default".into(),
            id: id.into(),
            thread_id: format!("t-{id}"),
            received_at: "2026-10-12T10:00:00Z".into(),
            from: vec![],
            to: vec![],
            cc: vec![],
            subject: id.into(),
            preview: String::new(),
            size: 10,
            has_attachment: false,
            mailbox_ids: vec!["inbox".into()],
            keywords,
        }
    };
    let shape = |items: Vec<(&'static str, String, Action, Option<String>)>| {
        items
            .into_iter()
            .map(|(id, label, action, _)| (id, label, action))
            .collect::<Vec<_>>()
    };

    assert!(message_menu_items(&[], &km).is_empty());

    let unread_unflagged = email("u", false, false);
    let read_flagged = email("rf", true, true);
    let read_flagged_2 = email("rf2", true, true);

    let single_unread = message_menu_items(&[&unread_unflagged], &km);
    assert!(
        single_unread.iter().all(|(_, _, _, chord)| chord.is_some()),
        "default keymap should provide chord hints for every menu action: {single_unread:?}"
    );
    assert_eq!(
        shape(single_unread),
        vec![
            ("menu-reply", "Reply".into(), Action::Reply),
            ("menu-reply-all", "Reply all".into(), Action::ReplyAll),
            ("menu-toggle-read", "Mark read".into(), Action::ToggleRead),
            ("menu-toggle-flag", "Flag".into(), Action::ToggleFlag),
            ("menu-move", "Move…".into(), Action::Move),
            ("menu-label", "Labels…".into(), Action::Label),
            ("menu-classify", "Classify as…".into(), Action::Classify),
            ("menu-archive", "Archive".into(), Action::Archive),
            ("menu-junk", "Junk".into(), Action::Junk),
            ("menu-delete", "Delete".into(), Action::Delete),
        ]
    );

    assert_eq!(
        shape(message_menu_items(&[&read_flagged], &km)),
        vec![
            ("menu-reply", "Reply".into(), Action::Reply),
            ("menu-reply-all", "Reply all".into(), Action::ReplyAll),
            ("menu-toggle-read", "Mark unread".into(), Action::ToggleRead),
            ("menu-toggle-flag", "Unflag".into(), Action::ToggleFlag),
            ("menu-move", "Move…".into(), Action::Move),
            ("menu-label", "Labels…".into(), Action::Label),
            ("menu-classify", "Classify as…".into(), Action::Classify),
            ("menu-archive", "Archive".into(), Action::Archive),
            ("menu-junk", "Junk".into(), Action::Junk),
            ("menu-delete", "Delete".into(), Action::Delete),
        ]
    );

    assert_eq!(
        shape(message_menu_items(&[&read_flagged, &unread_unflagged], &km)),
        vec![
            ("menu-toggle-read", "Mark read".into(), Action::ToggleRead),
            ("menu-toggle-flag", "Flag".into(), Action::ToggleFlag),
            ("menu-move", "Move…".into(), Action::Move),
            ("menu-label", "Labels…".into(), Action::Label),
            ("menu-classify", "Classify as…".into(), Action::Classify),
            ("menu-archive", "Archive".into(), Action::Archive),
            ("menu-junk", "Junk".into(), Action::Junk),
            ("menu-delete", "Delete".into(), Action::Delete),
        ]
    );

    assert_eq!(
        shape(message_menu_items(&[&read_flagged, &read_flagged_2], &km)),
        vec![
            ("menu-toggle-read", "Mark unread".into(), Action::ToggleRead),
            ("menu-toggle-flag", "Unflag".into(), Action::ToggleFlag),
            ("menu-move", "Move…".into(), Action::Move),
            ("menu-label", "Labels…".into(), Action::Label),
            ("menu-classify", "Classify as…".into(), Action::Classify),
            ("menu-archive", "Archive".into(), Action::Archive),
            ("menu-junk", "Junk".into(), Action::Junk),
            ("menu-delete", "Delete".into(), Action::Delete),
        ]
    );

    // Part 2: UI test in a short 900×420 window.
    let mut cfg = Config::default();

    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);

    ui.ui_test = true;
    ui.store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "default".into(),
                id: "inbox".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 2,
                unread: 1,
            },
            Mailbox {
                account_id: "default".into(),
                id: "archive".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 1,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "default".into(),
                id: "trash".into(),
                name: "Trash".into(),
                role: Some("trash".into()),
                parent_id: None,
                sort_order: 2,
                total: 2,
                unread: 0,
            },
            Mailbox {
                account_id: "default".into(),
                id: "lbl".into(),
                name: "Work".into(),
                role: None,
                parent_id: None,
                sort_order: 3,
                total: 1,
                unread: 0,
            },
        ])
        .unwrap();

    let mut m1 = email("m1", true, true);
    m1.received_at = "2026-10-12T12:00:00Z".into();
    let mut m2 = email("m2", false, false);
    m2.received_at = "2026-10-12T11:00:00Z".into();
    let mut t_only = email("t-only", true, false);
    t_only.received_at = "2026-10-12T12:00:00Z".into();
    t_only.mailbox_ids = vec!["trash".into()];
    let mut t_labelled = email("t-lbl", true, false);
    t_labelled.received_at = "2026-10-12T11:00:00Z".into();
    t_labelled.mailbox_ids = vec!["trash".into(), "lbl".into()];

    ui.store
        .upsert_emails(&[m1, m2, t_only, t_labelled])
        .unwrap();

    let store = ui.store.clone();
    let (window, state) = setup(ui, cx);

    cx.simulate_window_resize(window, size(px(900.0), px(420.0)));
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.viewport_size(), size(px(900.0), px(420.0)));
    })
    .unwrap();

    let right_click_row = |cx: &mut TestAppContext, key: &str| {
        let row_id = ElementId::from((ElementId::from("row"), SharedString::from(key.to_string())));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let center = window.find(row_id).bounds().center();
            window.pointer_down(center, MouseButton::Right, cx);
            window.pointer_up(center, MouseButton::Right, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // Select mixed 2-row selection and right-click inside selection.
    in_app(cx, &state, |s, cx| {
        s.click_email("default/m1", Click::Plain, cx);
        s.click_email("default/m2", Click::Toggle, cx);
    });
    right_click_row(cx, "default/m2");

    let bounds = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.find("context-menu").bounds()
        })
        .unwrap();

    assert!(bounds.origin.x >= px(0.0), "left overflow: {bounds:?}");
    assert!(bounds.origin.y >= px(0.0), "top overflow: {bounds:?}");
    assert!(
        bounds.right() <= px(900.0),
        "right overflow past 900: {bounds:?}"
    );
    assert!(
        bounds.bottom() <= px(420.0),
        "bottom overflow past 420: {bounds:?}"
    );

    let click_menu_item = |cx: &mut TestAppContext, id: &'static str, expected_label: &str| {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let el = window.find(id);
            assert_eq!(
                el.label(),
                Some(expected_label),
                "unexpected label on context-menu item {id}"
            );
            let center = el.bounds().center();
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };

    // Both read transitions: Mark read -> both read -> Mark unread -> both unread.
    click_menu_item(cx, "menu-toggle-read", "Mark read");
    assert!(!store.email("default", "m1").unwrap().unwrap().is_unread());
    assert!(!store.email("default", "m2").unwrap().unwrap().is_unread());

    right_click_row(cx, "default/m2");
    click_menu_item(cx, "menu-toggle-read", "Mark unread");
    assert!(store.email("default", "m1").unwrap().unwrap().is_unread());
    assert!(store.email("default", "m2").unwrap().unwrap().is_unread());

    // Both flag transitions: Flag -> both flagged -> Unflag -> both unflagged.
    right_click_row(cx, "default/m2");
    click_menu_item(cx, "menu-toggle-flag", "Flag");
    assert!(store.email("default", "m1").unwrap().unwrap().is_flagged());
    assert!(store.email("default", "m2").unwrap().unwrap().is_flagged());

    right_click_row(cx, "default/m2");
    click_menu_item(cx, "menu-toggle-flag", "Unflag");
    assert!(!store.email("default", "m1").unwrap().unwrap().is_flagged());
    assert!(!store.email("default", "m2").unwrap().unwrap().is_flagged());

    // Move… closes context menu and opens Move picker.
    right_click_row(cx, "default/m2");
    click_menu_item(cx, "menu-move", "Move…");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("context-menu").is_none());
        assert!(window.try_find("picker").is_some());
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Switch to Trash to test Delete on Trash-only vs Trash-plus-label rows.
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Mailbox {
                account_id: "default".into(),
                id: "trash".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();

    // (a) Trash-only row -> Delete opens permanent-delete confirm modal.
    right_click_row(cx, "default/t-only");
    click_menu_item(cx, "menu-delete", "Delete");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("confirm").is_some(),
            "deleting a Trash-only row from context menu must open permanent-delete confirm"
        );
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // (b) Trash-plus-label row -> Delete moves to Trash-only without permanent-delete confirm.
    right_click_row(cx, "default/t-lbl");
    click_menu_item(cx, "menu-delete", "Delete");
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("confirm").is_none(),
            "deleting a single Trash-plus-label row must move to Trash-only without confirm"
        );
    })
    .unwrap();
    assert_eq!(
        store
            .email("default", "t-lbl")
            .unwrap()
            .unwrap()
            .mailbox_ids,
        vec!["trash".to_string()]
    );
}

#[gpui_kit::test]
fn newsletter_html_strips_preheaders_unwraps_layout_and_renders_cards_and_buttons(
    cx: &mut TestAppContext,
) {
    let (window, state, order) = seeded(Config::default(), cx);
    let hero_b64 = base64::engine::general_purpose::STANDARD.encode(PNG_1X1);
    let filler_notes: String = (1..=30)
        .map(|i| {
            format!("<p>Archive note {i}: additional newsletter details for scroll paging.</p>")
        })
        .collect();
    let newsletter_html = format!(
        r##"
        <div style="display:none;max-height:0;overflow:hidden">Secret Preheader Preview</div>
        <img src="https://tracker.example/pixel.gif" width="1" height="1" alt="Tracker">
        <table role="presentation" width="600">
          <tr>
            <td>
              <table width="100%">
                <tr>
                  <td>
                    <p><a href="https://shop.example/hero"><img src="data:image/png;base64,{hero_b64}" width="80" alt="Hero Banner" style="border-radius:12px"></a></p>
                    <h1>Autumn Dispatch</h1>
                    <p>Limited offer: $29.99 (save $10.00) with a<strong>!</strong>b and <strong>a</strong><strong>b</strong>.</p>
                    <p><a href="https://shop.example/v45" style="display:inline-block;background-color:#16745e;padding:12px 20px;border-radius:8px;color:#fff">Buy Now</a></p>
                    <table style="background-color:#f4f4f5;border:1px solid #d4d4d8;border-radius:12px">
                      <tr><td style="padding:20px"><h3>Member Perk</h3><p>Priority support included.</p></td></tr>
                    </table>
                    <p><a href="https://shop.example/v45" style="display:inline-block;background-color:#16745e;padding:12px 20px;border-radius:8px;color:#fff">Buy Now</a></p>
                    <hr>
                    <p><small>Sent by Posto Press · Footer Notice</small></p>
                    {filler_notes}
                  </td>
                </tr>
              </table>
            </td>
          </tr>
        </table>
        "##
    );

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some(&newsletter_html)),
    );

    let second_ref = MsgRef::parse(&order[1]).unwrap();
    let store = cx.read(|cx| state.read(cx).backend.store.clone());
    let mut second_body = make_body(
        None,
        Some(
            r#"<div style="display:none">Second Hidden Preheader</div><p>Second newsletter body</p>"#,
        ),
    );
    second_body.email_id = second_ref.id.clone();
    store
        .put_body(&second_ref.account_id, &second_body)
        .unwrap();

    let texts = texts_in(cx, window, "reader-body");
    let joined = texts.concat();

    assert!(
        !joined.contains("Secret Preheader Preview"),
        "hidden preheader leaked into reader-body: {texts:?}"
    );
    for expected in [
        "Autumn Dispatch",
        "$29.99",
        "$10.00",
        "a!b",
        "ab",
        "Member Perk",
        "Priority support included.",
        "Sent by Posto Press",
    ] {
        assert!(
            joined.contains(expected),
            "expected {expected:?} in reader-body texts: {texts:?}"
        );
    }
    assert!(
        !joined.contains("**"),
        "raw bold markers leaked into reader-body texts: {texts:?}"
    );

    // Linked hero image renders as a keyboard-accessible button with its alt label.
    let _hero_btn = button(cx, window, "Hero Banner");

    // Both identical CTA buttons render without duplicate-ID panic.
    let first_cta_center = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let buy_buttons: Vec<_> = window
                .find_all_by_role(Role::Button)
                .into_iter()
                .filter(|el| el.visible() && el.label() == Some("Buy Now"))
                .collect();
            assert_eq!(
                buy_buttons.len(),
                2,
                "expected 2 distinct 'Buy Now' CTA buttons, found {}: {buy_buttons:?}",
                buy_buttons.len()
            );
            buy_buttons[0].bounds().center()
        })
        .unwrap();

    // Clicking the CTA button dispatches through link_action (UI test toast).
    cx.update_window(window, |_, window, cx| {
        window.pointer_down(first_cta_center, MouseButton::Left, cx);
        window.pointer_up(first_cta_center, MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Would open https://shop.example/v45"
    );

    // Keyboard focus helper: focus `reader-body`, Tab to a visible button with
    // `label`, and press `key` ("enter" or "space").
    let tab_and_activate = |cx: &mut TestAppContext, label: &str, key: &str| -> bool {
        in_app(cx, &state, |s, cx| {
            s.status.clear();
            cx.notify();
        });
        cx.run_until_parked();

        let reached = cx
            .update_window(window, |_, window, cx| {
                let root = window
                    .root::<Root>()
                    .expect("Root window")
                    .expect("Root entity");
                let shell = root
                    .read(cx)
                    .view()
                    .clone()
                    .downcast::<Shell>()
                    .expect("Shell view");
                let reader_focus = shell.read(cx).reader().read(cx).body_focus_handle().clone();

                reader_focus.focus(window, cx);
                window.render_frame(cx);

                let mut on_target = false;
                for _ in 0..12 {
                    window.press("tab", cx);
                    window.render_frame(cx);
                    let focused = window.find_all_by_role(Role::Button).into_iter().any(|el| {
                        el.visible() && el.label() == Some(label) && el.focused() == Some(true)
                    });
                    if focused {
                        on_target = true;
                        break;
                    }
                }
                if on_target {
                    window.press(key, cx);
                    window.render_frame(cx);
                }
                on_target
            })
            .unwrap();
        cx.run_until_parked();
        reached
    };

    // Tab + Enter on CTA button activates through link_action.
    assert!(
        tab_and_activate(cx, "Buy Now", "enter"),
        "Tab did not reach a 'Buy Now' CTA button"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Would open https://shop.example/v45",
        "Enter on focused CTA button must dispatch link_action"
    );

    // Tab + Space on CTA button activates instead of being eaten by ReaderBody paging.
    assert!(
        tab_and_activate(cx, "Buy Now", "space"),
        "Tab did not reach a 'Buy Now' CTA button for Space activation"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Would open https://shop.example/v45",
        "Space on focused CTA button must dispatch link_action"
    );

    // Tab + Space on linked hero image button activates instead of paging.
    assert!(
        tab_and_activate(cx, "Hero Banner", "space"),
        "Tab did not reach the 'Hero Banner' linked hero button for Space activation"
    );
    assert_eq!(
        cx.read(|cx| state.read(cx).status.clone()),
        "Would open https://shop.example/hero",
        "Space on focused linked hero button must dispatch link_action"
    );

    // Space still pages when `reader-body` itself holds focus.
    let (scroll_before, scroll_after) = cx
        .update_window(window, |_, window, cx| {
            let root = window
                .root::<Root>()
                .expect("Root window")
                .expect("Root entity");
            let shell = root
                .read(cx)
                .view()
                .clone()
                .downcast::<Shell>()
                .expect("Shell view");
            let reader = shell.read(cx).reader().clone();
            let reader_focus = reader.read(cx).body_focus_handle().clone();

            reader
                .read(cx)
                .body_scroll()
                .set_offset(point(px(0.0), px(0.0)));
            reader_focus.focus(window, cx);
            window.render_frame(cx);
            let before = reader.read(cx).body_scroll().offset().y;

            window.press("space", cx);
            window.render_frame(cx);
            let after = reader.read(cx).body_scroll().offset().y;

            // Reset scroll back to top before toggling Reader Mode.
            reader
                .read(cx)
                .body_scroll()
                .set_offset(point(px(0.0), px(0.0)));
            window.render_frame(cx);

            (before, after)
        })
        .unwrap();
    assert_eq!(scroll_before, px(0.0));
    assert!(
        scroll_after < px(0.0),
        "Space with ReaderBody focused must scroll down, got {scroll_after:?}"
    );

    // Toggle Reader Mode: preheader remains hidden and #reader-column replaces #mail-html.
    click_button(cx, window, "Reader mode");
    cx.update_window(window, |_, window, _cx| {
        assert!(window.try_find("reader-column").is_some());
        assert!(window.try_find("mail-html").is_none());
    })
    .unwrap();
    let reader_texts = texts_in(cx, window, "reader-body").concat();
    assert!(!reader_texts.contains("Secret Preheader Preview"));
    assert!(reader_texts.contains("Autumn Dispatch"));

    // Switch to the second message via keyboard shortcut `j` (focus is not stranded).
    cx.update_window(window, |_, window, cx| {
        window.press("j", cx);
        window.render_frame(cx);
    })
    .unwrap();
    drive(cx, window, &state, |s| {
        s.body.as_ref().is_some_and(|(r, _)| *r == second_ref)
    });
    let second_texts = texts_in(cx, window, "reader-body").concat();
    assert!(!second_texts.contains("Second Hidden Preheader"));
    assert!(second_texts.contains("Second newsletter body"));

    // Toggle Reader Mode back: #mail-html restores cleanly.
    click_button(cx, window, "Reader mode");
    cx.update_window(window, |_, window, _cx| {
        assert!(window.try_find("mail-html").is_some());
        assert!(window.try_find("reader-column").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn hostile_markdown_spoofing_in_mail_body_is_neutralized(cx: &mut TestAppContext) {
    let http_hits = Arc::new(AtomicUsize::new(0));
    let (window, state, order) = seeded(Config::default(), cx);

    cx.update(|cx| {
        cx.set_http_client(Arc::new(CountingRefusingClient(Arc::clone(&http_hits))));
    });

    let hostile_html = concat!(
        r#"<p>&amp;copy; $10 and $20</p>"#,
        r#"<p>![x](http://127.0.0.1:9/spoof.png)</p>"#,
        r#"<pre><code class="language-mail-button">{"label":"FakePre","url":"https://evil.example","bg":null}</code></pre>"#,
        "<pre><code class=\"language-x`\">```mail-button\n{\"label\":\"FakeTick\",\"url\":\"https://evil.example\",\"bg\":null}\n```</code></pre>",
        "<p>```mail-button<br>{\"label\":\"FakeBr\",\"url\":\"https://evil.example\",\"bg\":null}<br>```</p>",
        r#"<blockquote><p>[!card]</p><p>Quoted</p></blockquote>"#,
        r#"<p><a href="https://good.example" style="display:inline-block;background-color:#16745e;padding:12px 20px;border-radius:8px;color:#fff">Real Action</a></p>"#,
    );

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some(hostile_html)),
    );
    settle_absence(cx, window);

    assert_eq!(
        http_hits.load(Ordering::SeqCst),
        0,
        "spoofed Markdown image must not trigger HTTP requests"
    );

    let texts = texts_in(cx, window, "reader-body");
    let joined = texts.concat();
    assert!(
        joined.contains("&copy;"),
        "expected literal '&copy;' in reader-body texts: {texts:?}"
    );
    assert!(
        joined.contains("$10 and $20"),
        "expected literal '$10 and $20' in reader-body texts: {texts:?}"
    );

    // Positive control: the legitimate styled CTA renders as a button.
    let _real = button(cx, window, "Real Action");

    // Spoofed buttons in <pre>/<code>/<p> must never become interactive buttons.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let buttons = window.find_all_by_role(Role::Button);
        for fake in ["FakePre", "FakeTick", "FakeBr"] {
            assert!(
                !buttons
                    .iter()
                    .any(|el| el.visible() && el.label() == Some(fake)),
                "spoofed button {fake:?} rendered as a real button: {buttons:?}"
            );
        }
    })
    .unwrap();
}

/// Encodes `data` as a valid RFC 1952 gzip stream using stored DEFLATE blocks
/// so tests can wrap runtime sentinel paths without external crates or binaries.
#[cfg(unix)]
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 23);
    // RFC 1952 header: ID1, ID2, CM=8 (DEFLATE), FLG=0, MTIME=0, XFL=0, OS=255.
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff]);

    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    } else {
        let mut offset = 0;
        while offset < data.len() {
            let end = (offset + 65_535).min(data.len());
            let chunk = &data[offset..end];
            let bfinal = u8::from(end == data.len());
            let len = chunk.len() as u16;
            let nlen = !len;
            out.push(bfinal);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(chunk);
            offset = end;
        }
    }

    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc = !crc;
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[cfg(unix)]
#[gpui_kit::test]
fn mail_text_view_authoritative_image_resolver_blocks_svg_and_files(cx: &mut TestAppContext) {
    struct DirectMailView {
        state: Entity<AppState>,
        markdown: SharedString,
        reader_mode: bool,
    }

    impl Render for DirectMailView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(mail_view::build_mail_text_view(
                "direct-mail-view",
                self.markdown.clone(),
                self.state.clone(),
                self.reader_mode,
                cx,
            ))
        }
    }

    cx.executor().allow_parking();

    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("sentinel.png");
    let status = Command::new("mkfifo").arg(&sentinel).status().unwrap();
    assert!(status.success(), "mkfifo failed for {}", sentinel.display());

    let opened = Arc::new(AtomicBool::new(false));
    let teardown = Arc::new(AtomicBool::new(false));
    let watcher_path = sentinel.clone();
    let watcher_opened = Arc::clone(&opened);
    let watcher_teardown = Arc::clone(&teardown);
    let watcher = std::thread::spawn(move || {
        while !watcher_teardown.load(Ordering::SeqCst) {
            match OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&watcher_path)
            {
                Ok(mut writer) => {
                    watcher_opened.store(true, Ordering::SeqCst);
                    let _ = writer.write_all(PNG_1X1);
                }
                Err(err) if err.raw_os_error() == Some(libc::ENXIO) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let http_hits = Arc::new(AtomicUsize::new(0));
    let (window, state, order) = seeded(Config::default(), cx);

    cx.update(|cx| {
        cx.set_http_client(Arc::new(CountingRefusingClient(Arc::clone(&http_hits))));
    });

    let sentinel_str = sentinel.to_string_lossy();
    let raw_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20"><image width="20" height="20" xlink:href="{sentinel_str}"/></svg>"#
    );
    let encoded_svg =
        percent_encoding::utf8_percent_encode(&raw_svg, percent_encoding::NON_ALPHANUMERIC)
            .to_string();
    let svg_data_url = format!("data:image/svg+xml,{encoded_svg}");
    let file_url = format!("file://{sentinel_str}");
    let img_svg_json = serde_json::to_string(&MailImage {
        url: svg_data_url.clone(),
        alt: "hero svg".into(),
        link: None,
        width: Some(200),
        height: None,
        rounded: false,
        bg: None,
    })
    .unwrap();
    let img_file_json = serde_json::to_string(&MailImage {
        url: file_url.clone(),
        alt: "hero file".into(),
        link: None,
        width: Some(200),
        height: None,
        rounded: false,
        bg: None,
    })
    .unwrap();
    let img_file_host_json = serde_json::to_string(&MailImage {
        url: format!("file://localhost{sentinel_str}"),
        alt: "hero file localhost".into(),
        link: None,
        width: Some(200),
        height: None,
        rounded: false,
        bg: None,
    })
    .unwrap();
    let icon_row_json = serde_json::to_string(&MailIconRow {
        icons: vec![
            MailIcon {
                url: svg_data_url.clone(),
                alt: "icon svg".into(),
                link: None,
                width: Some(20),
                height: Some(20),
                rounded: false,
            },
            MailIcon {
                url: file_url.clone(),
                alt: "icon file".into(),
                link: None,
                width: Some(20),
                height: Some(20),
                rounded: false,
            },
            MailIcon {
                url: format!("file://localhost{sentinel_str}"),
                alt: "icon file localhost".into(),
                link: None,
                width: Some(20),
                height: Some(20),
                rounded: false,
            },
        ],
    })
    .unwrap();
    let raw_markdown: SharedString = format!(
        "![svg](<{svg_data_url}>)\n\n![file](<{file_url}>)\n\n```mail-image\n{img_svg_json}\n```\n\n```mail-image\n{img_file_json}\n```\n\n```mail-image\n{img_file_host_json}\n```\n\n```mail-icon-row\n{icon_row_json}\n```\n"
    )
    .into();

    // 1. Direct build_mail_text_view boundary check for both normal and Reader modes.
    for reader_mode in [false, true] {
        let md = raw_markdown.clone();
        let st = state.clone();
        let (direct_window, _) = cx
            .update(|cx| {
                let bounds = Bounds {
                    origin: Point::default(),
                    size: size(px(800.0), px(600.0)),
                };
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    cx,
                    |_, cx| {
                        cx.new(|_| DirectMailView {
                            state: st,
                            markdown: md,
                            reader_mode,
                        })
                    },
                )
            })
            .expect("open direct mail view window");

        for _ in 0..5 {
            cx.run_until_parked();
            cx.update_window(direct_window, |_, window, cx| window.render_frame(cx))
                .unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // 2. End-to-end disguised data:image/png payloads (raw SVG and gzipped runtime SVG) through ReaderView.
    let raw_svg_b64 = base64::engine::general_purpose::STANDARD.encode(raw_svg.as_bytes());
    let gzip_svg = gzip_stored(raw_svg.as_bytes());
    let gzip_svg_b64 = base64::engine::general_purpose::STANDARD.encode(&gzip_svg);
    assert!(
        gzip_svg_b64.starts_with("H4sI"),
        "expected RFC 1952 gzip base64 prefix, got {gzip_svg_b64:?}"
    );
    let disguised_raw = format!(
        r#"<p>Disguised raw</p><img src="data:image/png;base64,{raw_svg_b64}" width="400">"#
    );
    let disguised_gzip = format!(
        r#"<p>Disguised gzip</p><img src="data:image/png;base64,{gzip_svg_b64}" width="400">"#
    );

    for (ix, html) in [disguised_raw, disguised_gzip].into_iter().enumerate() {
        for reader_mode in [false, true] {
            in_app(cx, &state, |s, cx| {
                s.reader_mode = reader_mode;
                cx.notify();
            });
            select_first_with_body(cx, window, &state, &order[ix], make_body(None, Some(&html)));

            for _ in 0..5 {
                cx.run_until_parked();
                cx.update_window(window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    teardown.store(true, Ordering::SeqCst);
    watcher.join().unwrap();

    assert!(
        !opened.load(Ordering::SeqCst),
        "mail image opened local sentinel file {}",
        sentinel.display()
    );
    assert_eq!(
        http_hits.load(Ordering::SeqCst),
        0,
        "mail SVG or file:// image reached HTTP client"
    );
}

#[gpui_kit::test]
fn render_cache_lru_hits_on_back_navigation_and_evicts_at_64(cx: &mut TestAppContext) {
    use std::sync::Mutex as StdMutex;

    use posto_core::config::Account;

    use crate::app::{BodyLoadGateAction, BodyLoadKind};
    use crate::views::reader::{BodyView, RENDER_CACHE_CAPACITY, RenderCache, RenderCacheKey};

    let mut cfg = Config::default();
    cfg.accounts[0].id = "a".into();
    cfg.accounts[0].name = "Account A".into();
    cfg.accounts[0].email = "a@example.com".into();
    cfg.add_account(Account::new("b", "b@example.com")).unwrap();
    cfg.accounts[1].name = "Account B".into();
    cfg.sync.refresh_minutes = 0;

    let mut ui = backend_with(cfg);
    ui.ui_test = true;

    let (window, state) = setup(ui, cx);
    let store = cx.read(|cx| state.read(cx).backend.store.clone());

    let mb = |account: &str, id: &str, name: &str, role: Option<&str>| Mailbox {
        account_id: account.into(),
        id: id.into(),
        name: name.into(),
        role: role.map(String::from),
        parent_id: None,
        sort_order: 0,
        total: 0,
        unread: 0,
    };
    let summary = |account: &str, id: &str, received_at: &str, subject: &str| EmailSummary {
        account_id: account.into(),
        id: id.into(),
        thread_id: format!("t-{account}-{id}"),
        received_at: received_at.into(),
        from: vec![Address {
            name: Some("Sender".into()),
            email: "sender@example.org".into(),
        }],
        to: vec![],
        cc: vec![],
        subject: subject.into(),
        preview: String::new(),
        size: 0,
        has_attachment: false,
        mailbox_ids: vec!["in".into()],
        keywords: vec![],
    };

    store
        .upsert_mailboxes(&[
            mb("a", "in", "Inbox", Some("inbox")),
            mb("b", "in", "Inbox", Some("inbox")),
        ])
        .unwrap();
    store
        .upsert_emails(&[
            summary("a", "e1", "2026-10-12T10:05:00Z", "A E1"),
            summary("b", "e1", "2026-10-12T10:04:00Z", "B E1"),
            summary("a", "e2", "2026-10-12T10:03:00Z", "A E2"),
            summary("a", "e3", "2026-10-12T10:02:00Z", "A E3"),
            summary("a", "w1", "2026-10-12T10:01:00Z", "A W1"),
            summary("a", "w2", "2026-10-12T10:00:00Z", "A W2"),
        ])
        .unwrap();

    let put = |account: &str, id: &str, html_body: &str| {
        let mut b = make_body(None, Some(html_body));
        b.email_id = id.into();
        store.put_body(account, &b).unwrap();
    };
    put("a", "e1", "<p>Account A Body</p>");
    put("b", "e1", "<p>Account B Body</p>");
    put("a", "e2", "<p>Stale Rev 0 Body</p>");
    put("a", "e3", "<p>Good Body E3</p>");
    put("a", "w1", "<p>Warm Focus W1</p>");
    put("a", "w2", "<p>Warm Neighbor W2</p>");

    in_app(cx, &state, |s, cx| {
        s.reload_mailboxes(cx);
        s.select_mailbox(
            Folder::Merged {
                key: "role:inbox".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();

    // (a) A -> B -> A hits RenderCache with 0 foreground AND 0 worker cleans,
    //     and identical bare id "e1" in accounts "a" vs "b" do not collide.
    let worker_before = cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst));
    in_app(cx, &state, |s, cx| s.click_email("a/e1", Click::Plain, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst)) - worker_before,
        1
    );
    let (a_text, a_fg_cleans) =
        posto_core::html::count_cleans_on_thread(|| texts_in(cx, window, "reader-body").concat());
    assert_eq!(a_fg_cleans, 0);
    assert!(a_text.contains("Account A Body"), "{a_text}");

    let worker_before = cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst));
    in_app(cx, &state, |s, cx| s.click_email("b/e1", Click::Plain, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst)) - worker_before,
        1,
        "identical bare id e1 in account b must not collide with account a"
    );
    let (b_text, b_fg_cleans) =
        posto_core::html::count_cleans_on_thread(|| texts_in(cx, window, "reader-body").concat());
    assert_eq!(b_fg_cleans, 0);
    assert!(b_text.contains("Account B Body"), "{b_text}");

    // Return to a/e1: 0 worker cleans AND 0 foreground cleans!
    let worker_before = cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst));
    in_app(cx, &state, |s, cx| s.click_email("a/e1", Click::Plain, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| state.read(cx).worker_render_cleans.load(Ordering::SeqCst)) - worker_before,
        0,
        "returning to a/e1 must hit RenderCache with 0 worker cleans"
    );
    let (a_back_text, a_back_fg_cleans) =
        posto_core::html::count_cleans_on_thread(|| texts_in(cx, window, "reader-body").concat());
    assert_eq!(
        a_back_fg_cleans, 0,
        "returning to a/e1 must hit RenderCache with 0 foreground cleans"
    );
    assert!(a_back_text.contains("Account A Body"), "{a_back_text}");

    // (b) Held-old-body vs direct set_body replacement.
    let (enter_tx, mut enter_rx) = tokio::sync::oneshot::channel();
    let (rel_tx, rel_rx) = tokio::sync::oneshot::channel();
    let slot = Arc::new(StdMutex::new(Some((enter_tx, rel_rx))));
    let slot_hook = slot.clone();
    in_app(cx, &state, |s, _| {
        s.body_load_gate = Some(Arc::new(move |kind| match kind {
            BodyLoadKind::Primary { msg_ref, .. } if msg_ref == MsgRef::new("a", "e2") => slot_hook
                .lock()
                .unwrap()
                .take()
                .map(|(entered, release)| BodyLoadGateAction {
                    entered: Some(entered),
                    release,
                }),
            _ => None,
        }));
    });

    in_app(cx, &state, |s, cx| s.click_email("a/e2", Click::Plain, cx));
    cx.run_until_parked();
    assert!(
        enter_rx.try_recv().is_ok(),
        "primary worker for a/e2 must have entered gate"
    );

    // Directly replace a/e2 via set_body (bumping content_rev to 1 and body_req_gen).
    in_app(cx, &state, |s, cx| {
        s.set_body(
            MsgRef::new("a", "e2"),
            make_body(None, Some("<p>Fresh Replaced Body</p>")),
        );
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        texts_in(cx, window, "reader-body")
            .concat()
            .contains("Fresh Replaced Body")
    );

    // Release the held revision-0 worker and verify both raw body and rendered text stay Fresh.
    let _ = rel_tx.send(None);
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| {
            state
                .read(cx)
                .body
                .as_ref()
                .and_then(|(_, b)| b.html.clone())
        }),
        Some("<p>Fresh Replaced Body</p>".to_string()),
        "stale rev-0 worker must not overwrite raw body set via set_body"
    );
    let after_replace = texts_in(cx, window, "reader-body").concat();
    assert!(
        after_replace.contains("Fresh Replaced Body") && !after_replace.contains("Stale Rev 0"),
        "stale rev-0 worker corrupted rendered text: {after_replace}"
    );

    // (c) Overlapping load_body(a/e3): req_gen_1 fails AFTER req_gen_2 succeeds -> stale error dropped.
    let (e3_enter_tx, mut e3_enter_rx) = tokio::sync::oneshot::channel();
    let (e3_rel_tx, e3_rel_rx) = tokio::sync::oneshot::channel();
    let e3_slot = Arc::new(StdMutex::new(Some((e3_enter_tx, e3_rel_rx))));
    let e3_hook = e3_slot.clone();
    in_app(cx, &state, |s, _| {
        s.body_load_gate = Some(Arc::new(move |kind| match kind {
            BodyLoadKind::Primary { msg_ref, .. } if msg_ref == MsgRef::new("a", "e3") => e3_hook
                .lock()
                .unwrap()
                .take()
                .map(|(entered, release)| BodyLoadGateAction {
                    entered: Some(entered),
                    release,
                }),
            _ => None,
        }));
    });

    in_app(cx, &state, |s, cx| s.click_email("a/e3", Click::Plain, cx));
    cx.run_until_parked();
    assert!(e3_enter_rx.try_recv().is_ok());

    // Start overlapping load_body(a/e3) which is unheld and succeeds immediately.
    in_app(cx, &state, |s, cx| {
        s.load_body(MsgRef::new("a", "e3"), cx).detach();
    });
    cx.run_until_parked();
    assert!(cx.read(|cx| state.read(cx).body_error.is_none()));
    assert!(
        texts_in(cx, window, "reader-body")
            .concat()
            .contains("Good Body E3")
    );

    // Now release the earlier req_gen with an error: stale error must be dropped!
    let _ = e3_rel_tx.send(Some("stale network failure".into()));
    cx.run_until_parked();
    assert!(
        cx.read(|cx| state.read(cx).body_error.is_none()),
        "stale load_body error must be dropped and leave body_error None"
    );

    // (d) Held ±1 speculative warming after folder switch and remote toggle is discarded.
    let w2_ref = MsgRef::new("a", "w2");
    let w2_key = RenderCacheKey {
        msg_ref: w2_ref.clone(),
        content_rev: 0,
        reader_mode: false,
        allow_remote: false,
    };

    // d.1: folder switch discards held warm result.
    let (w_enter_tx, mut w_enter_rx) = tokio::sync::oneshot::channel();
    let (w_rel_tx, w_rel_rx) = tokio::sync::oneshot::channel();
    let w_slot = Arc::new(StdMutex::new(Some((w_enter_tx, w_rel_rx))));
    let w_hook = w_slot.clone();
    in_app(cx, &state, |s, _| {
        s.body_load_gate = Some(Arc::new(move |kind| match kind {
            BodyLoadKind::Warm { msg_ref, .. } if msg_ref == MsgRef::new("a", "w2") => w_hook
                .lock()
                .unwrap()
                .take()
                .map(|(entered, release)| BodyLoadGateAction {
                    entered: Some(entered),
                    release,
                }),
            _ => None,
        }));
    });

    in_app(cx, &state, |s, cx| s.click_email("a/w1", Click::Plain, cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(25));
    cx.run_until_parked();
    assert!(
        w_enter_rx.try_recv().is_ok(),
        "±1 warming worker for a/w2 must enter gate after 25ms debounce"
    );

    in_app(cx, &state, |s, cx| s.select_mailbox(Folder::Triage, cx));
    cx.run_until_parked();
    let _ = w_rel_tx.send(None);
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| state
            .read(cx)
            .render_cache
            .lock()
            .unwrap()
            .contains(&w2_key)),
        "held ±1 warming must be discarded after folder switch"
    );

    // d.2: remote toggle discards held warm result.
    in_app(cx, &state, |s, cx| {
        s.select_mailbox(
            Folder::Merged {
                key: "role:inbox".into(),
            },
            cx,
        );
    });
    cx.run_until_parked();

    let (w2_enter_tx, mut w2_enter_rx) = tokio::sync::oneshot::channel();
    let (w2_rel_tx, w2_rel_rx) = tokio::sync::oneshot::channel();
    let w2_slot = Arc::new(StdMutex::new(Some((w2_enter_tx, w2_rel_rx))));
    let w2_hook = w2_slot.clone();
    in_app(cx, &state, |s, _| {
        s.body_load_gate = Some(Arc::new(move |kind| match kind {
            BodyLoadKind::Warm { msg_ref, .. } if msg_ref == MsgRef::new("a", "w2") => w2_hook
                .lock()
                .unwrap()
                .take()
                .map(|(entered, release)| BodyLoadGateAction {
                    entered: Some(entered),
                    release,
                }),
            _ => None,
        }));
    });

    in_app(cx, &state, |s, cx| s.click_email("a/w1", Click::Plain, cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(25));
    cx.run_until_parked();
    assert!(w2_enter_rx.try_recv().is_ok());

    in_app(cx, &state, |s, cx| {
        s.trust_domain("example.org", cx);
    });
    let _ = w2_rel_tx.send(None);
    cx.run_until_parked();
    assert!(
        !cx.read(|cx| state
            .read(cx)
            .render_cache
            .lock()
            .unwrap()
            .contains(&w2_key)),
        "held ±1 warming must be discarded after remote trust toggle"
    );

    // Clear test gate.
    in_app(cx, &state, |s, _| s.body_load_gate = None);

    // (e) Inserting 65 distinct keys into RenderCache evicts key 0 and keeps len() == 64.
    let mut cache = RenderCache::default();
    assert_eq!(RENDER_CACHE_CAPACITY, 64);
    for i in 0..=RENDER_CACHE_CAPACITY {
        cache.insert(
            RenderCacheKey {
                msg_ref: MsgRef::new("a", &format!("k-{i}")),
                content_rev: 0,
                reader_mode: false,
                allow_remote: false,
            },
            (BodyView::Text(format!("body {i}")), false),
        );
    }
    assert_eq!(cache.len(), RENDER_CACHE_CAPACITY);
    assert!(
        cache
            .get(&RenderCacheKey {
                msg_ref: MsgRef::new("a", "k-0"),
                content_rev: 0,
                reader_mode: false,
                allow_remote: false,
            })
            .is_none(),
        "LRU key 0 must be evicted when inserting 65th distinct entry"
    );
    assert!(
        cache
            .get(&RenderCacheKey {
                msg_ref: MsgRef::new("a", "k-1"),
                content_rev: 0,
                reader_mode: false,
                allow_remote: false,
            })
            .is_some()
    );
    assert!(
        cache
            .get(&RenderCacheKey {
                msg_ref: MsgRef::new("a", "k-64"),
                content_rev: 0,
                reader_mode: false,
                allow_remote: false,
            })
            .is_some()
    );
}

/// Encodes a deterministic valid 8-bit grayscale PNG of size `width × height`
/// using stored zlib blocks so UI tests can verify real decoded raster dimensions.
fn solid_png(width: u32, height: u32) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xedb8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn push_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        let mut crc_input = Vec::with_capacity(4 + data.len());
        crc_input.extend_from_slice(chunk_type);
        crc_input.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }

    let mut raw = Vec::with_capacity((height as usize) * (width as usize + 1));
    for _ in 0..height {
        raw.push(0); // filter type 0 (None)
        raw.resize(raw.len() + width as usize, 0x80);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0;
    while offset < raw.len() {
        let end = (offset + 65_535).min(raw.len());
        let block = &raw[offset..end];
        let bfinal = u8::from(end == raw.len());
        let len = block.len() as u16;
        let nlen = !len;
        zlib.push(bfinal);
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(block);
        offset = end;
    }
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in &raw {
        s1 = (s1 + u32::from(byte)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

#[gpui_kit::test]
fn mjml_email_renders_logo_heading_card_cta_banner_and_horizontal_icon_row(
    cx: &mut TestAppContext,
) {
    let (window, state, order) = seeded(Config::default(), cx);

    let png_200 = solid_png(200, 200);
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_200);
    let png_uri = format!("data:image/png;base64,{png_b64}");

    let mjml_icon = |alt: &str, href: &str, bg: Option<&str>| {
        let bg_css = bg.map_or(String::new(), |c| format!("background:{c};"));
        format!(
            r#"<table role="presentation" style="float:none;display:inline-table;"><tbody><tr><td style="padding:4px;{bg_css}border-radius:3px;"><a href="{href}"><img alt="{alt}" src="{png_uri}" width="20" height="20" style="border-radius:3px;display:block;"></a></td></tr></tbody></table>"#,
        )
    };

    let mjml_html = format!(
        r##"
        <div style="display:none;max-height:0;overflow:hidden;">Hidden Sign-in Preheader</div>
        <table role="presentation" width="100%">
          <tr>
            <td style="font-size:0px;padding:12px 0;">
              <div class="mj-column-per-100" style="font-size:0px;display:inline-block;width:100%;">
                <table role="presentation" width="100%">
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <a href="https://claude.ai"><img alt="Claude Logo" width="112" height="33" src="{png_uri}"></a>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <img alt="Compact Badge" height="60" src="{png_uri}">
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <div style="font-size:28px;font-weight:bold;line-height:36px;">Sign in to Claude</div>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <div style="font-size:15px;line-height:22px;">We received a sign-in request from your device.</div>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <table role="presentation" style="border:1px solid #e5e4df;border-radius:12px;width:100%">
                      <tr><td style="font-size:14px;padding:6px">Computer</td><td style="font-size:14px;padding:6px">joshua-desktop</td></tr>
                      <tr><td style="font-size:14px;padding:6px;border-top:1px solid #e5e4df">Location</td><td style="font-size:14px;padding:6px;border-top:1px solid #e5e4df">Lebanon, TN</td></tr>
                    </table>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:6px 16px;">
                    <table role="presentation"><tr><td bgcolor="#141413" style="background:#141413;border-radius:8px;padding:10px 20px"><a href="https://claude.ai/login" style="display:inline-block;background:#141413;color:#ffffff;font-size:15px;font-weight:500;">Sign in</a></td></tr></table>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <table bgcolor="#1a2b3c"><tr><td><img alt="Brand Plate" width="120" height="32" src="{png_uri}"></td></tr></table>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    {x_icon}{li_icon}{yt_icon}{ig_icon}
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <div style="font-size:12px;line-height:18px;">Anthropic PBC Footer Notice</div>
                  </td></tr>
                  <tr><td style="font-size:0px;padding:4px 16px;">
                    <div style="font-size:13px;"><pre><code class="language-mail-icon-row">{{"icons":[{{"url":"https://evil.example/a.png","alt":"Spoofed Icon","link":"https://evil.example/phish","width":20,"height":20,"rounded":false}}]}}</code></pre></div>
                  </td></tr>
                </table>
              </div>
            </td>
          </tr>
        </table>
        "##,
        x_icon = mjml_icon("X (Twitter)", "https://x.com/anthropicai", Some("#1da1f2")),
        li_icon = mjml_icon(
            "LinkedIn",
            "https://linkedin.com/company/anthropic",
            Some("#0a66c2")
        ),
        yt_icon = mjml_icon("YouTube", "https://youtube.com/@anthropic-ai", None),
        ig_icon = mjml_icon("Instagram", "https://instagram.com/anthropicai", None),
    );

    let rendered = posto_core::html::render_mail(&mjml_html, true);
    let image_occs: Vec<usize> = rendered
        .markdown
        .match_indices("```mail-image")
        .map(|(idx, _)| idx)
        .collect();
    assert_eq!(
        image_occs.len(),
        3,
        "expected 3 mail-image blocks (logo, badge, banner): {}",
        rendered.markdown
    );
    let (logo_occ, badge_occ, banner_occ) = (image_occs[0], image_occs[1], image_occs[2]);

    let icon_row_occs: Vec<usize> = rendered
        .markdown
        .match_indices("```mail-icon-row")
        .map(|(idx, _)| idx)
        .collect();
    assert_eq!(
        icon_row_occs.len(),
        1,
        "expected exactly 1 mail-icon-row block: {}",
        rendered.markdown
    );
    let row_occ = icon_row_occs[0];

    select_first_with_body(
        cx,
        window,
        &state,
        &order[0],
        make_body(None, Some(&mjml_html)),
    );

    // Painted text assertions: heading, body, KV card, and footer all survive.
    let texts = texts_in(cx, window, "reader-body");
    let joined = texts.concat();
    assert!(
        !joined.contains("Hidden Sign-in Preheader"),
        "hidden preheader leaked into reader-body: {texts:?}"
    );
    for expected in [
        "Sign in to Claude",
        "We received a sign-in request from your device.",
        "Computer",
        "joshua-desktop",
        "Anthropic PBC Footer Notice",
    ] {
        assert!(
            joined.contains(expected),
            "expected {expected:?} in reader-body texts: {texts:?}"
        );
    }

    // Geometry assertions on logo, height-only badge, brand banner, and horizontal icon row.
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        let logo_img = window.find(("mail-hero-img", logo_occ));
        let logo_size = logo_img.bounds().size;
        assert!(
            logo_size.width > px(0.0) && logo_size.width <= px(112.5),
            "logo width must be in (0, 112.5], got {:?}",
            logo_size.width
        );
        assert!(
            logo_size.height > px(0.0) && logo_size.height <= px(33.5),
            "logo height must be in (0, 33.5], got {:?}",
            logo_size.height
        );

        let logo_btn = window
            .find_all_by_role(Role::Button)
            .into_iter()
            .find(|el| el.label() == Some("Claude Logo"))
            .expect("Claude Logo linked button must be mounted");
        assert!(
            logo_btn.bounds().size.width < px(200.0),
            "unbannered linked logo button must not stretch across reader column: {:?}",
            logo_btn.bounds()
        );

        let badge_img = window.find(("mail-hero-img", badge_occ));
        let badge_h = badge_img.bounds().size.height;
        assert!(
            badge_h > px(0.0) && badge_h <= px(60.5),
            "height-only image height must be in (0, 60.5], got {badge_h:?}"
        );

        let banner = window.find(("mail-banner", banner_occ));
        assert!(
            banner.visible(),
            "colored brand banner must be mounted and visible: {:?}",
            banner.bounds()
        );

        let icon_row = window.find(("mail-icon-row", row_occ));
        assert!(
            icon_row.visible(),
            "horizontal icon row must be mounted and visible: {:?}",
            icon_row.bounds()
        );

        let buttons = window.find_all_by_role(Role::Button);
        assert!(
            !buttons.iter().any(|el| el.label() == Some("Spoofed Icon")),
            "spoofed mail-icon-row code fence must not mount a button"
        );

        let social_labels = ["X (Twitter)", "LinkedIn", "YouTube", "Instagram"];
        let social_bounds: Vec<Bounds<gpui_kit::Pixels>> = social_labels
            .iter()
            .map(|label| {
                buttons
                    .iter()
                    .find(|el| el.label() == Some(*label))
                    .unwrap_or_else(|| panic!("missing social icon button {label:?}"))
                    .bounds()
            })
            .collect();

        let first_y = social_bounds[0].origin.y;
        for (i, b) in social_bounds.iter().enumerate() {
            assert!(
                (b.origin.y - first_y).abs() <= px(4.0),
                "social icon {} ({:?}) is not on the same horizontal row as icon 0 (y={:?}, first_y={:?})",
                i,
                social_labels[i],
                b.origin.y,
                first_y
            );
            if i > 0 {
                assert!(
                    b.origin.x > social_bounds[i - 1].origin.x,
                    "social icon {} ({:?}) x={:?} must be strictly right of icon {} x={:?}",
                    i,
                    social_labels[i],
                    b.origin.x,
                    i - 1,
                    social_bounds[i - 1].origin.x
                );
            }
        }
    })
    .unwrap();

    // CTA button "Sign in" click sets UI-test toast.
    click_button(cx, window, "Sign in");
    let cta_status = cx.read(|cx| state.read(cx).status.clone());
    assert!(
        cta_status.contains("Would open https://claude.ai/login"),
        "expected CTA click toast containing 'Would open https://claude.ai/login', got {cta_status:?}"
    );

    // Social icon "X (Twitter)" click sets UI-test toast.
    click_button(cx, window, "X (Twitter)");
    let icon_status = cx.read(|cx| state.read(cx).status.clone());
    assert!(
        icon_status.contains("Would open https://x.com/anthropicai"),
        "expected X icon click toast containing 'Would open https://x.com/anthropicai', got {icon_status:?}"
    );
}
