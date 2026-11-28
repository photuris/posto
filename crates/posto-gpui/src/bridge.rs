//! Bridge from GPUI's foreground executor to a multi-thread Tokio runtime.

use std::cell::Cell;
use std::fmt;
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};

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
}
