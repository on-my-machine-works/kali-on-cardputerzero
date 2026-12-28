//! `cz-share`: shares one network link over another, as a Wi-Fi hotspot or on the Ethernet port.
//!
//! Sharing is never saved. The NetworkManager profile lives in memory and the state in
//! `/run/cz-share`, so the device always starts with sharing off. Only the choice of a tunneled
//! uplink is kept, so that sharing does not go around the tunnel after a restart.

mod clients;
mod dhcp;
mod firewall;
mod settings;
mod tunnel;

use std::env;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::thread::sleep;
use std::time::Duration;

use cz_os::run::{as_root, checked, command, output, quiet};
use cz_os::{files, firewall::is_port, out, panel, users};

use settings::{is_psk, is_ssid, is_uplink, Files, DIRECT};
use tunnel::Tunnel;

/// `sudo` has rules for this path.
const PROGRAM: &str = "/usr/bin/cz-share";
const USAGE: &str = "Usage: cz-share {hotspot|lan|off|status|uplink|set-uplink direct|PROFILE|psk|\
                     set-ssid NAME|set-psk PASS|new-psk}";
const CONNECTION: &str = "cz-share";
const WATCH_UNIT: &str = "cz-share-watch.service";
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// Looks for another DHCP server once a minute.
const TICKS_TO_DHCP: u32 = 12;
const WRONG_ARGUMENT: u8 = 1;
const REFUSED: u8 = 2;

/// Why a command ends early. The exit code, and what to tell.
struct Stop(u8, String);

type Result<T = ()> = std::result::Result<T, Stop>;

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Stop {
        Stop(1, cz_os::plain(&e))
    }
}

fn wrong(why: &str) -> Stop {
    Stop(WRONG_ARGUMENT, why.into())
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    let words: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    let command = words.first().map_or("status", |word| word);
    let value = words.get(1).map_or("", |word| word);
    let share = Share::from_env();
    let is_root = users::euid() == 0;
    match command {
        "status" => {
            share.show();
            return ExitCode::SUCCESS;
        }
        "uplink" => {
            out::line(share.files.uplink());
            return ExitCode::SUCCESS;
        }
        "hotspot" | "lan" | "off" | "set-uplink" | "psk" | "set-ssid" | "set-psk" | "new-psk" => {
            if !is_root && !share.is_sandbox {
                return as_root(PROGRAM, &args);
            }
        }
        "_watch" | "_refresh" if is_root || share.is_sandbox => {}
        "_watch" | "_refresh" => return ExitCode::FAILURE,
        _ => {
            out::error(USAGE);
            return ExitCode::FAILURE;
        }
    }
    let done = match command {
        "hotspot" => share.start_hotspot(),
        "lan" => share.start_lan(),
        "off" => share.turn_off(),
        "set-uplink" => share.set_uplink(value),
        "_watch" => share.watch(),
        "_refresh" => share.refresh(),
        _ => share.name_and_password(command, value),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(Stop(code, why)) => {
            if !why.is_empty() {
                out::error(format!("cz-share: {why}"));
            }
            code.into()
        }
    }
}

struct Share {
    files: Files,
    tunnel_program: PathBuf,
    tunnel_state: PathBuf,
    sys_net: PathBuf,
    /// In the tests: no root, no firewall, no watcher.
    is_sandbox: bool,
    is_watcher: bool,
    /// `cz-tunnel` started this, and takes care of the tunnel itself.
    is_from_tunnel: bool,
}

impl Share {
    fn from_env() -> Share {
        let given = |key| env::var_os(key).filter(|value| !value.is_empty());
        let path = |key, default: &str| given(key).unwrap_or(default.into()).into();
        let is_set = |key| given(key).is_some_and(|value| value == "1");
        let tunnel_etc: PathBuf = path("CZ_TUNNEL_ETC_DIR", "/etc/cz-tunnel");
        let tunnel_run: PathBuf = path("CZ_TUNNEL_RUN_DIR", "/run/cz-tunnel");
        let tunnel_state = given("CZ_TUNNEL_STATE_FILE").map(PathBuf::from);
        Share {
            files: Files {
                settings: path("CZ_SHARE_CONF_FILE", "/etc/default/cz-share"),
                run_dir: path("CZ_SHARE_RUN_DIR", "/run/cz-share"),
                kept_uplink: tunnel_etc.join("share-uplink"),
            },
            tunnel_program: path("CZ_TUNNEL_BIN", "/usr/bin/cz-tunnel"),
            tunnel_state: tunnel_state.unwrap_or(tunnel_run.join("state.json")),
            sys_net: path("CZ_SHARE_SYS_NET", "/sys/class/net"),
            is_sandbox: is_set("CZ_SHARE_SANDBOX"),
            is_watcher: is_set("CZ_SHARE_WATCH"),
            is_from_tunnel: is_set("CZ_TUNNEL_CALLER"),
        }
    }

    fn notify(&self) {
        if !self.is_sandbox {
            panel::reload();
        }
    }

    fn tunnel(&self) -> Tunnel {
        tunnel::read(&self.tunnel_state)
    }

    fn is_tunneled(&self) -> bool {
        matches!(self.tunnel(), Tunnel::Router(_))
    }

    /// `None` when `cz-tunnel` is not there.
    fn tunnel_command(&self, args: &[&str]) -> Option<Command> {
        files::is_program(&self.tunnel_program).then(|| {
            let mut command = Command::new(&self.tunnel_program);
            command.args(args);
            command
        })
    }

    fn tunnel_up(&self, profile: &str) -> bool {
        let up = ["up", "--scene", "travel-router", "--profile", profile];
        self.tunnel_command(&up).is_some_and(|mut command| {
            let done = command.env("CZ_TUNNEL_AUTO_SHARE", "0").status();
            done.is_ok_and(|status| status.success())
        })
    }

    fn tunnel_down(&self) {
        quiet(&[&self.tunnel_program.to_string_lossy(), "down"]);
    }

    fn refresh_tunnel(&self) -> bool {
        self.tunnel_command(&["_refresh-share"])
            .is_some_and(|mut command| command.status().is_ok_and(|status| status.success()))
    }

    /// Before NetworkManager starts to share, so that nothing goes around the tunnel. `true`
    /// when this started it.
    fn start_tunnel_first(&self, port: &str) -> Result<bool> {
        let uplink = self.files.uplink();
        if uplink == DIRECT || self.is_from_tunnel {
            return Ok(false);
        }
        if !files::is_program(&self.tunnel_program) {
            let why =
                format!("cz-tunnel is missing; refusing direct sharing for uplink '{uplink}'");
            return self.refuse("tunnel-failed", port, why);
        }
        if !self.tunnel_up(&uplink) {
            let why = format!("tunneled uplink '{uplink}' failed to start; direct sharing refused");
            return self.refuse("tunnel-failed", port, why);
        }
        Ok(true)
    }

    fn refuse<T>(&self, reason: &str, port: &str, why: impl Into<String>) -> Result<T> {
        self.files.write_state("off", port, reason, "")?;
        self.notify();
        Err(Stop(REFUSED, why.into()))
    }

    /// `reason` is for the user, and empty when they asked for it.
    fn stop(&self, reason: &str, with_tunnel: bool) -> Result {
        let state = self.files.state();
        let port = state.get("IFACE");
        if !self.is_watcher && !self.is_sandbox {
            quiet(&["systemctl", "stop", WATCH_UNIT]);
        }
        quiet(&["nmcli", "connection", "delete", CONNECTION]);
        if !self.is_sandbox {
            firewall::close();
        }
        files::remove(&self.files.run_dir.join("clients"))?;
        self.files.write_state("off", port, reason, "")?;
        // Give the port back to its usual profile (the Wi-Fi network, or DHCP on Ethernet).
        if state.is_on() && is_port(port) {
            quiet(&["nmcli", "--wait", "0", "device", "connect", port]);
        }
        let has_tunnel = || match self.tunnel() {
            Tunnel::Router(_) => true,
            Tunnel::Held => self.files.uplink() != DIRECT,
            Tunnel::Other => false,
        };
        if with_tunnel && !self.is_from_tunnel && has_tunnel() {
            self.tunnel_down();
        }
        Ok(())
    }

    fn turn_off(&self) -> Result {
        self.stop("", true)?;
        self.notify();
        out::line("Sharing: OFF");
        Ok(())
    }

    fn start_hotspot(&self) -> Result {
        self.stop("", false)?;
        let files = &self.files;
        let port = &files.setting("SHARE_WIFI_IFACE", "wlan0");
        self.check_port(port, "Wi-Fi")?;
        let radio = output(&["nmcli", "radio", "wifi"]).unwrap_or_default();
        if radio.trim() != "enabled" {
            let why = "Wi-Fi is off (Airplane mode?). Turn it on first.";
            return self.refuse("wifi-off", port, why);
        }
        files.fill_settings()?;
        let ssid = &files.setting("SHARE_SSID", "");
        let psk = &files.setting("SHARE_PSK", "");
        for (key, is_good) in [("SHARE_SSID", is_ssid(ssid)), ("SHARE_PSK", is_psk(psk))] {
            if !is_good {
                let why = format!("bad {key} in {}", files.settings.display());
                return self.refuse("failed", port, why);
            }
        }
        let channel = &files.setting("SHARE_CHANNEL", "6");
        #[rustfmt::skip]
        let wifi = [
            "ssid", ssid, "802-11-wireless.mode", "ap", "802-11-wireless.band", "bg",
            "802-11-wireless.channel", channel, "wifi-sec.key-mgmt", "wpa-psk",
            "wifi-sec.psk", psk, "wifi-sec.proto", "rsn", "wifi-sec.pairwise", "ccmp",
            "wifi-sec.group", "ccmp", "wifi-sec.pmf", "disable",
        ];
        self.start("hotspot", port, ssid, &wifi)
    }

    fn start_lan(&self) -> Result {
        self.stop("", false)?;
        let port = &self.files.setting("SHARE_LAN_IFACE", "lan0");
        self.check_port(port, "Ethernet")?;
        if !self.has_cable(port) {
            let why = format!("no cable on {port}. Plug in the device to share with first.");
            return self.refuse("no-cable", port, why);
        }
        // A lease on the port, or an answer to a DISCOVER, means a network with its own DHCP
        // server: a second one there hands out wrong addresses to everyone on it.
        let lease = output(&["nmcli", "-g", "DHCP4.OPTION", "device", "show", port]);
        let mut servers = lease_servers(&lease.unwrap_or_default());
        if servers.is_empty() && !self.is_sandbox {
            servers = self.dhcp_servers(port, false);
        }
        if !servers.is_empty() {
            let why = format!(
                "{port} is on a network with a DHCP server ({servers}). Sharing there would disturb it."
            );
            return self.refuse("dhcp-found", port, why);
        }
        self.start("lan", port, "", &[])
    }

    fn check_port(&self, port: &str, kind: &str) -> Result {
        if !is_port(port) {
            return self.refuse("no-iface", port, format!("bad {kind} port name: {port}"));
        }
        if !self.sys_net.join(port).exists() {
            return self.refuse("no-iface", port, format!("no {kind} port {port}"));
        }
        Ok(())
    }

    fn start(&self, mode: &str, port: &str, ssid: &str, wifi: &[&str]) -> Result {
        let files = &self.files;
        files.write_state(&format!("starting-{mode}"), port, "", ssid)?;
        let has_started_tunnel = self.start_tunnel_first(port)?;
        let give_up = |why: String| {
            if !self.is_sandbox {
                firewall::close();
            }
            if has_started_tunnel {
                self.tunnel_down();
            }
            self.refuse("failed", port, why)
        };
        let allows_ssh = files.setting("SHARE_ALLOW_SSH", "") == "yes";
        if !self.is_sandbox && !firewall::open(port, allows_ssh) {
            return give_up("the firewall rules could not be loaded".into());
        }
        let address = &files.address();
        let kind = if mode == "lan" { "ethernet" } else { "wifi" };
        let mut add = vec!["nmcli", "connection", "add", "save", "no", "type", kind];
        add.extend(["ifname", port, "con-name", CONNECTION, "autoconnect", "no"]);
        add.extend(wifi);
        add.extend(["ipv4.method", "shared", "ipv4.addresses", address]);
        add.extend(["ipv6.method", "disabled"]);
        let up = ["nmcli", "--wait", "30", "connection", "up", CONNECTION];
        if !checked(&add) || !checked(&up) {
            quiet(&["nmcli", "connection", "delete", CONNECTION]);
            return give_up(if mode == "lan" {
                quiet(&["nmcli", "device", "connect", port]);
                format!("NetworkManager could not share on {port}")
            } else {
                "NetworkManager could not start the hotspot".into()
            });
        }
        if let Err((reason, why)) = self.finish_start(mode, port, ssid) {
            self.stop(reason, true)?;
            self.notify();
            return Err(Stop(REFUSED, why));
        }
        self.notify();

        let upstream = upstream(port);
        let (what, missing) = if mode == "lan" {
            ("LAN".into(), "connect Wi-Fi, USB-C or a modem")
        } else {
            (
                format!("HOTSPOT \"{ssid}\""),
                "plug in Ethernet, USB-C or a modem",
            )
        };
        let shown = upstream.as_deref().unwrap_or_default();
        out::line(format!(
            "Sharing: {what} on {port} ({address}), upstream: {shown}"
        ));
        if upstream.is_none() {
            out::error(format!("No upstream yet: {missing}."));
        }
        Ok(())
    }

    /// What must work after NetworkManager started to share. With an error, sharing stops, for
    /// this reason.
    fn finish_start(
        &self,
        mode: &str,
        port: &str,
        ssid: &str,
    ) -> std::result::Result<(), (&'static str, String)> {
        let on_write = |e| ("failed", format!("{}; sharing stopped", cz_os::plain(&e)));
        let files = &self.files;
        files.write_state(mode, port, "", ssid).map_err(on_write)?;
        let clients = clients::list(mode, port);
        files.publish("clients", &clients).map_err(on_write)?;
        if !self.is_from_tunnel {
            self.bind_tunnel(port)
                .map_err(|why| ("tunnel-failed", why))?;
        }
        if !self.is_sandbox && !start_watcher() {
            return Err((
                "failed",
                "the watcher did not start; sharing stopped".into(),
            ));
        }
        Ok(())
    }

    /// The rules of the tunnel must hold for the new shared port.
    fn bind_tunnel(&self, port: &str) -> std::result::Result<(), String> {
        let uplink = self.files.uplink();
        if uplink != DIRECT {
            let is_bound = self.refresh_tunnel() && self.is_tunneled();
            let why = || format!("tunneled uplink '{uplink}' is not active; sharing stopped");
            return is_bound.then_some(()).ok_or_else(why);
        }
        let has_program = files::is_program(&self.tunnel_program);
        let is_bound = !has_program || !self.is_tunneled() || self.refresh_tunnel();
        let why = || format!("failed to bind active travel-router rules to {port}");
        is_bound.then_some(()).ok_or_else(why)
    }

    fn has_cable(&self, port: &str) -> bool {
        files::text(self.sys_net.join(port).join("carrier")).trim() == "1"
    }

    /// The DHCP servers on the port, with spaces between them.
    fn dhcp_servers(&self, port: &str, is_sharing: bool) -> String {
        let address = self.files.address();
        let own = address.split('/').next().and_then(|own| own.parse().ok());
        let found = dhcp::servers(&self.sys_net, port, own.filter(|_| is_sharing));
        let found: Vec<_> = found.iter().map(ToString::to_string).collect();
        found.join(" ")
    }

    /// Runs in a unit of its own while sharing is on. Ends sharing that NetworkManager dropped or
    /// that was unplugged, keeps the list of clients fresh, and looks for another DHCP server on
    /// the Ethernet port.
    fn watch(&self) -> Result {
        let every = if self.is_sandbox {
            WATCH_EVERY / 100
        } else {
            WATCH_EVERY
        };
        let mut tick = 0;
        loop {
            sleep(every);
            let state = self.files.state();
            if !state.is_on() {
                return Ok(());
            }
            let (mode, port) = (state.get("MODE"), state.get("IFACE"));
            let is_lan = mode == "lan";
            tick += 1;
            let uplink = self.files.uplink();
            let (reason, with_tunnel) = if !is_active() {
                let is_unplugged = is_lan && !self.has_cable(port);
                (if is_unplugged { "unplugged" } else { "stopped" }, true)
            } else if uplink != DIRECT && self.tunnel() == Tunnel::Other {
                out::line(format!(
                    "tunneled uplink '{uplink}' stopped unexpectedly: stopping sharing"
                ));
                ("tunnel-failed", false)
            } else {
                self.files.publish("clients", &clients::list(mode, port))?;
                if !is_lan || tick % TICKS_TO_DHCP != 0 {
                    continue;
                }
                let servers = self.dhcp_servers(port, true);
                if servers.is_empty() {
                    continue;
                }
                out::line(format!(
                    "another DHCP server on {port} ({servers}): sharing stopped"
                ));
                ("dhcp-found", true)
            };
            self.stop(reason, with_tunnel)?;
            self.notify();
            return Ok(());
        }
    }

    /// After an update: an older release that shares now has other rules and another watcher.
    fn refresh(&self) -> Result {
        let state = self.files.state();
        let allows_ssh = self.files.setting("SHARE_ALLOW_SSH", "") == "yes";
        let port = state.get("IFACE");
        if !state.is_on() || !is_port(port) || firewall::open(port, allows_ssh) && start_watcher() {
            return Ok(());
        }
        self.stop("failed", true)?;
        self.notify();
        Err(Stop(REFUSED, "sharing stopped".into()))
    }

    fn name_and_password(&self, command: &str, value: &str) -> Result {
        let files = &self.files;
        match command {
            "psk" => {
                files.fill_settings()?;
                out::line(files.setting("SHARE_PSK", ""));
            }
            "set-ssid" if !is_ssid(value) => {
                return Err(wrong("the name must be 1-32 characters"));
            }
            "set-psk" if !is_psk(value) => {
                return Err(wrong("the password must be 8-63 characters"));
            }
            "set-ssid" => {
                files.save_setting("SHARE_SSID", value)?;
                out::line("Hotspot name set. It applies the next time the hotspot starts.");
            }
            "set-psk" => {
                files.save_setting("SHARE_PSK", value)?;
                out::line("Hotspot password set. It applies the next time the hotspot starts.");
            }
            _ => {
                let psk = settings::new_psk()?;
                files.save_setting("SHARE_PSK", &psk)?;
                out::line(format!("New hotspot password: {psk}"));
            }
        }
        Ok(())
    }

    fn choose_uplink(&self, name: &str) -> Result {
        self.files.save_uplink(name)?;
        if self.files.keep_uplink(name).is_err() {
            out::error("cz-share: could not save the uplink for the next start");
        }
        Ok(())
    }

    fn set_uplink(&self, name: &str) -> Result {
        if !is_uplink(name) {
            return Err(wrong("uplink must be 'direct' or a valid profile name"));
        }
        let files = &self.files;
        let before = files.uplink();
        self.choose_uplink(name)?;
        let state = files.state();
        let update_state = || {
            let [mode, port, ssid] = ["MODE", "IFACE", "SSID"].map(|key| state.get(key));
            files.write_state(mode, port, "", ssid)
        };
        if state.is_on() && name == DIRECT {
            if self.tunnel() != Tunnel::Other {
                if let Some(mut down) = self.tunnel_command(&["down"]) {
                    let done = down.env("CZ_SHARE_KEEP_ACTIVE", "1").status()?;
                    if !done.success() {
                        let code = done.code().and_then(|code| u8::try_from(code).ok());
                        return Err(Stop(code.unwrap_or(1), String::new()));
                    }
                }
            }
            update_state()?;
        } else if state.is_on() {
            if !self.tunnel_up(name) {
                if before != DIRECT && self.is_tunneled() {
                    self.choose_uplink(&before)?;
                    update_state()?;
                    self.notify();
                    let why = "failed to switch uplink to";
                    let why = format!("{why} '{name}'; kept active tunnel '{before}'");
                    return Err(Stop(REFUSED, why));
                }
                self.stop("tunnel-failed", true)?;
                self.notify();
                let why = format!(
                    "tunneled uplink '{name}' failed to start; stopped sharing instead of falling \
                     back to Direct"
                );
                return Err(Stop(REFUSED, why));
            }
            update_state()?;
        }
        self.notify();
        out::line(format!("Sharing uplink: {name}"));
        Ok(())
    }

    fn show(&self) {
        let state = self.files.state();
        let (port, reason) = (state.get("IFACE"), state.get("REASON"));
        let sharing = match state.get("MODE") {
            "hotspot" => "HOTSPOT (Ethernet -> Wi-Fi)".into(),
            "lan" => "LAN (Wi-Fi -> Ethernet)".into(),
            mode => match mode.strip_prefix("starting-") {
                Some(mode) => format!("STARTING {mode}"),
                None if reason.is_empty() => "OFF".into(),
                None => format!("OFF ({reason})"),
            },
        };
        out::line(format!("Sharing   : {sharing}"));
        let uplink = self.files.uplink();
        if matches!(state.get("MODE"), "" | "off") {
            if uplink != DIRECT {
                out::line(format!("Uplink    : Tunneled ({uplink})"));
            }
            return;
        }
        let upstream = upstream(port).unwrap_or("none".into());
        let link = match self.tunnel() {
            Tunnel::Router(text) => format!("{text} (via {upstream})"),
            Tunnel::Held => format!("Blocked [KILL] (via {upstream})"),
            Tunnel::Other if uplink != DIRECT => format!("Tunneled ({uplink}) [INACTIVE]"),
            Tunnel::Other => format!("Direct ({upstream})"),
        };
        let address = state.get("ADDR");
        out::line(format!(
            "Shared on : {port} ({address})\nUplink    : {link}\nUpstream  : {upstream}"
        ));
        let ssid = state.get("SSID");
        if !ssid.is_empty() {
            out::line(format!("Hotspot   : {ssid} (password: sudo cz-share psk)"));
        }
        let clients = files::text(self.files.run_dir.join("clients"));
        out::line(format!("Clients   : {}", clients.lines().count()));
        for client in clients.lines() {
            out::line(format!("            {client}"));
        }
    }
}

fn is_active() -> bool {
    let state = [
        "nmcli",
        "-g",
        "GENERAL.STATE",
        "connection",
        "show",
        CONNECTION,
    ];
    output(&state).is_some_and(|text| text.contains("activated"))
}

fn start_watcher() -> bool {
    quiet(&["systemctl", "stop", WATCH_UNIT]);
    quiet(&["systemctl", "reset-failed", WATCH_UNIT]);
    let unit = &format!("--unit={WATCH_UNIT}");
    let run = [
        "systemd-run",
        "--quiet",
        "--collect",
        unit,
        "--setenv=CZ_SHARE_WATCH=1",
    ];
    let mut run = command(&run);
    run.args([PROGRAM, "_watch"])
        .status()
        .is_ok_and(|status| status.success())
}

/// The first default route that does not leave through the shared port.
fn upstream(shared: &str) -> Option<String> {
    let routes = output(&["ip", "-4", "route", "show", "default"])?;
    other_port(&routes, shared).map(String::from)
}

fn other_port<'a>(routes: &'a str, shared: &str) -> Option<&'a str> {
    routes.lines().find_map(|route| {
        let mut words = route.split_whitespace();
        words.find(|word| *word == "dev")?;
        words.next().filter(|port| *port != shared)
    })
}

/// The DHCP servers in `nmcli -g DHCP4.OPTION`, with spaces between them.
fn lease_servers(options: &str) -> String {
    let server = |option: &str| {
        let (name, value) = option.split_once(" = ")?;
        name.contains("dhcp_server_identifier")
            .then(|| value.replace(' ', ""))
    };
    let servers: Vec<_> = options.split(['|', '\n']).filter_map(server).collect();
    servers.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upstream_is_the_first_route_of_another_port() {
        let routes = "default via 10.42.0.9 dev lan0 proto dhcp\ndefault nhid 1\n\
                      default via 192.0.2.1 dev wlan0 proto dhcp metric 600\ndefault dev ppp0\n";
        assert_eq!(other_port(routes, "lan0"), Some("wlan0"));
        assert_eq!(other_port(routes, "usb0"), Some("lan0"));
        assert_eq!(
            other_port("default via 192.0.2.1 dev wlan0\n", "wlan0"),
            None
        );
        assert_eq!(other_port("", "lan0"), None);
    }

    #[test]
    fn the_servers_in_the_leases_of_a_port() {
        let options = "dhcp_lease_time = 86400 | dhcp_server_identifier = 192.0.2.1 | \
                       expiry = 1\nip_address = 192.0.2.7\n";
        assert_eq!(lease_servers(options), "192.0.2.1");
        assert_eq!(lease_servers("ip_address = 192.0.2.7\n"), "");
        assert_eq!(lease_servers(""), "");
    }
}
