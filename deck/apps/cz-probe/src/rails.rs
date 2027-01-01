//! Reads and switches the rails on a thread of its own.
//!
//! All but one are behind `i2c-1`, and a read takes seconds when that bus is blocked. The screen
//! must not wait for that.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::{BusFault, Rail, RailError, RailStatus};

use crate::ioe;
use crate::state::Msg;

/// A read of a blocked bus holds a thread for a second or two, so it does not come every second.
const FAULT_PAUSE: Duration = Duration::from_secs(5);

/// Does the work. A test puts a slow one here.
pub trait Header: Send + 'static {
    fn read(&mut self) -> (RailStatus, Option<BusFault>);
    fn read_chip(&mut self) -> ioe::Status;
    fn set(&mut self, rail: Rail, on: bool) -> Result<(), RailError>;
}

struct Device;

impl Header for Device {
    fn read(&mut self) -> (RailStatus, Option<BusFault>) {
        match cz_cap::check_bus() {
            Ok(()) => (cz_cap::read_rails(), None),
            Err(fault) => {
                let rails = RailStatus {
                    grove_fun: cz_cap::read_grove_pins(),
                    ..RailStatus::default()
                };
                (rails, Some(fault))
            }
        }
    }

    fn read_chip(&mut self) -> ioe::Status {
        ioe::read()
    }

    fn set(&mut self, rail: Rail, on: bool) -> Result<(), RailError> {
        match crate::arb::cap_lock_holder() {
            Some(holder) => Err(RailError::Busy(holder)),
            None => cz_cap::set_rail(crate::APP, rail, on),
        }
    }
}

enum Job {
    Read { chip: bool },
    Set(Rail, bool),
}

/// Ends with the app. Nobody waits for it: a transfer cannot be stopped.
pub struct RailWorker {
    jobs: Sender<Job>,
    reading: Arc<AtomicBool>,
}

impl RailWorker {
    pub fn start(post: impl Fn(Msg) + Send + 'static) -> Self {
        Self::with(Device, post)
    }

    fn with(mut header: impl Header, post: impl Fn(Msg) + Send + 'static) -> Self {
        let (jobs, queue) = mpsc::channel();
        let reading = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&reading);
        thread::spawn(move || {
            for job in queue {
                match job {
                    Job::Set(rail, on) => {
                        let result = header.set(rail, on);
                        post(Msg::RailSet { rail, on, result });
                    }
                    Job::Read { chip } => {
                        let (rails, fault) = header.read();
                        let chip = (chip && fault.is_none()).then(|| header.read_chip());
                        done.store(false, Ordering::Release);
                        post(Msg::Rails { rails, fault, chip });
                    }
                }
            }
        });
        Self { jobs, reading }
    }

    /// The rails, and the power chip too if `chip` is set. Does nothing while an earlier read is
    /// still on its way.
    pub fn read(&self, chip: bool) {
        if !self.reading.swap(true, Ordering::AcqRel) {
            let _ = self.jobs.send(Job::Read { chip });
        }
    }

    pub fn set(&self, rail: Rail, on: bool) {
        let _ = self.jobs.send(Job::Set(rail, on));
    }
}

/// When the next of the reads that come by themselves is due.
#[derive(Default)]
pub struct Poll {
    not_before: Option<Instant>,
}

impl Poll {
    pub fn answered(&mut self, fault: bool, now: Instant) {
        self.not_before = fault.then(|| now + FAULT_PAUSE);
    }

    pub fn due(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|t| now >= t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    const LONG: Duration = Duration::from_secs(5);

    /// A bus that answers when the test says so.
    struct Slow {
        started: Sender<&'static str>,
        go: Receiver<()>,
    }

    impl Header for Slow {
        fn read(&mut self) -> (RailStatus, Option<BusFault>) {
            self.started.send("read").unwrap();
            self.go.recv().unwrap();
            (RailStatus::default(), Some(BusFault::SclStuckOrTimeout))
        }

        fn read_chip(&mut self) -> ioe::Status {
            unreachable!("the bus is blocked")
        }

        fn set(&mut self, _: Rail, _: bool) -> Result<(), RailError> {
            self.started.send("set").unwrap();
            self.go.recv().unwrap();
            Ok(())
        }
    }

    #[test]
    fn reads_do_not_stack_while_the_bus_hangs() {
        let (started, seen) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        let (post, posted) = mpsc::channel();
        let worker = RailWorker::with(Slow { started, go: wait }, move |m| post.send(m).unwrap());
        let start = Instant::now();
        for _ in 0..100 {
            worker.read(true);
        }
        worker.set(Rail::Grove5v, true);
        assert!(start.elapsed() < Duration::from_secs(1));

        assert_eq!(seen.recv_timeout(LONG).unwrap(), "read");
        go.send(()).unwrap();
        assert!(matches!(
            posted.recv_timeout(LONG).unwrap(),
            Msg::Rails { .. }
        ));
        // The switch is next, not a second read.
        assert_eq!(seen.recv_timeout(LONG).unwrap(), "set");
        go.send(()).unwrap();
        assert!(matches!(
            posted.recv_timeout(LONG).unwrap(),
            Msg::RailSet { .. }
        ));

        worker.read(true);
        assert_eq!(seen.recv_timeout(LONG).unwrap(), "read");
        go.send(()).unwrap();
    }

    #[test]
    fn a_blocked_bus_is_asked_less_often() {
        let now = Instant::now();
        let mut poll = Poll::default();
        assert!(poll.due(now));
        poll.answered(true, now);
        assert!(!poll.due(now + Duration::from_secs(1)));
        assert!(poll.due(now + FAULT_PAUSE));
        poll.answered(false, now);
        assert!(poll.due(now));
    }
}
