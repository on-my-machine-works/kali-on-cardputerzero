//! Clean shutdown: Esc at root depth, SIGTERM from the Tab switcher's
//! `[4] Kill`, SIGINT/SIGHUP, a panic, or the compositor closing the window
//! all funnel into [`cleanup`], which runs the registered hooks exactly once
//! (cz-runner's process-group reaper, temp-file removal).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

type Hook = Box<dyn FnOnce() + Send>;

static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());
static DONE: AtomicBool = AtomicBool::new(false);
static QUITTING: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Register a cleanup hook (run in registration order, once).
pub fn on_exit(hook: impl FnOnce() + Send + 'static) {
    if let Ok(mut h) = HOOKS.lock() {
        h.push(Box::new(hook));
    }
}

/// Run every hook now (idempotent). Safe from any thread.
pub fn cleanup() {
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let hooks: Vec<Hook> = HOOKS
        .lock()
        .map(|mut h| std::mem::take(&mut *h))
        .unwrap_or_default();
    for hook in hooks {
        hook();
    }
}

/// Whether the app is on its way out (workers should stop producing).
pub fn exiting() -> bool {
    QUITTING.load(Ordering::SeqCst) || DONE.load(Ordering::SeqCst)
}

/// Leave the Slint event loop (call from the UI thread, e.g. on Esc at root
/// depth). The app calls [`cleanup`] after the loop: a hook can wait for
/// hardware, and the window must not stay on the screen for that time.
pub fn quit() {
    QUITTING.store(true, Ordering::SeqCst);
    let _ = slint::quit_event_loop();
}

/// Install SIGTERM/SIGINT/SIGHUP handling and a panic hook. A signal runs the
/// hooks on a helper thread (so children are reaped even if the UI thread is
/// busy), then asks the event loop to quit; if it has not exited 1 s later the
/// process exits anyway.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    match signal_hook::iterator::Signals::new([SIGTERM, SIGINT, SIGHUP]) {
        Ok(mut signals) => {
            let _ = std::thread::Builder::new()
                .name("cz-signals".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    if let Some(sig) = signals.forever().next() {
                        cleanup();
                        let _ = slint::invoke_from_event_loop(|| {
                            let _ = slint::quit_event_loop();
                        });
                        std::thread::sleep(Duration::from_millis(1000));
                        std::process::exit(128 + sig);
                    }
                });
        }
        Err(e) => eprintln!("cz-kit: signal handlers unavailable: {e}"),
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        cleanup();
        prev(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    #[test]
    fn hooks_run_once_in_order() {
        let n = Arc::new(AtomicUsize::new(0));
        let a = n.clone();
        on_exit(move || {
            assert_eq!(a.fetch_add(1, Ordering::SeqCst), 0);
        });
        let b = n.clone();
        on_exit(move || {
            assert_eq!(b.fetch_add(1, Ordering::SeqCst), 1);
        });
        cleanup();
        cleanup();
        assert_eq!(n.load(Ordering::SeqCst), 2);
        assert!(exiting());
    }
}
