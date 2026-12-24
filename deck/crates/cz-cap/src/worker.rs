//! The one background thread of a Cap app.
//!
//! Only one thread may use the Cap, so a new worker has to wait for the old one. The new thread
//! does that wait, never the screen: a check of the hardware can take more than a second, and
//! every key would wait for it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::bus::bus_blocked;

/// How long an app waits at its end for the Cap to be given back.
pub const EXIT_WAIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct State {
    stop: Option<Arc<AtomicBool>>,
    thread: Option<JoinHandle<()>>,
}

pub struct Worker(Mutex<State>);

impl Worker {
    pub const fn new() -> Self {
        Self(Mutex::new(State {
            stop: None,
            thread: None,
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tells the worker to end and returns at once.
    pub fn stop(&self) {
        if let Some(stop) = self.state().stop.take() {
            stop.store(true, Ordering::Release);
        }
    }

    /// Stops the worker and puts `run` in its place. `run` starts after the old worker has ended,
    /// and not at all when it was stopped by then. Its flag says when to end.
    pub fn start(&self, run: impl FnOnce(&AtomicBool) + Send + 'static) {
        let mut state = self.state();
        if let Some(old) = state.stop.take() {
            old.store(true, Ordering::Release);
        }
        let stop = Arc::new(AtomicBool::new(false));
        state.stop = Some(Arc::clone(&stop));
        let before = state.thread.take();
        state.thread = Some(thread::spawn(move || {
            if let Some(before) = before {
                let _ = before.join();
            }
            if !stop.load(Ordering::Acquire) {
                run(&stop);
            }
        }));
    }

    /// Stops the worker and waits for it, for the end of the app. Returns whether it ended in time.
    pub fn finish(&self, limit: Duration) -> bool {
        self.stop();
        let Some(thread) = self.state().thread.take() else {
            return true;
        };
        if ended(&thread, limit) {
            let _ = thread.join();
            return true;
        }
        let mut state = self.state();
        if state.thread.is_none() {
            state.thread = Some(thread);
        }
        false
    }
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

/// Waits for `thread` until `limit`. `JoinHandle::join` has no limit. On a blocked keyboard bus
/// there is nothing to wait for: a transfer cannot be stopped, and it changes no rail.
pub(crate) fn ended(thread: &JoinHandle<()>, limit: Duration) -> bool {
    let start = Instant::now();
    while !thread.is_finished() {
        if start.elapsed() >= limit || bus_blocked() {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENV_LOCK;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn starts_and_stops_do_not_wait_and_only_the_last_worker_runs() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        static AT_ONCE: AtomicUsize = AtomicUsize::new(0);
        let worker = Worker::new();
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel();
        worker.start(move |_| {
            AT_ONCE.fetch_add(1, Ordering::SeqCst);
            started.send(()).unwrap();
            // A check that does not look at its flag.
            held.recv().unwrap();
            AT_ONCE.fetch_sub(1, Ordering::SeqCst);
        });
        running.recv_timeout(LONG).unwrap();

        let start = Instant::now();
        for _ in 0..20 {
            worker.start(|_| {
                RUNS.fetch_add(1, Ordering::SeqCst);
                assert_eq!(AT_ONCE.load(Ordering::SeqCst), 0);
            });
        }
        assert!(start.elapsed() < Duration::from_millis(500));
        assert_eq!(RUNS.load(Ordering::SeqCst), 0);

        let (done, last) = mpsc::channel();
        worker.start(move |_| done.send(()).unwrap());
        release.send(()).unwrap();
        last.recv_timeout(LONG).unwrap();
        assert!(worker.finish(LONG));
        assert_eq!(RUNS.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn finish_has_a_limit() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let worker = Worker::new();
        assert!(worker.finish(Duration::ZERO));
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel();
        worker.start(move |stop| {
            started.send(()).unwrap();
            held.recv().unwrap();
            assert!(stop.load(Ordering::Acquire));
        });
        running.recv_timeout(LONG).unwrap();
        assert!(!worker.finish(Duration::from_millis(20)));

        // A worker that hangs in a transfer on the blocked bus is left behind.
        let dir = std::env::temp_dir().join(format!("cz-cap-blocked-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("dev")).unwrap();
        std::fs::write(dir.join("dev/i2c-1"), "timeout").unwrap();
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        assert!(crate::check_bus().is_err());
        let start = Instant::now();
        assert!(!worker.finish(LONG));
        assert!(start.elapsed() < Duration::from_secs(1));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(crate::check_bus().is_ok());
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        release.send(()).unwrap();
        assert!(worker.finish(LONG));
    }
}
