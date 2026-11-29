//! Headless GPUI UI test harness and scaffold verification tests.

mod composer;
mod reader;
mod settings;
mod shell;
mod state;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context as TaskContext, Waker};
use std::time::{Duration, Instant};

use gpui_kit::base::test_support::texts;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::label::Label;
use gpui_kit::test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, ElementId, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Point, Render, Role, Styled as _, TestAppContext, Window,
    WindowBounds, WindowOptions, div, px, size,
};
use posto_core::config::Config;
use posto_core::shortcuts::Keymap;
use posto_core::store::Store;

use crate::app::{AppState, KitBindings, Shell, keymap_bindings};
use crate::bridge::{Panicked, Tokio};
use crate::state::Backend;
use crate::views;

/// Maximum time an asynchronous UI or Tokio wait may take before failing.
pub(crate) const WAIT: Duration = Duration::from_secs(5);

/// Shared multi-thread Tokio runtime for tests so mock servers and bridged
/// futures run on the same reactor.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

    crate::bridge::install_panic_hook();

    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("test tokio runtime")
    })
}

/// Builds a [`Backend`] over a fresh in-memory store with `ui_test = false`.
pub(crate) fn backend_with(cfg: Config) -> Backend {
    Backend {
        store: Arc::new(Store::open_memory().expect("in-memory store")),
        clients: HashMap::new(),
        cfg,
        ui_test: false,
        conn_rev: 0,
        config_error: None,
    }
}

/// Initializes GPUI Kit and key bindings on the first call for `cx`, opens a
/// 1400×900 test window over [`Shell`] with no theme file and no refresh loop,
/// and drains initial tasks.
pub(crate) fn setup(
    backend: Backend,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppState>) {
    setup_with_theme_path(backend, None, cx)
}

/// Like [`setup`], passing an explicit `theme_path` to [`AppState::new`].
pub(crate) fn setup_with_theme_path(
    backend: Backend,
    theme_path: Option<PathBuf>,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AppState>) {
    let (window, state) = cx.update(|cx| {
        if !cx.has_global::<KitBindings>() {
            gpui_kit::init(cx);

            let kit_bindings = cx
                .key_bindings()
                .borrow()
                .bindings()
                .cloned()
                .collect::<Vec<_>>();
            cx.set_global(KitBindings(kit_bindings));
        }

        let kit_bindings = cx.global::<KitBindings>().0.clone();
        let keymap =
            Keymap::from_config(&backend.cfg.shortcuts).unwrap_or_else(|_| Keymap::defaults());

        cx.clear_key_bindings();
        cx.bind_keys(kit_bindings);
        cx.bind_keys(keymap_bindings(&keymap, cx));
        cx.bind_keys(views::layer_bindings());

        let bounds = Bounds {
            origin: Point::default(),
            size: size(px(1400.0), px(900.0)),
        };
        let mut state_slot = None;
        let (window, _) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let state = cx.new(|_| {
                    let mut app =
                        AppState::new(backend, Tokio::new(runtime().handle().clone()), theme_path);

                    // No test may spawn the real browser opener.
                    app.browser_opener = Arc::new(|_| {});
                    app
                });
                state_slot = Some(state.clone());
                cx.new(|cx| Shell::new(state, false, window, cx))
            },
        )
        .expect("open test window");

        (window, state_slot.expect("shell builder ran"))
    });

    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .expect("render initial frame");

    (window, state)
}

/// Visible painted texts of the last drawn frame.
pub(crate) fn page(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        texts(window)
            .into_iter()
            .filter(|t| t.visible() && !t.is_alternative())
            .map(|t| t.text().to_owned())
            .collect()
    })
    .expect("read painted texts")
}

/// Visible painted texts whose element path contains `id`.
pub(crate) fn texts_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> Vec<String> {
    let id = id.into();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        texts(window)
            .into_iter()
            .filter(|t| t.visible() && !t.is_alternative() && t.path().contains(&id))
            .map(|t| t.text().to_owned())
            .collect()
    })
    .expect("read scoped texts")
}

/// True when one visible painted text equals `text`.
pub(crate) fn has_text(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) -> bool {
    page(cx, window).iter().any(|t| t == text)
}

/// Returns the single visible button with accessible `label`, panicking on 0
/// or more than 1 match.
pub(crate) fn button(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    label: &str,
) -> ElementSnapshot {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        let mut matches: Vec<_> = window
            .find_all_by_role(Role::Button)
            .into_iter()
            .filter(|el| el.visible() && el.label() == Some(label))
            .collect();

        assert_eq!(
            matches.len(),
            1,
            "expected 1 visible button labelled {label:?}, found {}: {matches:?}",
            matches.len()
        );

        matches.pop().expect("length checked above")
    })
    .expect("find button")
}

/// Reads the accessibility value of the input with `id`.
pub(crate) fn value_of(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    id: impl Into<ElementId>,
) -> String {
    let id = id.into();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.find(id).value().unwrap_or_default().to_owned()
    })
    .expect("read input value")
}

/// Runs `f` against `state` on the GPUI app context.
pub(crate) fn in_app<R>(
    cx: &mut TestAppContext,
    state: &Entity<AppState>,
    f: impl FnOnce(&mut AppState, &mut Context<AppState>) -> R,
) -> R {
    cx.update(|cx| state.update(cx, f))
}

/// Runs queued tasks and renders frames until `done` returns `true` or [`WAIT`]
/// elapses in real time, then asserts `done`.
pub(crate) fn drive(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    state: &Entity<AppState>,
    mut done: impl FnMut(&AppState) -> bool,
) {
    let deadline = Instant::now() + WAIT;

    loop {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .expect("render while driving");

        if cx.read(|cx| done(state.read(cx))) {
            return;
        }

        if Instant::now() >= deadline {
            break;
        }

        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_millis(5));
    }

    assert!(
        cx.read(|cx| done(state.read(cx))),
        "condition was not met within {WAIT:?}"
    );
}

#[gpui_kit::test]
fn start_opens_the_shell(cx: &mut TestAppContext) {
    let (window, _state) = setup(backend_with(Config::default()), cx);

    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);

        let app = window.find("app");

        assert!(app.visible());
        assert_eq!(app.focused(), Some(true));
    })
    .unwrap();
}

/// Throwaway view exercising painted text, labelled buttons, and input values.
struct ProbeView {
    field: Entity<InputState>,
}

impl Render for ProbeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("probe")
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(Label::new("Kit label"))
            .child(views::text::text("Recorded text"))
            .child(views::text::labelled(
                Button::new("act").label("Click me"),
                "Click me",
            ))
            .child(Input::new(&self.field).id("field").w(px(240.0)))
    }
}

#[gpui_kit::test]
fn harness_reads_label_and_input(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);

    let window = cx.update(|cx| {
        let bounds = Bounds {
            origin: Point::default(),
            size: size(px(800.0), px(600.0)),
        };
        let (window, _) = gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let field = cx.new(|cx| InputState::new(window, cx));
                cx.new(|_| ProbeView { field })
            },
        )
        .expect("open probe window");
        window
    });

    cx.run_until_parked();

    let texts = page(cx, window);

    for expected in ["Kit label", "Recorded text", "Click me"] {
        assert!(
            texts.iter().any(|t| t == expected),
            "missing {expected:?} in {texts:?}"
        );
        assert!(has_text(cx, window, expected));
    }

    let scoped = texts_in(cx, window, "probe");

    for expected in ["Kit label", "Recorded text", "Click me"] {
        assert!(
            scoped.iter().any(|t| t == expected),
            "missing {expected:?} in scoped {scoped:?}"
        );
    }

    let btn = button(cx, window, "Click me");

    assert_eq!(btn.role(), Some(Role::Button));
    assert_eq!(btn.label(), Some("Click me"));

    cx.update_window(window, |_, window, cx| {
        window.click("field", cx);
        window.input("hello world", cx);
    })
    .unwrap();

    assert_eq!(value_of(cx, window, "field"), "hello world");
}

#[gpui_kit::test]
async fn tokio_bridge_reaches_a_mock_server(cx: &mut TestAppContext) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    cx.executor().allow_parking();

    let server = runtime().block_on(async {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/ping"))
            .respond_with(ResponseTemplate::new(200).set_body_string("pong"))
            .mount(&server)
            .await;

        server
    });
    let url = format!("{}/ping", server.uri());
    let bridge = Tokio::new(runtime().handle().clone());
    let started = Instant::now();
    let body = bridge
        .run(async move {
            tokio::time::timeout(WAIT, async move {
                reqwest::get(&url).await.unwrap().text().await.unwrap()
            })
            .await
            .expect("request timed out")
        })
        .await
        .expect("bridge task succeeded");

    assert!(started.elapsed() < WAIT);
    assert_eq!(body, "pong");

    let requests = runtime().block_on(server.received_requests()).unwrap();

    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method.as_str(), "GET");
    assert_eq!(requests[0].url.path(), "/ping");
}

#[gpui_kit::test]
async fn bridge_turns_a_panic_into_an_error(cx: &mut TestAppContext) {
    cx.executor().allow_parking();

    let bridge = Tokio::new(runtime().handle().clone());
    let outcome: Result<(), Panicked> = bridge.run(async { panic!("x") }).await;

    assert_eq!(outcome, Err(Panicked));

    let err: posto_core::Error = outcome.unwrap_err().into();

    assert_eq!(err.to_string(), "background task failed");
}

#[gpui_kit::test]
fn bridge_aborts_a_dropped_task(cx: &mut TestAppContext) {
    struct DropSentinel(Arc<AtomicBool>);

    impl Drop for DropSentinel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    cx.executor().allow_parking();

    let bridge = Tokio::new(runtime().handle().clone());
    let dropped = Arc::new(AtomicBool::new(false));
    let sentinel = DropSentinel(Arc::clone(&dropped));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let (_tx, rx) = tokio::sync::oneshot::channel::<()>();
    let mut fut = Box::pin(bridge.run(async move {
        let _sentinel = sentinel;
        let _ = started_tx.send(());
        let _ = rx.await;
    }));
    let mut poll_cx = TaskContext::from_waker(Waker::noop());

    assert!(fut.as_mut().poll(&mut poll_cx).is_pending());
    runtime()
        .block_on(async { tokio::time::timeout(WAIT, started_rx).await })
        .expect("tokio task started")
        .expect("started signal received");
    assert!(!dropped.load(Ordering::SeqCst));
    drop(fut);

    let deadline = Instant::now() + WAIT;

    while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        dropped.load(Ordering::SeqCst),
        "dropped bridge future did not abort the tokio task within {WAIT:?}"
    );
    drop(_tx);
}

#[gpui_kit::test]
async fn a_bridged_panic_prints_no_payload(cx: &mut TestAppContext) {
    const CHILD_ENV: &str = "POSTO_GPUI_BRIDGE_PANIC_CHILD";
    const SENTINEL: &str = "posto-sentinel-7f3a";

    if std::env::var_os(CHILD_ENV).is_some() {
        cx.executor().allow_parking();

        let bridge = Tokio::new(runtime().handle().clone());
        let outcome: Result<(), Panicked> = bridge.run(async { panic!("{SENTINEL}") }).await;

        assert_eq!(outcome, Err(Panicked));

        return;
    }

    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ui_tests::a_bridged_panic_prints_no_payload",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        out.status.success(),
        "child failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("1 passed"),
        "expected child to run and pass 1 test:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stderr.contains(SENTINEL),
        "panic payload leaked to stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("background task panicked"),
        "missing generic panic line on stderr:\n{stderr}"
    );
}
