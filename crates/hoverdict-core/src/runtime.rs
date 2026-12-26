//! Global Tokio runtime handle so non-Tokio threads (UI event loop, OS input hooks, tray)
//! can spawn async tasks without requiring Tauri's runtime wrapper.

use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

static RUNTIME_HANDLE: OnceLock<Handle> = OnceLock::new();

pub fn init(handle: Handle) {
    let _ = RUNTIME_HANDLE.set(handle);
}

fn handle() -> Handle {
    RUNTIME_HANDLE
        .get()
        .cloned()
        .or_else(|| Handle::try_current().ok())
        .expect("hoverdict_core::runtime::init must be called before spawning async tasks")
}

pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(future)
}

pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    handle().spawn_blocking(f)
}

/// Run a future to completion on the shared Tokio runtime.
/// Must only be called from non-Tokio threads (e.g. the Slint UI main thread).
pub fn block_on<F: Future>(future: F) -> F::Output {
    handle().block_on(future)
}
