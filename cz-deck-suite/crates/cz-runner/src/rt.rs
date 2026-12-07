//! The runner's one background thread: a current-thread tokio runtime.
//!
//! One thread (256 KiB stack) instead of a worker pool keeps RSS flat on the
//! 512 MiB CM0; all subprocess I/O is async so one thread is plenty.

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Handle;

static HANDLE: OnceLock<Handle> = OnceLock::new();

/// The runtime handle, starting the thread on first use.
pub fn handle() -> Handle {
    HANDLE
        .get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("cz-runner".into())
                .stack_size(256 * 1024)
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("cz-runner: tokio runtime");
                    let _ = tx.send(rt.handle().clone());
                    rt.block_on(std::future::pending::<()>());
                })
                .expect("cz-runner: spawn runtime thread");
            rx.recv().expect("cz-runner: runtime handle")
        })
        .clone()
}

/// Run a future on the runner thread.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(fut)
}

/// Run a closure on the runner thread after `delay` (timers for UI code that
/// must not block the event loop).
pub fn after(delay: std::time::Duration, f: impl FnOnce() + Send + 'static) {
    spawn(async move {
        tokio::time::sleep(delay).await;
        f();
    });
}
