//! Bridge from GPUI's foreground executor to a multi-thread Tokio runtime.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use gpui_kit::http_client::http::{HeaderValue, Method};
use gpui_kit::http_client::{AsyncBody, HttpClient, Request, Response, Url};

thread_local! {
    /// Set on the current worker thread while polling or dropping a bridged
    /// future so the panic hook suppresses its payload and source location.
    static IN_BRIDGE: Cell<bool> = const { Cell::new(false) };
}

/// Installs the process panic hook once so panics inside bridged Tokio tasks
/// write only `background task panicked` to stderr without leaking panic
/// payloads or locations. Panics outside a bridged task forward to the
/// previous hook unchanged.
pub fn install_panic_hook() {
    static INSTALLED: OnceLock<()> = OnceLock::new();

    INSTALLED.get_or_init(|| {
        let prev = std::panic::take_hook();

        std::panic::set_hook(Box::new(move |info| {
            if IN_BRIDGE.with(Cell::get) {
                let _ = writeln!(std::io::stderr(), "background task panicked");
            } else {
                prev(info);
            }
        }));
    });
}

/// Marks the current thread as inside a bridged future for the lifetime of one
/// poll or drop, restoring the previous value on normal return and on unwind.
struct BridgeScope {
    /// Value of `IN_BRIDGE` before entering this scope.
    prev: bool,
}

impl BridgeScope {
    /// Sets `IN_BRIDGE` to `true` and returns a guard that restores it.
    fn enter() -> Self {
        let prev = IN_BRIDGE.with(|flag| flag.replace(true));

        Self { prev }
    }
}

impl Drop for BridgeScope {
    fn drop(&mut self) {
        IN_BRIDGE.with(|flag| flag.set(self.prev));
    }
}

/// Wraps a spawned future so every poll and drop runs with `IN_BRIDGE` set.
struct BridgedFuture<F> {
    /// Pinned inner future; `Option` lets `Drop` drop it inside a [`BridgeScope`].
    inner: Option<Pin<Box<F>>>,
}

impl<F> BridgedFuture<F> {
    /// Boxes and pins `fut` so it can be polled and dropped under [`BridgeScope`].
    fn new(fut: F) -> Self {
        Self {
            inner: Some(Box::pin(fut)),
        }
    }
}

impl<F: Future> Future for BridgedFuture<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let _scope = BridgeScope::enter();

        match self.inner.as_mut() {
            Some(fut) => fut.as_mut().poll(cx),
            None => Poll::Pending,
        }
    }
}

impl<F> Drop for BridgedFuture<F> {
    fn drop(&mut self) {
        let _scope = BridgeScope::enter();
        drop(self.inner.take());
    }
}

/// Error returned when a bridged Tokio task panics or terminates without a
/// value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panicked;

impl fmt::Display for Panicked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("background task failed")
    }
}

impl std::error::Error for Panicked {}

impl From<Panicked> for posto_core::Error {
    fn from(_: Panicked) -> Self {
        posto_core::Error::Other("background task failed".into())
    }
}

/// Aborts the spawned Tokio task if the awaiting future is dropped before the
/// task finishes.
struct AbortGuard(Option<tokio::task::AbortHandle>);

impl AbortGuard {
    /// Prevents cancellation once the task has finished.
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for AbortGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Runs `posto_core` and `reqwest` futures on the application's Tokio runtime
/// while awaiting them from GPUI tasks.
#[derive(Clone)]
pub struct Tokio(tokio::runtime::Handle);

impl Tokio {
    /// Wraps `handle` so futures can be spawned onto that runtime.
    pub fn new(handle: tokio::runtime::Handle) -> Self {
        Self(handle)
    }

    /// Spawns `fut` onto the Tokio runtime and awaits its result.
    ///
    /// Dropping the returned future before completion aborts the spawned Tokio
    /// task. A panic inside `fut` is logged without its payload and returned as
    /// [`Panicked`].
    pub async fn run<T: Send + 'static>(
        &self,
        fut: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, Panicked> {
        let join = self.0.spawn(BridgedFuture::new(fut));
        let mut guard = AbortGuard(Some(join.abort_handle()));
        let outcome = join.await;

        guard.disarm();

        match outcome {
            Ok(value) => Ok(value),
            Err(_) => {
                tracing::error!("background task failed");
                Err(Panicked)
            }
        }
    }
}

/// Wraps a future so every poll holds a shared mutex for the duration of that
/// poll and releases it before returning.
pub struct Gated<F> {
    /// Shared gate held around each poll of `inner`.
    gate: Arc<Mutex<()>>,
    /// Inner future polled while holding `gate`.
    inner: Pin<Box<F>>,
}

impl<F> Gated<F> {
    /// Creates a gated future that locks `gate` around every poll of `inner`.
    pub fn new(gate: Arc<Mutex<()>>, inner: F) -> Self {
        Self {
            gate,
            inner: Box::pin(inner),
        }
    }
}

impl<F: Future> Future for Gated<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _guard = this.gate.lock().unwrap_or_else(|e| e.into_inner());

        this.inner.as_mut().poll(cx)
    }
}

/// Maximum response body size accepted for remote mail images (10 MiB).
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Maximum total bytes retained in the in-memory remote mail image LRU cache (32 MiB).
const MAX_IMAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum size of a single remote mail image entry eligible for caching (4 MiB).
const MAX_IMAGE_CACHE_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum HTTP redirect hops followed when loading a remote mail image.
const MAX_IMAGE_REDIRECTS: usize = 5;
/// Total request timeout for loading a remote mail image.
const IMAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Fixed `User-Agent` header sent on remote mail image requests.
const IMAGE_USER_AGENT: &str = "Posto";

/// Cached validated raster image response.
struct CachedImage {
    /// HTTP status code returned by the origin server.
    status: u16,
    /// Optional `Content-Type` response header.
    content_type: Option<String>,
    /// Validated raster image bytes.
    bytes: Vec<u8>,
}

/// Bounded in-memory LRU cache of validated remote mail image responses.
struct ImageCache {
    /// Total byte capacity across all cached entries.
    cap_bytes: usize,
    /// Maximum byte size of any single cached entry.
    max_entry_bytes: usize,
    /// Sum of `bytes.len()` across all entries currently stored.
    total_bytes: usize,
    /// LRU order: front is least recently used, back is most recently used.
    order: VecDeque<String>,
    /// Cached image payloads keyed by canonical URI string.
    entries: HashMap<String, CachedImage>,
}

impl ImageCache {
    /// Creates an empty cache with the given total and per-entry byte caps.
    fn new(cap_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            cap_bytes,
            max_entry_bytes,
            total_bytes: 0,
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    /// Looks up `key`, promoting it to MRU on hit.
    fn get(&mut self, key: &str) -> Option<(u16, Option<String>, Vec<u8>)> {
        if key.is_empty() {
            return None;
        }

        let entry = self.entries.get(key)?;
        let out = (
            entry.status,
            entry.content_type.clone(),
            entry.bytes.clone(),
        );

        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.to_string());

        Some(out)
    }

    /// Stores `entry` under `key` when it fits within per-entry and total caps,
    /// evicting LRU entries until `total_bytes <= cap_bytes`. Oversized entries
    /// and empty keys are ignored without evicting existing entries.
    fn insert(&mut self, key: String, entry: CachedImage) {
        let new_len = entry.bytes.len();

        if key.is_empty() || new_len > self.max_entry_bytes || new_len > self.cap_bytes {
            return;
        }

        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes.len());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }

        while self.total_bytes.saturating_add(new_len) > self.cap_bytes {
            let Some(evicted_key) = self.order.pop_front() else {
                break;
            };

            if let Some(evicted) = self.entries.remove(&evicted_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes.len());
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(new_len);
        self.order.push_back(key.clone());
        self.entries.insert(key, entry);
    }

    /// Returns true when an image of `len` bytes is eligible for caching.
    fn can_cache(&self, len: usize) -> bool {
        len <= self.max_entry_bytes && len <= self.cap_bytes
    }
}

/// True when a `Content-Type` header names SVG (ignoring case and parameters).
fn is_svg_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("image/svg+xml"))
}

/// True when `bytes` starts with the signature of an allowed raster image
/// format (PNG, JPEG, GIF, WebP, BMP, or ICO).
pub fn is_allowed_raster_image(bytes: &[u8]) -> bool {
    matches!(
        image::guess_format(bytes),
        Ok(image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP
            | image::ImageFormat::Bmp
            | image::ImageFormat::Ico)
    )
}

/// GPUI [`HttpClient`] for remote mail images, executing `reqwest` on [`Tokio`].
///
/// Only `GET` requests over `http` or `https` are permitted, with no cookie
/// store, at most five redirects, a 30-second timeout, a 10 MiB body cap, and
/// a bounded 32 MiB in-memory LRU cache for validated raster responses.
pub struct MailImages {
    /// Tokio runtime handle used to run `reqwest` futures.
    tokio: Tokio,
    /// Shared HTTP client configured with redirect limit and timeout.
    client: reqwest::Client,
    /// When true, every request is refused without touching the network.
    deny: bool,
    /// Fixed `User-Agent` header value reported by [`HttpClient::user_agent`].
    user_agent: HeaderValue,
    /// Bounded LRU cache of validated raster image responses.
    cache: Arc<Mutex<ImageCache>>,
}

impl MailImages {
    /// Creates a new image client running on `tokio`; when `deny` is true,
    /// every request is refused with an error and no network call is made.
    pub fn new(tokio: Tokio, deny: bool) -> Self {
        Self::with_caps(
            tokio,
            deny,
            MAX_IMAGE_CACHE_BYTES,
            MAX_IMAGE_CACHE_ENTRY_BYTES,
        )
    }

    /// Creates a new image client with an explicit total cache byte cap for tests.
    #[cfg(test)]
    pub(crate) fn with_cap_bytes(tokio: Tokio, deny: bool, cap_bytes: usize) -> Self {
        Self::with_caps(tokio, deny, cap_bytes, MAX_IMAGE_CACHE_ENTRY_BYTES)
    }

    /// Creates a new image client with explicit total and per-entry cache caps.
    fn with_caps(tokio: Tokio, deny: bool, cap_bytes: usize, max_entry_bytes: usize) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(MAX_IMAGE_REDIRECTS))
            .timeout(IMAGE_TIMEOUT)
            .user_agent(IMAGE_USER_AGENT)
            .build()
            .unwrap_or_default();

        Self {
            tokio,
            client,
            deny,
            user_agent: HeaderValue::from_static(IMAGE_USER_AGENT),
            cache: Arc::new(Mutex::new(ImageCache::new(cap_bytes, max_entry_bytes))),
        }
    }
}

/// Builds an HTTP [`Response`] from status, optional content-type, and bytes.
fn build_image_response(
    status: u16,
    content_type: Option<String>,
    bytes: Vec<u8>,
) -> anyhow::Result<Response<AsyncBody>> {
    let mut builder = Response::builder().status(status);

    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }

    builder
        .body(AsyncBody::from(bytes))
        .map_err(|_| anyhow::anyhow!("failed to build image response"))
}

impl HttpClient for MailImages {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send + 'static>> {
        if self.deny {
            return Box::pin(async { Err(anyhow::anyhow!("remote images are disabled")) });
        }

        if req.method() != Method::GET {
            return Box::pin(async { Err(anyhow::anyhow!("only GET requests are allowed")) });
        }

        let scheme = req.uri().scheme_str().map(str::to_ascii_lowercase);

        if !matches!(scheme.as_deref(), Some("http" | "https")) {
            return Box::pin(async { Err(anyhow::anyhow!("unsupported image URL scheme")) });
        }

        let url = req.uri().to_string();

        if !url.is_empty()
            && let Ok(mut cache) = self.cache.lock()
            && let Some((status, content_type, bytes)) = cache.get(&url)
        {
            return Box::pin(async move { build_image_response(status, content_type, bytes) });
        }

        let tokio = self.tokio.clone();
        let client = self.client.clone();
        let cache = self.cache.clone();

        Box::pin(async move {
            tokio
                .run(async move {
                    let mut resp = client
                        .get(&url)
                        .send()
                        .await
                        .map_err(|_| anyhow::anyhow!("image fetch failed"))?;

                    if resp
                        .content_length()
                        .is_some_and(|len| len > MAX_IMAGE_BYTES as u64)
                    {
                        return Err(anyhow::anyhow!("image exceeds 10 MiB limit"));
                    }

                    let status = resp.status().as_u16();
                    let content_type = resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);

                    if content_type.as_deref().is_some_and(is_svg_content_type) {
                        return Err(anyhow::anyhow!("SVG mail images are not allowed"));
                    }

                    let mut bytes = Vec::new();

                    while let Some(chunk) = resp
                        .chunk()
                        .await
                        .map_err(|_| anyhow::anyhow!("image body read failed"))?
                    {
                        if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                            return Err(anyhow::anyhow!("image exceeds 10 MiB limit"));
                        }

                        bytes.extend_from_slice(&chunk);
                    }

                    if !is_allowed_raster_image(&bytes) {
                        return Err(anyhow::anyhow!("unsupported mail image format"));
                    }

                    if (200..300).contains(&status)
                        && !url.is_empty()
                        && let Ok(mut guard) = cache.lock()
                        && guard.can_cache(bytes.len())
                    {
                        guard.insert(
                            url,
                            CachedImage {
                                status,
                                content_type: content_type.clone(),
                                bytes: bytes.clone(),
                            },
                        );
                    }

                    build_image_response(status, content_type, bytes)
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ui_tests::{WAIT, runtime};

    #[test]
    fn gated_polls_wait_for_the_gate() {
        let rt = runtime();
        let bridge = Tokio::new(rt.handle().clone());
        let gate = Arc::new(Mutex::new(()));
        let gate_for_task = gate.clone();
        let held = gate.lock().unwrap();

        rt.block_on(async move {
            let mut handle =
                tokio::spawn(
                    async move { bridge.run(Gated::new(gate_for_task, async { 42 })).await },
                );

            let while_held = tokio::time::timeout(Duration::from_millis(200), &mut handle).await;

            assert!(
                while_held.is_err(),
                "gated future finished while the gate was held"
            );

            drop(held);

            let finished = tokio::time::timeout(WAIT, handle)
                .await
                .expect("gated future did not finish after gate release")
                .expect("spawned task joined")
                .expect("bridged future succeeded");

            assert_eq!(finished, 42);
        });
    }

    #[test]
    fn mail_images_cache_serves_repeat_get_and_enforces_byte_cap() {
        use futures_util::AsyncReadExt as _;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const PNG_1X1: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];

        let rt = runtime();
        let mut huge_png = Vec::with_capacity(MAX_IMAGE_CACHE_ENTRY_BYTES + 1);
        huge_png.extend_from_slice(PNG_1X1);
        huge_png.resize(MAX_IMAGE_CACHE_ENTRY_BYTES + 1, 0u8);

        let huge_for_server = huge_png.clone();

        rt.block_on(async move {
            let server = MockServer::start().await;

            // 1. Repeat GET served from cache (wiremock expects exactly 1 request).
            Mock::given(method("GET"))
                .and(path("/repeat.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(PNG_1X1.to_vec()),
                )
                .expect(1)
                .mount(&server)
                .await;

            // 2. Oversized entry (> 4 MiB) served directly without caching or evicting smaller entries.
            Mock::given(method("GET"))
                .and(path("/small.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(PNG_1X1.to_vec()),
                )
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/huge.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(huge_for_server),
                )
                .expect(2)
                .mount(&server)
                .await;

            let client = MailImages::new(Tokio::new(rt.handle().clone()), false);

            async fn fetch(c: &MailImages, url: String) -> (u16, Vec<u8>) {
                let req = Request::builder()
                    .method(Method::GET)
                    .uri(&url)
                    .body(AsyncBody::empty())
                    .unwrap();
                let mut resp = c.send(req).await.expect("GET image succeeded");
                let status = resp.status().as_u16();
                let mut bytes = Vec::new();
                resp.body_mut().read_to_end(&mut bytes).await.unwrap();
                (status, bytes)
            }

            let repeat_url = format!("{}/repeat.png", server.uri());
            let (s1, b1) = fetch(&client, repeat_url.clone()).await;
            let (s2, b2) = fetch(&client, repeat_url.clone()).await;
            assert_eq!(s1, 200);
            assert_eq!(s2, 200);
            assert_eq!(b1, PNG_1X1);
            assert_eq!(b2, PNG_1X1);

            // Edge input 1: empty URI key, schemeless URI, and non-GET method bypass cache without panicking.
            {
                let mut guard = client.cache.lock().unwrap();
                guard.insert(
                    String::new(),
                    CachedImage {
                        status: 200,
                        content_type: Some("image/png".into()),
                        bytes: PNG_1X1.to_vec(),
                    },
                );
                assert!(guard.get("").is_none());
            }

            let schemeless_req = Request::builder()
                .method(Method::GET)
                .body(AsyncBody::empty())
                .unwrap();
            assert!(client.send(schemeless_req).await.is_err());

            let post_req = Request::builder()
                .method(Method::POST)
                .uri(&repeat_url)
                .body(AsyncBody::empty())
                .unwrap();
            assert!(client.send(post_req).await.is_err());

            // Edge input 2: oversized entry (> 4 MiB) bypasses cache and does not evict smaller entries.
            let small_url = format!("{}/small.png", server.uri());
            let huge_url = format!("{}/huge.png", server.uri());
            let (_, sb1) = fetch(&client, small_url.clone()).await;
            assert_eq!(sb1, PNG_1X1);
            let (_, hb1) = fetch(&client, huge_url.clone()).await;
            let (_, hb2) = fetch(&client, huge_url).await;
            assert_eq!(hb1.len(), MAX_IMAGE_CACHE_ENTRY_BYTES + 1);
            assert_eq!(hb2.len(), MAX_IMAGE_CACHE_ENTRY_BYTES + 1);
            let (_, sb2) = fetch(&client, small_url).await;
            assert_eq!(sb2, PNG_1X1);

            // Edge input 3: LRU byte cap eviction via `with_cap_bytes`.
            let lru_server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/a.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(PNG_1X1.to_vec()),
                )
                .expect(1)
                .mount(&lru_server)
                .await;
            Mock::given(method("GET"))
                .and(path("/b.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(PNG_1X1.to_vec()),
                )
                .expect(2)
                .mount(&lru_server)
                .await;
            Mock::given(method("GET"))
                .and(path("/c.png"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(PNG_1X1.to_vec()),
                )
                .expect(1)
                .mount(&lru_server)
                .await;

            // Cap of 150 bytes fits two 67-byte PNGs (134 <= 150), not three (201 > 150).
            let capped = MailImages::with_cap_bytes(Tokio::new(rt.handle().clone()), false, 150);
            let url_a = format!("{}/a.png", lru_server.uri());
            let url_b = format!("{}/b.png", lru_server.uri());
            let url_c = format!("{}/c.png", lru_server.uri());

            let (_, _) = fetch(&capped, url_a.clone()).await; // miss: [a]
            let (_, _) = fetch(&capped, url_b.clone()).await; // miss: [a, b]
            let (_, _) = fetch(&capped, url_a.clone()).await; // hit:  [b, a]
            let (_, _) = fetch(&capped, url_c).await; // miss, evicts b: [a, c]
            let (_, _) = fetch(&capped, url_a).await; // hit:  [c, a]
            let (_, _) = fetch(&capped, url_b).await; // miss (was evicted): [a, b]

            let total_bytes = capped.cache.lock().unwrap().total_bytes;
            assert!(
                total_bytes <= 150,
                "cache exceeded cap: {total_bytes} > 150"
            );
        });
    }
}
