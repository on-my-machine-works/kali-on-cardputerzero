//! The USB port has one cable: the computer that has a proxy, or the network adapter `lan0`.
//! `on_usb_flip` says what happens to a session when the other one comes.

use super::device::Device;
use super::error::Result;
use super::network::{LAN, TAP_NET, WG};
use super::nft::Rules;
use super::state::State;
use super::units::WATCHER;

impl Device {
    /// `cz-tunnel _usb-event ACTION DEVICE`, from a `udev` rule.
    pub fn usb_event(&self, action: &str, link: &str) -> Result<()> {
        let state = self.state();
        if !state.active {
            self.recover_dns(&state);
            return Ok(());
        }
        let is = |kind: &str, actions: [&str; 2]| {
            let link = link.to_lowercase();
            link.starts_with(kind) && actions.contains(&action.to_lowercase().as_str())
        };
        let has_usb = self.has_usb_host();
        let has_lan = self.has_link(LAN);
        let is_waiting = state.status == "wait-lan";
        match state.switches.on_usb_flip.as_str() {
            "auto-teardown" => {
                let is_lost = is("usb", ["remove", "down"])
                    || (!has_usb && (is("lan", ["add", "add"]) || state.interface == "usb0"));
                if is_lost {
                    self.event("down", &state);
                    self.end(state, false, "usb-flip-auto-teardown")?;
                }
            }
            "pause-wait" if is_waiting => {
                if has_lan || is("lan", ["add", "up"]) {
                    self.resume(state)?;
                }
            }
            "pause-wait" => {
                if is("lan", ["remove", "down"]) || (!has_lan && has_usb) {
                    self.pause(state)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn pause(&self, mut state: State) -> Result<()> {
        if state.scene() == "iot-tap" {
            state.aux_units.iter().for_each(|unit| self.stop_unit(unit));
        }
        state.set_status("wait-lan");
        state.detail = format!("Paused waiting for {LAN} ({})", state.scene());
        self.save_anyway(&mut state)?;
        self.changed();
        self.event("down", &state);
        Ok(())
    }

    fn resume(&self, mut state: State) -> Result<()> {
        self.changed();
        if state.scene() == "iot-tap" {
            if let Err(e) = self.resume_tap(&mut state) {
                // `lan0` is ours already, and the end of the session has to give it back.
                state.set_status("wait-lan");
                let _ = self.save_anyway(&mut state);
                return Err(e);
            }
            self.event("up", &state);
            return Ok(());
        }
        if state.scene() == "dropbox" {
            let conf = self.worker_file("wg0.conf");
            match (state.switches.engine.as_str(), &state.worker_unit) {
                // The name of the server has an address now.
                ("wg", _) if conf.is_file() => {
                    self.try_net(&[WG, "setconf", "wg0", &conf.display().to_string()]);
                }
                // It tells the server about the new network at its start.
                ("tailscale", Some(unit)) => {
                    let _ = self.start_unit("restart", unit);
                }
                _ => {}
            }
        }
        if state.is_grace_over() {
            state = self.end_grace("timer-expired")?;
        } else if state.has_grace() {
            if self.resume_grace(&mut state).is_err() {
                state = self.end_grace("usb-resume-portal-failed")?;
            }
        } else {
            state.set_status("up");
            state.detail = format!("Resumed {} on {LAN}", state.scene());
            self.save_anyway(&mut state)?;
        }
        if state.is_up() && state.status != "wait-lan" {
            self.event("up", &state);
        }
        Ok(())
    }

    fn resume_grace(&self, state: &mut State) -> Result<()> {
        state.set_status("portal-grace");
        state.detail = format!("Resumed {} on {LAN} (portal-grace active)", state.scene());
        self.save(state)?;
        if !self.is_active(WATCHER) {
            self.start_watcher()?;
        }
        self.load_rules(&Rules::of(state, self.share_of(state).as_ref()))
    }

    fn resume_tap(&self, state: &mut State) -> Result<()> {
        self.connect_tap(state)?;
        if let Some(unit) = state
            .worker_unit
            .clone()
            .filter(|_| state.switches.engine == "redsocks")
        {
            let _ = self.start_unit("start", &unit);
        }
        let _ = self.start_tap_servers(state);
        state.set_status("up");
        state.detail = format!("Resumed iot-tap on {LAN} ({TAP_NET})");
        self.load_rules_anyway(&Rules::of(state, None))?;
        state.owned.nft_table = true;
        self.save_anyway(state)
    }
}
