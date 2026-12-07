//! Batch bursty records and flush them at most N times a second.
//!
//! tshark can print thousands of lines a second on a busy LAN; repainting a
//! 320x170 software framebuffer for each would starve the UI thread on a
//! Cortex-A53. A [`Throttle`] collects records on the runner thread and calls
//! the flush closure with a whole batch at most `hz` times per second
//! (15 Hz for cz-deck), plus once more when the stream ends.

use std::time::Duration;

use tokio::sync::mpsc;

/// Default UI update ceiling.
pub const UI_HZ: u32 = 15;

/// Sender half; clone freely, push from any thread.
pub struct Throttle<T> {
    tx: mpsc::UnboundedSender<T>,
}

impl<T> Clone for Throttle<T> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone() }
    }
}

impl<T: Send + 'static> Throttle<T> {
    /// Flush batches to `flush` (on the runner thread) at most `hz` per second.
    pub fn new(hz: u32, mut flush: impl FnMut(Vec<T>) + Send + 'static) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<T>();
        let period = Duration::from_micros(1_000_000 / u64::from(hz.max(1)));
        crate::rt::spawn(async move {
            let mut last = tokio::time::Instant::now() - period;
            loop {
                let Some(first) = rx.recv().await else { break };
                let mut batch = vec![first];
                // Wait out the rest of the period, gathering everything that arrives.
                let due = last + period;
                let mut closed = false;
                loop {
                    tokio::select! {
                        biased;
                        item = rx.recv() => match item {
                            Some(i) => batch.push(i),
                            None => { closed = true; break; }
                        },
                        _ = tokio::time::sleep_until(due) => break,
                    }
                }
                last = tokio::time::Instant::now();
                flush(batch);
                if closed {
                    break;
                }
            }
        });
        Self { tx }
    }

    /// Queue one record (dropped silently once the app is exiting).
    pub fn push(&self, item: T) {
        let _ = self.tx.send(item);
    }
}

#[cfg(feature = "slint")]
impl<T: Send + 'static> Throttle<T> {
    /// A 15 Hz throttle whose batches are applied on the Slint event loop.
    pub fn to_event_loop(apply: impl FnMut(Vec<T>) + Send + Clone + 'static) -> Self {
        Self::new(UI_HZ, move |batch| {
            let mut apply = apply.clone();
            let _ = slint::invoke_from_event_loop(move || apply(batch));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn bursts_are_batched_to_15hz() {
        let flushes: Arc<Mutex<Vec<usize>>> = Arc::default();
        let f = flushes.clone();
        let t = Throttle::new(UI_HZ, move |b: Vec<u32>| f.lock().unwrap().push(b.len()));
        let start = std::time::Instant::now();
        let mut n = 0u32;
        // ~5000 records/s for one second.
        while start.elapsed() < Duration::from_millis(1000) {
            for _ in 0..50 {
                t.push(n);
                n += 1;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(t);
        std::thread::sleep(Duration::from_millis(200));
        let fl = flushes.lock().unwrap();
        let total: usize = fl.iter().sum();
        assert_eq!(total, n as usize, "no record may be lost");
        // 1 s at 15 Hz (+1 leading, +1 trailing flush).
        assert!(fl.len() <= 17, "{} flushes in 1s", fl.len());
        assert!(fl.len() >= 10, "{} flushes in 1s", fl.len());
    }
}
