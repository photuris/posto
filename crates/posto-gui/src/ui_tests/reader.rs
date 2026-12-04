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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use gpui_kit::http_client::http::HeaderValue;
use gpui_kit::http_client::{AsyncBody, HttpClient as _, Method, Request};
#[cfg(unix)]
use gpui_kit::http_client::{Response, Url};
use gpui_kit::test::{TestEventExt as _, TestWindowExt as _};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, MouseButton, TestAppContext, point, px};
use posto_core::config::Config;
use posto_core::store::{EmailBody, MsgRef};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::app::{AppState, Menu, MenuKind};
use crate::bridge::{MailImages, Tokio};
use crate::selection::Click;
use crate::ui_tests::{
    WAIT, backend_with, button, drive, has_text, in_app, runtime, setup, texts_in,
};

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

    click_button(cx, window, "Reader Mode");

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

    click_button(cx, window, "Reader Mode");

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
    assert!(!has_text(
        cx,
        window,
        "This message contains remote content."
    ));

    // Body with a remote image shows the remote bar when allow_remote is false.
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
    assert!(has_text(
        cx,
        window,
        "This message contains remote content."
    ));

    // In Reader Mode the remote bar is hidden.
    in_app(cx, &state, |s, cx| {
        s.reader_mode = true;
        cx.notify();
    });
    settle_absence(cx, window);
    assert!(!has_text(
        cx,
        window,
        "This message contains remote content."
    ));

    // Back out of Reader Mode: bar returns until Load Remote Content is clicked.
    in_app(cx, &state, |s, cx| {
        s.reader_mode = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(has_text(
        cx,
        window,
        "This message contains remote content."
    ));

    click_button(cx, window, "Load Remote Content");
    settle_absence(cx, window);
    assert!(!has_text(
        cx,
        window,
        "This message contains remote content."
    ));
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
    assert!(!has_text(
        cx,
        window,
        "This message contains remote content."
    ));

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
    assert!(has_text(
        cx,
        window,
        "This message contains remote content."
    ));

    // Replace back to a body without remote content.
    in_app(cx, &state, |s, cx| {
        s.set_body(msg_ref, make_body(None, Some("<p>Clean again</p>")));
        cx.notify();
    });
    settle_absence(cx, window);
    assert!(!cx.read(|cx| state.read(cx).allow_remote));
    assert!(!has_text(
        cx,
        window,
        "This message contains remote content."
    ));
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

    click_button(cx, window, "Load Remote Content");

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
#[cfg(unix)]
struct CountingRefusingClient(Arc<AtomicUsize>);

#[cfg(unix)]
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

    // 1. Select an HTML message with remote image in Mail mode and render -> 1 clean pass.
    let (has_remote_bar, cleans) = posto_core::html::count_cleans_on_thread(|| {
        in_app(cx, &state, |s, cx| s.click_email(&key, Click::Plain, cx));
        cx.run_until_parked();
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
        cleans, 1,
        "Mail mode render must perform a single ammonia clean pass"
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

    // 3. Toggle reader_mode = true -> 1 clean pass.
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

    // Return to Mail mode so remote-bar is visible before replacing the body.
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
    assert_eq!(cleans, 1);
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
        "set_body for same MsgRef must invalidate cache via body_gen"
    );
    assert!(
        !has_remote_bar,
        "remote-bar must disappear after replacing with a local-only body"
    );
}
