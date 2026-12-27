//! The tunnel programs, which `systemd` runs.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use cz_os::signals::pause;

use super::device::Device;
use super::error::{failed, Result};
use super::faults;
use super::state::State;

pub const WATCHER: &str = "cz-tunnel-portal-grace.service";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const LINK_LIMIT: Duration = Duration::from_secs(5);

impl Device {
    /// `verb` is `start` or `restart`.
    pub fn start_unit(&self, verb: &str, unit: &str) -> Result<()> {
        if self.fake_units {
            return faults::start_unit(self, verb, unit);
        }
        match self.ask(&[SYSTEMCTL, verb, unit]) {
            Some(done) if done.ok() => Ok(()),
            done => {
                let why = done.map_or("it cannot be run".into(), |done| done.why());
                failed(format!("systemctl {verb} {unit} failed: {why}"))
            }
        }
    }

    pub fn stop_unit(&self, unit: &str) {
        if unit == WATCHER && self.is_watcher.get() {
            return;
        }
        if self.fake_units {
            faults::stop_unit(self, unit);
            return;
        }
        self.ask(&[SYSTEMCTL, "stop", unit]);
        self.ask(&[SYSTEMCTL, "reset-failed", unit]);
    }

    pub fn is_active(&self, unit: &str) -> bool {
        if self.fake_units {
            return faults::is_active(self, unit);
        }
        let done = self.ask(&[SYSTEMCTL, "is-active", "--quiet", unit]);
        done.is_some_and(|done| done.ok())
    }

    pub fn property(&self, unit: &str, name: &str) -> String {
        let done = self.ask(&[SYSTEMCTL, "show", "-p", name, "--value", unit]);
        done.map_or(String::new(), |done| done.text().trim().into())
    }

    pub fn wait_for_link(&self, name: &str, unit: &str) -> Result<()> {
        if self.fake_net || self.fake_units {
            return Ok(());
        }
        let end = Instant::now() + LINK_LIMIT;
        while !self.has_link(name) {
            let why = if !self.is_active(unit) {
                format!("{unit} exited before creating {name}")
            } else if Instant::now() >= end {
                format!("Timed out waiting for tunnel interface {name}")
            } else {
                pause(Duration::from_millis(100))?;
                continue;
            };
            self.stop_unit(unit);
            return failed(why);
        }
        Ok(())
    }

    pub fn wait_for_port(&self, port: u16, unit: &str, limit: Duration) -> Result<()> {
        if self.fake_units {
            return Ok(());
        }
        let end = Instant::now() + limit;
        while !is_open(port) {
            let why = if !self.is_active(unit) {
                let journal = [
                    "/usr/bin/journalctl",
                    "-u",
                    unit,
                    "-n",
                    "6",
                    "--no-pager",
                    "-o",
                    "cat",
                ];
                let journal = self
                    .ask(&journal)
                    .map(|done| done.text().trim().to_string());
                let why = journal.filter(|text| !text.is_empty());
                let why = why.unwrap_or("worker exited before opening 127.0.0.1 listener".into());
                format!("{unit} failed to start:\n{why}")
            } else if Instant::now() >= end {
                format!("Timed out waiting for {unit} to listen on 127.0.0.1:{port}")
            } else {
                pause(Duration::from_millis(100))?;
                continue;
            };
            self.stop_unit(unit);
            return failed(why);
        }
        Ok(())
    }

    /// Starts the program that ends the grace time. The state must have the time already, and
    /// without this program, the grace time must not begin.
    pub fn start_watcher(&self) -> Result<()> {
        let pending = |state: State| {
            state.active
                && !matches!(state.status.as_str(), "off" | "killswitch-hold")
                && state.has_grace()
        };
        self.stop_unit(WATCHER);
        self.start_unit("start", WATCHER)?;
        if !self.fake_units {
            pause(Duration::from_millis(60))?;
        }
        if !self.is_active(WATCHER) && pending(self.state()) {
            return failed(format!(
                "{WATCHER} is not active after start; refusing unsupervised portal-grace"
            ));
        }
        Ok(())
    }
}

pub fn is_open(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&address, Duration::from_millis(150)).is_ok()
}
