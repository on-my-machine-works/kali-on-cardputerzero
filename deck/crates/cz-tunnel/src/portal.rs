//! The grace time for the login page of a hotel or a train. The tunnel is up, but the device can
//! also reach the network directly, until the page is done or the time is over.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use cz_os::signals::{pause, uninterrupted};

use super::device::Device;
use super::error::{refused, told, Result, FAILED};
use super::network::LAN;
use super::nft::Rules;
use super::out;
use super::routes::{usb_host_of, Wanted};
use super::session::{storage_of, HOLD};
use super::share::Share;
use super::state::{now, State};
use super::switches::is_device_tunnel;
use super::units::WATCHER;
use super::uri::{host_port, Uri};

const CHECK_URL: &str = "http://connectivitycheck.gstatic.com/generate_204";
const CHECK_LIMIT: Duration = Duration::from_secs(2);

impl State {
    pub fn is_grace_over(&self) -> bool {
        self.has_grace() && self.portal_grace_until.is_none_or(|until| now() >= until)
    }

    fn end_grace(&mut self) {
        self.switches.dns = self.dns_after_grace();
        self.portal_grace_until = None;
        self.portal_grace_prev_dns = None;
    }
}

impl Device {
    pub fn share_of(&self, state: &State) -> Option<Share> {
        self.share().filter(|_| state.scene() == "travel-router")
    }

    /// The routes of a tunnel that is up. The top-level list is for the panel.
    pub fn route_session(&self, state: &mut State, share: Option<&Share>) -> Result<()> {
        let host = usb_host_of(&state.owned.routing);
        let wanted = Wanted::device(state, share, host.as_deref());
        self.set_routes(&wanted, &mut state.owned.routing)?;
        state
            .pinned_routes
            .clone_from(&state.owned.routing.pinned_routes);
        Ok(())
    }

    /// `wait-lan` stays when `lan0` is still away.
    fn status_after(&self, state: &State, next: &'static str) -> &'static str {
        if state.status == "wait-lan" && !self.has_link(LAN) {
            "wait-lan"
        } else {
            next
        }
    }

    /// Closes the device again. When that fails, a strict kill switch holds, and without one the
    /// tunnel goes down: the open firewall never stays.
    pub fn end_grace(&self, reason: &str) -> Result<State> {
        let mut state = self.state();
        if !state.active || !state.has_grace() {
            return Ok(state);
        }
        state.end_grace();
        state.detail = format!("Re-engaged strict tunnel + DNS after portal-grace ({reason})");
        if let Err(e) = self.protect(&mut state) {
            if state.switches.is_strict() {
                let why = format!("portal-grace expiration recovery failed ({e})");
                return self.hold_after_failure(state, &why);
            }
            self.event("down", &state);
            return self.end(state, false, &format!("portal-grace-recovery-failed: {e}"));
        }
        self.stop_unit(WATCHER);
        self.changed();
        Ok(state)
    }

    /// The firewall is first, so that nothing leaves while the rest changes.
    fn protect(&self, state: &mut State) -> Result<()> {
        let share = self.share_of(state);
        state.set_status(self.status_after(state, "up"));
        self.load_rules_anyway(&Rules::of(state, share.as_ref()))?;
        state.owned.nft_table = true;
        self.route_session(state, share.as_ref())?;
        if state.switches.dns == "tunnel-strict" {
            self.use_dns(&state.tunnel_dns, storage_of(state), true)?;
            state.owned.dns_modified = true;
        }
        self.save_anyway(state)
    }

    pub fn start_grace(&self, seconds: i64) -> Result<()> {
        if !(5..=3600).contains(&seconds) {
            return refused("--seconds must be between 5 and 3600");
        }
        let before = self.state();
        if !before.active {
            return refused("Cannot enter portal-grace when cz-tunnel is inactive");
        }
        if !is_device_tunnel(&before.switches.scope) {
            return refused(format!(
                "portal-grace applies to shield/travel-router TUN scenes (active scope: {})",
                before.switches.scope
            ));
        }
        let mut state = before.clone();
        if !state.switches.in_grace() {
            state.portal_grace_prev_dns = Some(state.switches.dns.clone());
        }
        state.switches.dns = format!("portal-grace={seconds}");
        state.portal_grace_until = Some(now() + seconds);
        state.detail = format!("Captive-portal grace window active ({seconds}s)");
        state.set_status(self.status_after(&state, "portal-grace"));
        let share = self.share_of(&state);
        let host = usb_host_of(&state.owned.routing);
        let wanted = Wanted::device(&state, share.as_ref(), host.as_deref());
        self.check_routes_are_free(&wanted, &state.owned.routing)?;

        let mut is_open = false;
        let opened = (|| {
            // The time comes first: a watcher without it ends at once.
            self.save(&mut state)?;
            self.start_watcher()?;
            is_open = true;
            self.set_routes(&wanted, &mut state.owned.routing)?;
            state
                .pinned_routes
                .clone_from(&state.owned.routing.pinned_routes);
            self.restore_dns(true);
            let mut rules = Rules::of(&state, share.as_ref());
            rules.status = "portal-grace";
            self.load_rules(&rules)?;
            state.owned.nft_table = true;
            self.save(&mut state)
        })();
        if let Err(e) = opened {
            uninterrupted(|| self.undo_grace(before, state, is_open))?;
            let why = "Failed to enter portal-grace; strict tunnel protection kept active";
            return Err(told(format!("{why} ({e})"), e.code().max(FAILED)));
        }
        self.changed();
        out::line(format!(
            "[{}] Captive-portal grace window active for {seconds}s",
            state.badge
        ));
        Ok(())
    }

    fn undo_grace(&self, mut before: State, now: State, is_open: bool) -> Result<()> {
        self.stop_unit(WATCHER);
        self.changed();
        if !is_open && !before.has_grace() {
            return self.save_anyway(&mut before);
        }
        before.owned = now.owned;
        before.end_grace();
        let Err(e) = self.protect(&mut before) else {
            return Ok(());
        };
        if before.switches.is_strict() {
            self.hold_after_failure(before, &format!("portal-grace rollback failed ({e})"))?;
        } else {
            self.event("down", &before);
            self.end(before, false, &format!("portal-grace-rollback-failed: {e}"))?;
        }
        Ok(())
    }

    /// The program of the unit `cz-tunnel-portal-grace`.
    pub fn watch_grace(&self) -> Result<()> {
        self.is_watcher.set(true);
        let seconds = |name, default| {
            let own = self.var(name).and_then(|text| text.parse().ok());
            Duration::try_from_secs_f64(own.unwrap_or(default)).unwrap_or(CHECK_LIMIT)
        };
        let first_check = Instant::now() + seconds("CZ_TUNNEL_PORTAL_MIN_WAIT", 5.0);
        let interval = seconds("CZ_TUNNEL_PORTAL_POLL_INTERVAL", 3.0);
        loop {
            let state = self.state();
            let is_up = state.active && !matches!(state.status.as_str(), "off" | HOLD);
            if !is_up || !state.has_grace() {
                return Ok(());
            }
            let reason = if state.is_grace_over() {
                "timer-expired"
            } else if state.status == "portal-grace"
                && Instant::now() >= first_check
                && self.is_portal_done()
            {
                "http-204-cleared"
            } else {
                pause(interval)?;
                continue;
            };
            return self.locked(|| self.end_grace(reason).map(drop));
        }
    }

    /// A portal answers this address with its own page.
    fn is_portal_done(&self) -> bool {
        let url = self.var("CZ_TUNNEL_PORTAL_CHECK_URL").unwrap_or(CHECK_URL);
        http_status(url) == Some(204)
    }
}

fn http_status(url: &str) -> Option<u16> {
    let uri = Uri::parse(url).filter(|uri| uri.scheme == "http")?;
    let (host, port) = (uri.host(), uri.port().ok()?.unwrap_or(80));
    let after = &url["http://".len()..];
    let path = after.find('/').map_or("/", |at| &after[at..]);
    let end = Instant::now() + CHECK_LIMIT;
    let left = || Some(end.saturating_duration_since(Instant::now())).filter(|t| !t.is_zero());
    let addresses = (host.as_str(), port).to_socket_addrs().ok()?;
    let mut to = addresses
        .filter_map(|address| TcpStream::connect_timeout(&address, left()?).ok())
        .next()?;
    to.set_write_timeout(left()).ok()?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Mozilla/5.0 (CardputerZero)\r\n\
         Accept-Encoding: identity\r\nConnection: close\r\n\r\n",
        host_port(&host, port)
    );
    to.write_all(request.as_bytes()).ok()?;
    let mut answer = Vec::new();
    while !answer.contains(&b'\n') && answer.len() < 256 {
        to.set_read_timeout(Some(left()?)).ok()?;
        let mut buf = [0; 256];
        match to.read(&mut buf).ok()? {
            0 => break,
            n => answer.extend_from_slice(&buf[..n]),
        }
    }
    let answer = String::from_utf8_lossy(&answer);
    let mut words = answer.split_whitespace();
    let is_http = words.next()?.starts_with("HTTP/");
    is_http.then(|| words.next()?.parse().ok())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn only_status_204_ends_the_grace_time() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answers = ["204 No Content", "302 Found", "200 OK", "x"];
        let server = std::thread::spawn(move || {
            for answer in answers {
                let (mut client, _) = listener.accept().unwrap();
                let mut request = [0; 512];
                let n = client.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..n]).into_owned();
                assert!(request.starts_with("GET /generate_204?a=1 HTTP/1.1\r\nHost: 127.0.0.1:"));
                client
                    .write_all(format!("HTTP/1.1 {answer}\r\n\r\n").as_bytes())
                    .unwrap();
            }
        });
        let ask = || http_status(&format!("http://127.0.0.1:{port}/generate_204?a=1"));
        assert_eq!(
            [ask(), ask(), ask(), ask()],
            [Some(204), Some(302), Some(200), None]
        );
        server.join().unwrap();
        assert_eq!(ask(), None, "nobody listens");
        assert_eq!(http_status("https://127.0.0.1/"), None);
    }
}
