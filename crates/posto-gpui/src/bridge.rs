//! Bridge from GPUI's foreground executor to a multi-thread Tokio runtime.

use std::fmt;
use std::future::Future;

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
        let join = self.0.spawn(fut);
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
