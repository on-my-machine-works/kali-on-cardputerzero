//! cz-runner: run Kali CLI tools under a memory/CPU cap and stream their
//! output to the UI without ever starving it.
//!
//! * [`spawn`] starts a [`Spec`] inside
//!   `systemd-run --user --scope --quiet -p MemoryMax=96M -p CPUQuota=80%`
//!   (or, when no user systemd bus is reachable, as a plain process group),
//!   with `PR_SET_PDEATHSIG` so a SIGKILLed UI still takes its tools with it.
//! * Output arrives as [`Event`]s, one per stdout/stderr line, on the
//!   runner's single background thread (a current-thread tokio runtime).
//! * [`stream::JsonLinesReader`], [`stream::XmlIncrementalReader`] turn
//!   lines into typed records; [`throttle::Throttle`] batches them and hands
//!   them to the Slint event loop at most 15 times a second.
//! * [`shutdown`] SIGTERMs every live process group, SIGKILLs stragglers,
//!   and returns within 300 ms; it also deletes registered temp files.
//! * [`handoff::open_in_term`] shows an interactive program in cz-term.
//! * `CZ_FIXTURE_DIR=/path` replays recorded output instead of running
//!   anything, so every screen is testable offline without privileges.

pub mod fixture;
pub mod handoff;
pub mod job;
pub mod rt;
pub mod stream;
pub mod throttle;
pub mod xml;

pub use fixture::{fixture_dir, fixture_mode};
pub use job::{
    collect, register_temp, running_pgids, shutdown, spawn, Collected, Ending, Event, Job, Spec,
};
pub use stream::{JsonLinesReader, XmlIncrementalReader};
pub use throttle::Throttle;
pub use xml::XmlNode;
