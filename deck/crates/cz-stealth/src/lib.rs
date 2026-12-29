//! `cz-stealth`: the Stealth and Passive modes, and the guard of the USB proxy.

mod firewall;
mod tempaddr;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use cz_os::{conf, files, out, panel, run as programs, users};
use programs::{quiet, quiet_for};

/// `sudo` has rules for this path.
const PROGRAM: &str = "/usr/bin/cz-stealth";
const TUNNEL: &str = "/usr/bin/cz-tunnel";
const DNS_BACKUP: &str = "/var/lib/cz-tunnel/resolv.conf.meta.json";
const HEADER: &str =
    "# CardputerZero network posture, set with: sudo cz-stealth off | stealth | passive";
const NM_POLICY: &str = "\
[connection-stealth]
wifi.cloned-mac-address=random
ethernet.cloned-mac-address=random
ipv6.ip6-privacy=2
connection.mdns=0
connection.llmnr=0
";
/// What v0.13 put in `/etc`. Now it is in `/usr/lib`, and a copy in `/etc` would hide that one.
const V013_NM_PRIVACY: &[u8] = b"\
[device]
wifi.scan-rand-mac-address=yes

[connection]
ipv4.dhcp-send-hostname=0
ipv6.dhcp-send-hostname=0
";
const NO_PING: &str = "net.ipv4.icmp_echo_ignore_all";
const STOP_LIMIT: Duration = Duration::from_secs(10);
const TIME_SERVICE: &str = "systemd-timesyncd.service";
const MESH_SERVICE: &str = "meshtasticd.service";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Stealth,
    Passive,
}

impl Mode {
    /// `STEALTH_MODE=on` with `PASSIVE_MODE=on` is Passive: a release without Passive reads that
    /// as Stealth, which locks the radios there too.
    fn parse(text: &str) -> Mode {
        let get = |key| conf::get(text, key).unwrap_or_default();
        match get("STEALTH_MODE") {
            "passive" => Mode::Passive,
            "on" | "stealth" if get("PASSIVE_MODE") == "on" => Mode::Passive,
            "on" | "stealth" => Mode::Stealth,
            _ => Mode::Off,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Mode::Off => "OFF",
            Mode::Stealth => "STEALTH",
            Mode::Passive => "PASSIVE",
        }
    }
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    // A folder that stands in for / in the tests. `sudo` does not pass it on.
    let root = std::env::var_os("CZ_STEALTH_ROOT").filter(|root| !root.is_empty());
    let device = Device {
        is_real: root.as_ref().is_none_or(|root| root == "/"),
        root: root.unwrap_or("/".into()).into(),
    };
    let command = args
        .first()
        .map_or("status".into(), |arg| arg.to_string_lossy());
    let is_change = matches!(
        &*command,
        "on" | "enable" | "stealth" | "passive" | "off" | "disable" | "toggle" | "apply"
    );
    if is_change && device.is_real && users::euid() != 0 {
        return programs::as_root(PROGRAM, &args);
    }
    let saved = device.saved_mode();
    let mode = match &*command {
        "on" | "enable" | "stealth" => Mode::Stealth,
        "passive" => Mode::Passive,
        "off" | "disable" => Mode::Off,
        "toggle" if saved == Mode::Off => Mode::Stealth,
        "toggle" => Mode::Off,
        "apply" => {
            // A power cut while a tunnel was up leaves its DNS settings behind.
            if device.is_real && Path::new(DNS_BACKUP).is_file() {
                quiet(&[TUNNEL, "_reconcile"]);
            }
            saved
        }
        "status" => {
            device.show(saved);
            return ExitCode::SUCCESS;
        }
        _ => {
            out::error("Usage: cz-stealth {off|stealth|passive|toggle|apply|status}");
            return ExitCode::FAILURE;
        }
    };
    let done = device.enter(mode);
    if saved == Mode::Passive && mode != Mode::Passive {
        resume_internet_time();
    }
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            out::error("cz-stealth: the firewall rules could not be loaded");
            ExitCode::FAILURE
        }
        Err(e) => {
            out::error(format!("cz-stealth: {}", cz_os::plain(&e)));
            ExitCode::FAILURE
        }
    }
}

struct Device {
    root: PathBuf,
    is_real: bool,
}

impl Device {
    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn saved_mode(&self) -> Mode {
        Mode::parse(&files::text(self.path("etc/default/cz-stealth")))
    }

    fn policy(&self) -> PathBuf {
        self.path("etc/NetworkManager/conf.d/90-cz-stealth.conf")
    }

    /// `false` when the firewall failed. All the other steps are done then too.
    fn enter(&self, mode: Mode) -> std::io::Result<bool> {
        let old_privacy = self.path("etc/NetworkManager/conf.d/25-cz-privacy.conf");
        if !old_privacy.is_symlink() && fs::read(&old_privacy).is_ok_and(|t| t == V013_NM_PRIVACY) {
            files::remove(&old_privacy)?;
        }
        let on_off = |on| if on { "on" } else { "off" };
        let settings = [
            ("STEALTH_MODE", on_off(mode != Mode::Off)),
            ("PASSIVE_MODE", on_off(mode == Mode::Passive)),
        ];
        conf::save(
            &self.path("etc/default/cz-stealth"),
            HEADER,
            &settings,
            None,
        )?;

        let policy = self.policy();
        let tempaddr = if mode == Mode::Off {
            files::remove(&policy)?;
            tempaddr::configured(&self.root)
        } else {
            files::make_dir(&self.path("etc/NetworkManager/conf.d"), 0o755)?;
            files::rewrite(&policy, NM_POLICY.as_bytes(), 0o644)?;
            ["2".into(), "2".into()]
        };
        sysctl("net.ipv6.conf.all.use_tempaddr", &tempaddr[0]);
        sysctl("net.ipv6.conf.default.use_tempaddr", &tempaddr[1]);
        let is_guarded = firewall::apply(mode, &files::text(self.path("run/cz-share/state")));
        // The rules let a ping over USB in. This setting has no ports, so it is only for when
        // they did not load.
        let no_ping = mode != Mode::Off && !is_guarded;
        sysctl(NO_PING, if no_ping { "1" } else { "0" });
        let mut mesh_stopped = true;
        if mode == Mode::Passive {
            // The Meshtastic node transmits on its own. Leaving Passive does not start it again.
            // At boot this also cancels a start that still waits.
            mesh_stopped = stop_mesh();
            // Its drop-in, 50-cz-passive.conf, keeps it from starting again in Passive.
            quiet_for(&["systemctl", "stop", TIME_SERVICE], STOP_LIMIT);
        }
        quiet(&["nmcli", "general", "reload"]);
        if self.is_real {
            panel::reload();
        }
        if !is_guarded {
            if !mesh_stopped {
                out::error("cz-stealth: meshtasticd.service did not stop");
            }
            return Ok(false);
        }
        if !mesh_stopped {
            return Err(std::io::Error::other("meshtasticd.service did not stop"));
        }
        out::line(match mode {
            Mode::Off => "Mode: OFF (normal LAN/Wi-Fi inbound access restored; USB-C usb0 always allowed)",
            Mode::Stealth => "Mode: STEALTH (inbound Wi-Fi/Ethernet and ping dropped, USB-C usb0 open, random association MAC armed)",
            Mode::Passive => "Mode: PASSIVE (Stealth, and the apps do not transmit or probe)",
        });
        Ok(true)
    }

    fn show(&self, mode: Mode) {
        // Reading the rules needs root. Without it, say so rather than "inactive".
        let is_root = users::euid() == 0;
        let unknown = "unknown (run: sudo cz-stealth status)";
        let (firewall, mut ping) = if !is_root && !quiet(&["sudo", "-n", "true"]) {
            (unknown, unknown)
        } else if firewall::is_active(is_root) {
            (
                "active (DROP unsolicited on Wi-Fi, Ethernet and modem)",
                "ON (replies on USB-C and shared ports only)",
            )
        } else {
            ("inactive", "OFF (replies)")
        };
        let no_ping = Path::new("/proc/sys").join(NO_PING.replace('.', "/"));
        if files::first_line(&no_ping).as_deref() == Some("1") {
            ping = "ON (silent)";
        }
        let pick = |on, yes, no| if on { yes } else { no };
        let lock = pick(
            mode == Mode::Passive,
            "ON (apps do not transmit or probe)",
            "OFF",
        );
        let has_policy = self.policy().is_file();
        let mac = pick(
            has_policy,
            "random per connection",
            "default (scan probes randomized)",
        );
        let mode = mode.name();
        out::line(format!(
            "\
Mode              : {mode}
Transmit Lock     : {lock}
Inbound Firewall  : {firewall}
ICMP Ping Silence : {ping}
Assoc MAC Mode    : {mac}
DHCP Hostname     : suppressed (never broadcasts hostname)"
        ));
    }
}

fn sysctl(key: &str, value: &str) {
    quiet(&["sysctl", "-qw", &format!("{key}={value}")]);
}

fn stop_mesh() -> bool {
    let stopped = quiet_for(&["systemctl", "stop", MESH_SERVICE], STOP_LIMIT);
    let state = programs::output(&["systemctl", "is-active", MESH_SERVICE]);
    match state.as_deref().map(str::trim) {
        Some("inactive" | "failed") => true,
        Some("") => stopped,
        _ => false,
    }
}

fn resume_internet_time() {
    if quiet(&["systemctl", "is-enabled", "--quiet", TIME_SERVICE]) {
        quiet(&["systemctl", "start", "--no-block", TIME_SERVICE]);
    }
}
