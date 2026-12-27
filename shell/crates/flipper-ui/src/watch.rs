//! A value refreshed on a background thread.
//!
//! Every scene that shows live system state has the same shape in the prototype:
//! `enter()` starts a `setInterval`, `exit()` clears it, and the render function
//! draws whatever the last response left behind. The interval exists because the
//! data is expensive: `mmcli -m 0 -J` plus three `qmicli` calls, or a `git fetch`,
//! take hundreds of milliseconds to tens of seconds.
//!
//! Doing that on the render loop would stall the panel, so a `Watch` owns a thread
//! that refreshes at a fixed cadence and hands the newest value over a mutex. The
//! loop only ever locks, clones and draws.
//!
//! The thread stops when the `Watch` is dropped, which is what makes this the
//! equivalent of `exit()`: closing a screen drops its watch and the polling stops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

struct Shared<T> {
    value: Mutex<T>,
    dirty: AtomicBool,
    /// Set on drop. The thread waits on `wake` rather than sleeping, so a dropped
    /// watch stops within microseconds instead of at the end of its interval.
    stop: Mutex<bool>,
    /// A refresh asked for while a read is running, which can miss what changed.
    again: AtomicBool,
    wake: Condvar,
}

pub struct Watch<T: Send + 'static> {
    shared: Arc<Shared<T>>,
}

impl<T: Clone + PartialEq + Send + 'static> Watch<T> {
    /// Start polling. `fetch` runs immediately, then every `interval`.
    pub fn spawn(
        name: &str,
        interval: Duration,
        initial: T,
        fetch: impl Fn() -> T + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            value: Mutex::new(initial),
            dirty: AtomicBool::new(false),
            stop: Mutex::new(false),
            again: AtomicBool::new(false),
            wake: Condvar::new(),
        });
        let s = Arc::clone(&shared);
        thread::Builder::new()
            .name(name.into())
            .spawn(move || loop {
                s.again.store(false, Ordering::Relaxed);
                let fresh = fetch();
                {
                    let mut cur = s.value.lock().unwrap();
                    if *cur != fresh {
                        *cur = fresh;
                        s.dirty.store(true, Ordering::Relaxed);
                    }
                }
                let stop = s.stop.lock().unwrap();
                let idle = |stop: &mut bool| !*stop && !s.again.load(Ordering::Relaxed);
                let (stop, _) = s.wake.wait_timeout_while(stop, interval, idle).unwrap();
                if *stop {
                    return;
                }
            })
            .expect("spawn watch thread");
        Self { shared }
    }

    pub fn get(&self) -> T {
        self.shared.value.lock().unwrap().clone()
    }

    /// True once per change, so a caller repaints only when something moved.
    pub fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::Relaxed)
    }

    /// Overwrite the value without waiting for the next poll.
    ///
    /// This is the optimistic write the prototype does on every setter: flip the
    /// local value so the row redraws on the same frame as the key press, and let
    /// the next poll reconcile if the system disagreed.
    pub fn set(&self, value: T) {
        *self.shared.value.lock().unwrap() = value;
        self.shared.dirty.store(true, Ordering::Relaxed);
    }

    /// Poll again now instead of at the end of the current interval.
    pub fn refresh_now(&self) {
        let _stop = self.shared.stop.lock().unwrap();
        self.shared.again.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}

impl<T: Send + 'static> Drop for Watch<T> {
    fn drop(&mut self) {
        *self.shared.stop.lock().unwrap() = true;
        self.shared.wake.notify_all();
    }
}

/// What `fetch` gives within `limit`, for a read that is quick unless the hardware is
/// stuck. One that is stuck goes on without the caller.
pub fn soon<T: Send + 'static>(
    limit: Duration,
    fetch: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new().name("soon".into()).spawn(move || tx.send(fetch()));
    spawned.ok().and_then(|_| rx.recv_timeout(limit).ok())
}

struct Slot<T> {
    next: Option<T>,
    writing: Option<T>,
}

/// A value written on a thread of its own, only ever the newest: one that is replaced
/// before its turn is never written, so slow writes do not queue up. The thread stays
/// for as long as the process.
pub struct Latest<T> {
    shared: Arc<(Mutex<Slot<T>>, Condvar)>,
}

impl<T: Copy + Send + 'static> Latest<T> {
    /// `prepare` runs once on the thread, before the first write.
    pub fn spawn(
        name: &str,
        prepare: impl FnOnce() + Send + 'static,
        mut write: impl FnMut(T) + Send + 'static,
    ) -> Self {
        let shared = Arc::new((Mutex::new(Slot { next: None, writing: None }), Condvar::new()));
        let s = Arc::clone(&shared);
        let run = move || {
            prepare();
            loop {
                let value = {
                    let mut slot = s.1.wait_while(held(&s.0), |slot| slot.next.is_none()).unwrap();
                    slot.writing = slot.next.take();
                    slot.writing
                };
                value.into_iter().for_each(&mut write);
                held(&s.0).writing = None;
            }
        };
        if let Err(e) = thread::Builder::new().name(name.into()).spawn(run) {
            eprintln!("{name:<14} no thread, nothing is written: {e}");
        }
        Self { shared }
    }

    /// Have `value` written next, in place of one still waiting.
    pub fn set(&self, value: T) {
        held(&self.shared.0).next = Some(value);
        self.shared.1.notify_one();
    }

    /// The value that will be there once the writes are done. None: they are.
    pub fn pending(&self) -> Option<T> {
        let slot = held(&self.shared.0);
        slot.next.or(slot.writing)
    }
}

fn held<T>(slot: &Mutex<Slot<T>>) -> MutexGuard<'_, Slot<T>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(5);

    #[test]
    fn only_the_newest_value_waits_for_a_slow_write() {
        let (started, seen) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        let writer = Latest::spawn(
            "test-latest",
            || {},
            move |value: u32| {
                started.send(value).unwrap();
                wait.recv().unwrap();
            },
        );
        assert_eq!(writer.pending(), None);
        writer.set(0);
        assert_eq!(seen.recv_timeout(LONG).unwrap(), 0);
        assert_eq!(writer.pending(), Some(0), "still being written");

        // The bus hangs, and none of these waits for it.
        for value in 1..=100 {
            writer.set(value);
        }
        assert_eq!(writer.pending(), Some(100));
        go.send(()).unwrap();
        assert_eq!(seen.recv_timeout(LONG).unwrap(), 100, "1 to 99 are never written");
        go.send(()).unwrap();
        while writer.pending().is_some() {
            thread::yield_now();
        }
        assert!(seen.try_recv().is_err());
    }

    #[test]
    fn a_refresh_during_a_read_causes_another_read() {
        let (started, seen) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        let watch = Watch::spawn("test-watch", LONG * 10, 0, move || {
            started.send(()).unwrap();
            wait.recv().unwrap_or(0)
        });
        for value in 1..=3 {
            seen.recv_timeout(LONG).unwrap();
            watch.refresh_now();
            go.send(value).unwrap();
        }
        seen.recv_timeout(LONG).unwrap();
        assert_eq!(watch.get(), 3);
        go.send(4).unwrap();
        assert!(seen.recv_timeout(Duration::from_millis(50)).is_err(), "nobody asked again");
        watch.refresh_now();
        seen.recv_timeout(LONG).unwrap();
        assert_eq!(watch.get(), 4);
    }

    #[test]
    fn soon_does_not_wait_for_a_stuck_read() {
        assert_eq!(soon(LONG, || 7), Some(7));
        let (go, wait) = mpsc::channel::<()>();
        assert_eq!(soon(Duration::from_millis(10), move || wait.recv()), None);
        drop(go);
    }
}
