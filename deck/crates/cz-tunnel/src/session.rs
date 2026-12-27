//! Ends a session, holds the device closed, and brings an earlier session back.

use std::time::Duration;

use super::device::Device;
use super::error::{failed, Error, Result};
use super::files::{remove, replace, Snapshot};
use super::hooks::{LOST, LOW};
use super::network::{Table, LAN};
use super::nft::{chain, drops_dns, Rules};
use super::process::Program;
use super::routes::{usb_host_of, Wanted};
use super::scenes::{APT_CONF, PROMPT_TAG, PROXYCHAINS, PROXY_ENV};
use super::state::{now, Owned, Routing, State};
use super::store::EPHEMERAL;
use super::switches::is_device_tunnel;
use super::units::WATCHER;

pub const HOLD: &str = "killswitch-hold";
const SHARE_START_LIMIT: Duration = Duration::from_secs(35);
const SHARE_STOP_LIMIT: Duration = Duration::from_secs(15);
const SHARE_LAST_WORDS: Duration = Duration::from_secs(5);

/// The session from before `up`, for a rollback.
pub struct Before {
    pub state: State,
    pub has_file: bool,
    files: Snapshot,
}

impl Before {
    pub fn take(device: &Device) -> Before {
        Before {
            state: device.state(),
            has_file: device.has_state(),
            files: Snapshot::take(&device.run_dir),
        }
    }

    /// The device must stay closed until the next session is up.
    pub fn is_closed(&self) -> bool {
        self.state.status == HOLD || (self.state.active && self.state.switches.is_strict())
    }
}

impl Device {
    /// Puts back all that a session changed, except for the firewall. `was_up` is false for a
    /// session that did not come up.
    fn release(&self, state: &mut State, was_up: bool) {
        if state.has_grace() || state.status == "portal-grace" {
            self.stop_unit(WATCHER);
        }
        for unit in state.worker_unit.iter().chain(&state.aux_units) {
            self.stop_unit(unit);
        }
        for link in &state.owned.ifaces {
            // The others end with their program.
            if matches!(link.as_str(), "wg0" | "tailscale0")
                || (!self.fake_net && self.has_link(link))
            {
                self.delete_link(link);
            }
        }
        self.remove_routes(&mut state.owned.routing);
        if self.has_tunnel_dns() {
            self.restore_dns(false);
        }
        for shim in [PROXY_ENV, APT_CONF, PROXYCHAINS, PROMPT_TAG] {
            let _ = remove(&self.run_file(shim));
        }
        if state.owned.lan0_unmanaged || state.lan0_unmanaged {
            self.give_lan_back();
        }
        self.end_share(state, was_up);
        self.restore_forward(state.owned.prev_ip_forward.as_deref());
        let _ = std::fs::remove_dir_all(self.run_file("workers"));
    }

    fn end_share(&self, state: &State, was_up: bool) {
        let is_ours = state.owned.auto_started_share;
        let is_router = was_up && state.scene() == "travel-router";
        if !(is_ours || is_router) || self.is_on("CZ_SHARE_KEEP_ACTIVE") || !self.has_cz_share() {
            return;
        }
        if let Some(uplink) = state.owned.prev_share_uplink.as_deref().filter(|_| is_ours) {
            let _ = self.set_share_uplink(uplink);
        }
        // A start that took too long can leave parts behind.
        if is_ours || self.share().is_some() {
            let _ = self.cz_share("off", SHARE_STOP_LIMIT);
        }
    }

    pub fn has_cz_share(&self) -> bool {
        !self.sandbox || self.has("CZ_SHARE_BIN")
    }

    fn cz_share(&self, mode: &str, limit: Duration) -> Result<()> {
        let program = self.path("CZ_SHARE_BIN", "/usr/bin/cz-share");
        let done = self.run(&Program {
            argv: &[&program.to_string_lossy(), mode],
            limit: Some(limit),
            // It must not call `_refresh-share`, because this process has the lock.
            env: &[("CZ_TUNNEL_CALLER", "1")],
            last_words: Some(SHARE_LAST_WORDS),
            ..Program::default()
        })?;
        if done.ok() {
            return Ok(());
        }
        failed(done.why())
    }

    /// Starts sharing for a travel router. `state` knows it first, so that a rollback ends it.
    pub fn start_share(&self, state: &mut State, mode: &str) -> Result<()> {
        state.owned.prev_share_uplink = Some(self.share_uplink());
        state.owned.auto_started_share = true;
        if let Some(profile) = &state.profile {
            self.set_share_uplink(profile)?;
        }
        match self.cz_share(mode, SHARE_START_LIMIT) {
            Ok(()) => {}
            Err(Error::Stopped) => return Err(Error::Stopped),
            Err(e) => {
                return failed(format!(
                    "Net Sharing ({mode}) failed to start for travel-router: {e}"
                ));
            }
        }
        if self.share().is_none() {
            return failed("Net Sharing did not publish active downstream interface state");
        }
        Ok(())
    }

    fn share_uplink_file(&self) -> std::path::PathBuf {
        let state = self.path("CZ_SHARE_STATE_FILE", "/run/cz-share/state");
        let folder = self.given("CZ_SHARE_RUN_DIR");
        folder.map_or_else(
            || state.with_file_name("uplink"),
            |folder| folder.join("uplink"),
        )
    }

    fn share_uplink(&self) -> String {
        let uplink = super::files::first_line(&self.share_uplink_file());
        uplink.unwrap_or_else(|| "direct".into())
    }

    fn set_share_uplink(&self, uplink: &str) -> Result<()> {
        let path = self.share_uplink_file();
        let is_there = path.parent().is_some_and(|folder| folder.is_dir());
        if self.sandbox && !is_there && !self.has("CZ_SHARE_RUN_DIR") {
            return Ok(());
        }
        replace(&path, format!("{uplink}\n").as_bytes(), 0o644, None)
    }

    /// Ends a session. With `keeps_closed`, a strict kill switch stays.
    pub fn end(&self, mut state: State, keeps_closed: bool, reason: &str) -> Result<State> {
        self.release(&mut state, true);
        let next = if keeps_closed && state.switches.is_strict() {
            let detail = format!("Tunnel down ({reason}); strict kill-switch held");
            self.hold(&state, detail, None)?
        } else {
            let has_rules = state.owned.nft_table || state.status == HOLD;
            if has_rules || self.run_file("nftables.conf").is_file() {
                self.remove_rules();
            }
            self.save_off(format!("Stopped ({reason})"))?
        };
        self.mark(LOST, false);
        self.mark(LOW, false);
        self.changed();
        Ok(next)
    }

    fn save_off(&self, detail: String) -> Result<State> {
        let mut state = State {
            detail,
            ..State::default()
        };
        match self.save_anyway(&mut state) {
            // Without a file, the tunnel is off too.
            Err(e) if e.is_full_disk() => remove(&self.run_file("state.json"))?,
            done => done?,
        }
        Ok(state)
    }

    /// Nothing leaves the device any more, except for the USB host.
    fn hold(&self, state: &State, detail: String, failure: Option<String>) -> Result<State> {
        let mut held = State {
            scene: state.scene.clone(),
            profile: state.profile.clone(),
            switches: state.switches.clone(),
            failure_reason: failure,
            owned: Owned {
                nft_table: true,
                ..Owned::default()
            },
            since: Some(state.since.unwrap_or_else(now)),
            detail,
            ..State::default()
        };
        if held.switches.in_grace() {
            held.switches.dns = state.dns_after_grace();
        }
        held.set_status(HOLD);
        self.load_rules_anyway(&Rules::of(&held, self.share().as_ref()))?;
        self.save_anyway(&mut held)?;
        Ok(held)
    }

    /// The tunnel does not work any more, but its kill switch does.
    pub fn hold_after_failure(&self, mut state: State, why: &str) -> Result<State> {
        self.event("reconnect_fail", &state);
        self.release(&mut state, true);
        let detail = format!("Tunnel worker failed ({why}); strict kill-switch held");
        let held = self.hold(&state, detail, Some(why.into()))?;
        self.changed();
        self.check_hold()?;
        Ok(held)
    }

    fn check_hold(&self) -> Result<()> {
        let Table::Loaded(table) = self.table() else {
            return failed(
                "Failed to verify killswitch-hold firewall: table inet cz_tunnel is missing",
            );
        };
        let rules = chain(&table, "output_guard");
        let has = |words: [&str; 2]| rules.iter().any(|r| words.iter().all(|w| r.contains(w)));
        let is_closed = has(["\"usb0\"", "accept"])
            && has(["10.55.0.0/24", "accept"])
            && has(["\"wlan*\"", "drop"])
            && rules.iter().any(|rule| drops_dns(rule));
        if is_closed {
            return Ok(());
        }
        failed("Failed to verify killswitch-hold firewall invariants")
    }

    /// Undoes an `up` that did not work. `new` lists what it did.
    pub fn roll_back(&self, new: &mut State, before: &Before) -> Result<()> {
        self.release(new, false);
        if new.owned.nft_table && !before.is_closed() {
            self.remove_rules();
        }
        self.changed();
        let Err(e) = self.restore(before) else {
            return Ok(());
        };
        let mut old = before.state.clone();
        if before.is_closed() {
            self.hold_after_failure(old, &format!("rollback failed: {e}"))?;
        } else {
            self.release(&mut old, true);
            self.remove_rules();
            self.save_off(format!("Activation rolled back ({e})"))?;
        }
        Ok(())
    }

    /// Starts the earlier session again from its own files.
    fn restore(&self, before: &Before) -> Result<()> {
        before.files.put_back(&self.run_dir)?;
        let mut state = before.state.clone();
        let has_rules = self.run_file("nftables.conf").is_file();
        if !state.active {
            if state.status != HOLD {
                self.remove_rules();
            } else if has_rules {
                self.reload_rules()?;
            } else {
                self.load_rules(&Rules::of(&state, self.share().as_ref()))?;
            }
            return if before.has_file {
                self.save(&mut state)
            } else {
                remove(&self.run_file("state.json"))
            };
        }

        if state.owned.prev_ip_forward.is_some() {
            self.forward();
        }
        if state.owned.lan0_unmanaged && self.has_link(LAN) {
            self.take_lan()?;
        }
        let routing = std::mem::take(&mut state.owned.routing);
        let conf = self.worker_file("wg0.conf");
        if state.owned.ifaces.iter().any(|link| link == "wg0") && conf.is_file() {
            let link = state.wg_link.clone().flatten().unwrap_or_default();
            let conf = conf.display().to_string();
            self.make_wg(&link, Some(&conf), &mut state.owned.ifaces)?;
            if state.scene() == "dropbox" {
                let networks = routing
                    .pinned_routes
                    .iter()
                    .filter(|(_, link)| link == "wg0");
                let networks: Vec<_> = networks.map(|(network, _)| network.clone()).collect();
                self.add_pivot_routes(&networks, "wg0", &mut state.owned.routing)?;
            }
        }
        self.start_again(&state)?;
        self.route_again(&mut state, &routing)?;
        let in_grace = state.status == "portal-grace" || state.switches.in_grace();
        if state.owned.dns_modified && !in_grace {
            self.use_dns(&state.tunnel_dns, storage_of(&state), false)?;
        }
        if state.owned.nft_table && has_rules {
            self.reload_rules()?;
        } else {
            self.remove_rules();
        }
        self.save(&mut state)?;
        if in_grace && state.portal_grace_until.is_some() && self.start_watcher().is_err() {
            self.end_grace("watcher-start-failed")?;
        }
        Ok(())
    }

    fn start_again(&self, state: &State) -> Result<()> {
        for unit in &state.aux_units {
            self.start_unit("start", unit)?;
        }
        let Some(unit) = &state.worker_unit else {
            return Ok(());
        };
        self.start_unit("start", unit)?;
        match state.local_port {
            _ if matches!(state.tun_iface.as_str(), "tun0" | "tun66") => {
                self.wait_for_link(&state.tun_iface, unit)
            }
            Some(port) => self.wait_for_port(port, unit, Duration::from_secs(6)),
            None => Ok(()),
        }
    }

    fn route_again(&self, state: &mut State, old: &Routing) -> Result<()> {
        if old.route_tables_v4.is_empty() {
            state.pinned_routes = state.owned.routing.pinned_routes.clone();
            return Ok(());
        }
        let wanted = if is_device_tunnel(&state.switches.scope) {
            let share = self.share().filter(|_| state.scene() == "travel-router");
            Wanted::device(state, share.as_ref(), usb_host_of(old).as_deref())
        } else {
            Wanted::tap()
        };
        self.set_routes(&wanted, &mut state.owned.routing)?;
        state.pinned_routes = state.owned.routing.pinned_routes.clone();
        Ok(())
    }
}

/// Early state files can miss the switch.
pub fn storage_of(state: &State) -> &str {
    if state.switches.storage == EPHEMERAL {
        EPHEMERAL
    } else {
        super::store::PERSISTENT
    }
}
