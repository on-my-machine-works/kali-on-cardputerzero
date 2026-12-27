//! Commands that change the network: `ip`, `wg`, `nft`, `sysctl` and `nmcli`.

use std::fs::OpenOptions;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use cz_os::signals;

use super::device::Device;
use super::error::{failed, Result};
use super::faults;
use super::files::{first_line, make_dir, remove};
use super::json::{compact, map};
use super::nft::{Rules, TABLE};
use super::process::{Program, ENGLISH};
use super::share::Share;

pub const IP: &str = "/usr/sbin/ip";
pub const WG: &str = "/usr/bin/wg";
const NFT: &str = "/usr/sbin/nft";
const SYSCTL: &str = "/usr/sbin/sysctl";
const NMCLI: &str = "/usr/bin/nmcli";

pub const LAN: &str = "lan0";
/// The address of this device for the device under test.
pub const TAP_NET: &str = "10.66.0.1/24";

/// What the kernel says about our firewall table.
pub enum Table {
    Loaded(String),
    Missing,
    /// Only root can see it.
    Denied,
}

impl Device {
    /// A stop signal counts before a command, and never in the middle of one.
    pub fn net(&self, argv: &[&str]) -> Result<()> {
        signals::check()?;
        self.change(argv, None)
    }

    /// For cleaning up, and for commands that can fail. `true` when it worked.
    pub fn try_net(&self, argv: &[&str]) -> bool {
        self.change(argv, None).is_ok()
    }

    fn change(&self, argv: &[&str], input: Option<&str>) -> Result<()> {
        let shown = argv.join(" ");
        if self.fake_net {
            let _ = make_dir(&self.run_dir, 0o755);
            if faults::refuses(self, &shown) {
                return failed(format!("Command failed ({shown}): simulated failure"));
            }
            faults::before(self, argv)?;
            self.record(argv);
            faults::after(self, argv, input);
            return Ok(());
        }
        let done = signals::uninterrupted(|| {
            self.run(&Program {
                argv,
                input,
                env: &ENGLISH,
                ..Program::default()
            })
        });
        match done {
            Ok(done) if done.ok() => Ok(()),
            Ok(done) => failed(format!("Command failed ({shown}): {}", done.why())),
            Err(e) => failed(format!("Command failed ({shown}): {e}")),
        }
    }

    fn record(&self, argv: &[&str]) {
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let line = map! { "argv" => argv.to_vec(), "ts" => time.map_or(0.0, |t| t.as_secs_f64()) };
        let mut open = OpenOptions::new();
        let log = open
            .append(true)
            .create(true)
            .open(self.run_file(".net_ops.jsonl"));
        let _ = log.and_then(|mut log| log.write_all(format!("{}\n", compact(&line)).as_bytes()));
    }

    pub fn load_rules(&self, rules: &Rules) -> Result<()> {
        let path = self.run_file("nftables.conf");
        self.write(&path, &rules.render(), 0o600)?;
        self.net(&[NFT, "-f", &path.display().to_string()])
    }

    /// Loads rules that close the device, also when `/run` is full.
    pub fn load_rules_anyway(&self, rules: &Rules) -> Result<()> {
        let path = self.run_file("nftables.conf");
        let text = rules.render();
        if self.write_anyway(&path, &text, 0o600).is_ok() {
            return self.net(&[NFT, "-f", &path.display().to_string()]);
        }
        // The old file is not true any more.
        let _ = remove(&path);
        signals::check()?;
        self.change(&[NFT, "-f", "-"], Some(&text))?;
        let _ = self.write_anyway(&path, &text, 0o600);
        Ok(())
    }

    pub fn reload_rules(&self) -> Result<()> {
        self.net(&[
            NFT,
            "-f",
            &self.run_file("nftables.conf").display().to_string(),
        ])
    }

    pub fn remove_rules(&self) {
        self.try_net(&[NFT, "delete", "table", "inet", TABLE]);
        let _ = remove(&self.run_file("nftables.conf"));
    }

    pub fn table(&self) -> Table {
        if self.fake_net {
            if faults::is_denied(self, "nft") {
                return Table::Denied;
            }
            let file = std::fs::read_to_string(self.run_file("nftables.conf")).ok();
            return file
                .or_else(|| faults::table(self))
                .map_or(Table::Missing, Table::Loaded);
        }
        match self.ask(&[NFT, "list", "table", "inet", TABLE]) {
            Some(done) if done.ok() => Table::Loaded(done.text()),
            Some(done) if is_denied(&done.why()) => Table::Denied,
            _ => Table::Missing,
        }
    }

    pub fn delete_link(&self, name: &str) {
        self.try_net(&[IP, "link", "del", "dev", name]);
    }

    pub fn add_address(&self, address: &str, link: &str) -> Result<()> {
        let family = if address.contains(':') { "-6" } else { "-4" };
        self.net(&[IP, family, "addr", "add", address, "dev", link])
    }

    /// Takes `lan0` away from NetworkManager for the device under test.
    pub fn take_lan(&self) -> Result<()> {
        self.try_net(&[NMCLI, "device", "set", LAN, "managed", "no"]);
        self.net(&[IP, "link", "set", LAN, "up"])?;
        self.try_net(&[IP, "addr", "flush", "dev", LAN]);
        self.add_address(TAP_NET, LAN)
    }

    pub fn give_lan_back(&self) {
        self.try_net(&[IP, "addr", "flush", "dev", LAN]);
        self.try_net(&[NMCLI, "device", "set", LAN, "managed", "yes"]);
        self.try_net(&[NMCLI, "--wait", "0", "device", "connect", LAN]);
    }

    /// Turns forwarding on, and gives the value from before.
    pub fn forward(&self) -> Option<String> {
        let own = self.given("CZ_TUNNEL_PROC_IP_FORWARD");
        let before = if self.sandbox && own.is_none() {
            None
        } else {
            first_line(&self.path("CZ_TUNNEL_PROC_IP_FORWARD", "/proc/sys/net/ipv4/ip_forward"))
        };
        self.set_forward("1");
        before.filter(|value| value == "0" || value == "1")
    }

    /// Shared networks need forwarding too.
    pub fn restore_forward(&self, before: Option<&str>) {
        if before == Some("0") && self.share().is_none() {
            self.set_forward("0");
        }
    }

    fn set_forward(&self, value: &str) {
        self.try_net(&[SYSCTL, "-qw", &format!("net.ipv4.ip_forward={value}")]);
        if let Some(own) = self.given("CZ_TUNNEL_PROC_IP_FORWARD") {
            let _ = std::fs::write(own, format!("{value}\n"));
        }
    }

    pub fn share(&self) -> Option<Share> {
        let state = self.path("CZ_SHARE_STATE_FILE", "/run/cz-share/state");
        Share::parse(&std::fs::read_to_string(state).ok()?)
    }
}

pub fn is_denied(why: &str) -> bool {
    let why = why.to_lowercase();
    let signs = [
        "not permitted",
        "permission denied",
        "must be root",
        "cap_net_admin",
    ];
    signs.iter().any(|sign| why.contains(sign))
}
