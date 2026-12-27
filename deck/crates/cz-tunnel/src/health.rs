//! Finds a tunnel that does not work any more, and closes the device then.

use std::time::Duration;

use super::device::{Device, PROGRAM};
use super::error::Result;
use super::faults;
use super::hooks::{LOST, LOW};
use super::network::{is_denied, Table, WG};
use super::nft::chain;
use super::process::Program;
use super::session::HOLD;
use super::state::State;
use super::switches::is_device_tunnel;

/// `sudo` can ask nobody here, but it can be slow.
const SUDO_LIMIT: Duration = Duration::from_secs(5);

impl State {
    pub fn is_up(&self) -> bool {
        self.active && !matches!(self.status.as_str(), "off" | HOLD)
    }
}

impl Device {
    pub fn failure_of(&self, state: &State) -> Option<String> {
        let is_waiting = state.status == "wait-lan";
        let switches = &state.switches;
        // `redsocks` listens on the address of `lan0`, which is not there yet.
        let is_later = is_waiting && state.scene() == "iot-tap" && switches.engine == "redsocks";
        let worker = state.worker_unit.as_ref().filter(|_| !is_later);
        if let Some(unit) = worker.filter(|unit| !self.is_active(unit)) {
            return Some(format!("worker unit {unit} is not active"));
        }
        let mut helpers = state.aux_units.iter().filter(|_| !is_waiting);
        if let Some(unit) = helpers.find(|unit| !self.is_active(unit)) {
            return Some(format!("auxiliary unit {unit} is not active"));
        }
        self.link_failure(state)
            .or_else(|| self.rules_failure(state))
    }

    fn link_failure(&self, state: &State) -> Option<String> {
        let (scope, engine) = (
            state.switches.scope.as_str(),
            state.switches.engine.as_str(),
        );
        let has_link = is_device_tunnel(scope) || scope == "reverse-pivot";
        let link = match state.tun_iface.as_str() {
            "" if engine == "wg" && has_link => "wg0",
            "" => return None,
            link => link,
        };
        if self.fake_net {
            let is_missing = faults::is_missing_link(self, link);
            return is_missing.then(|| format!("tunnel interface {link} disappeared"));
        }
        if !self.has_link(link) {
            return Some(format!("tunnel interface {link} is missing"));
        }
        if link != "wg0" {
            return None;
        }
        let key = self.ask(&[WG, "show", "wg0", "public-key"])?;
        let has_key = key.ok() && !key.text().trim().is_empty();
        // Only root can see the key.
        let is_unknown = !key.ok() && is_denied(&key.why());
        (!has_key && !is_unknown).then(|| "wg0 has no active WireGuard key".into())
    }

    fn rules_failure(&self, state: &State) -> Option<String> {
        let switches = &state.switches;
        let is_stealth = switches.stealth_couple == "on";
        if !state.owned.nft_table || !(switches.is_strict() || is_stealth) {
            return None;
        }
        let table = match self.table() {
            Table::Loaded(table) => table,
            Table::Denied => return None,
            Table::Missing => return Some("nftables table inet cz_tunnel is missing".into()),
        };
        let is_strict = switches.is_strict() && is_device_tunnel(&switches.scope);
        let mut wanted = [(is_stealth, "input_guard"), (is_strict, "output_guard")].into_iter();
        let (_, name) =
            wanted.find(|(is_used, name)| *is_used && chain(&table, name).is_empty())?;
        Some(format!("nftables {name} chain is missing"))
    }

    /// The state for `status` and `verify`, after everything that is late: the end of a grace
    /// time, a hold for a dead tunnel, and the DNS file of a session that a power cut ended.
    pub fn current(&self) -> Result<State> {
        let mut state = self.state();
        let has_dns_left = match self.is_root() {
            true => self.needs_dns_recovery(&state),
            false => self.has_lost_dns(&state),
        };
        let is_dead = |state: &State| {
            let is_strict = state.is_up() && state.switches.is_strict();
            is_strict.then(|| self.failure_of(state)).flatten()
        };
        let is_late = has_dns_left || (state.active && state.is_grace_over());
        if !is_late && is_dead(&state).is_none() {
            return Ok(state);
        }
        if self.is_root() {
            return self.locked(|| {
                let mut state = self.state();
                self.recover_dns(&state);
                if state.active && state.is_grace_over() {
                    state = self.end_grace("timer-expired")?;
                }
                match is_dead(&state) {
                    Some(why) => self.hold_after_failure(state, &why),
                    None => Ok(state),
                }
            });
        }
        if self.ask_root_to_reconcile() {
            state = self.state();
        }
        // It is not closed until root did it, so do not say so.
        if let Some(why) = is_dead(&state) {
            state.active = false;
            state.status = "degraded".into();
            state.badge = "ERR".into();
            state.badge_tone = "crit".into();
            state.detail = format!(
                "Tunnel worker failed ({why}); kill-switch hold not yet established \
                 (run sudo cz-tunnel status)"
            );
            state.failure_reason = Some(why);
        }
        Ok(state)
    }

    fn ask_root_to_reconcile(&self) -> bool {
        if self.is_on("CZ_TUNNEL_NO_SUDO_RECONCILE") {
            return false;
        }
        if self.sandbox {
            return faults::reconcile_as_root(self);
        }
        let done = self.run(&Program {
            argv: &["/usr/bin/sudo", "-n", PROGRAM, "_reconcile"],
            limit: Some(SUDO_LIMIT),
            ..Program::default()
        });
        done.is_ok_and(|done| done.ok())
    }

    /// The timer in the panel and the network hooks call this.
    pub fn reconcile(&self) -> Result<()> {
        let mut state = self.state();
        if !state.active {
            self.recover_dns(&state);
            return Ok(());
        }
        if state.is_grace_over() {
            state = self.end_grace("timer-expired")?;
            if !state.active {
                return Ok(());
            }
        }
        if self.mark(LOW, self.is_battery_low()) {
            self.event("low_batt", &state);
        }
        // `systemd` waits before it starts a program again. That is not a dead tunnel yet.
        let unit = state.worker_unit.as_ref().filter(|_| !self.sandbox);
        if unit.is_some_and(|unit| self.property(unit, "SubState") == "auto-restart") {
            return Ok(());
        }
        match self.failure_of(&state) {
            Some(why) if state.switches.is_strict() => {
                self.hold_after_failure(state, &why)?;
            }
            failure => {
                if self.mark(LOST, failure.is_some()) {
                    self.event("reconnect_fail", &state);
                }
            }
        }
        Ok(())
    }
}
