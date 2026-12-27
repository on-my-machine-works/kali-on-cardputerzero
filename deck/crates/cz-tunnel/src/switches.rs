//! The scenes, their switches, and which combinations work.

use serde::{Deserialize, Serialize};

use super::error::{refused, Result};
use super::json::{lenient, Map};
use super::text::{number, quoted};

pub const SCENES: [&str; 6] = [
    "sidekick",
    "shield",
    "travel-router",
    "dropbox",
    "surgical",
    "iot-tap",
];
pub const SCOPES: [&str; 6] = [
    "env-only",
    "local-socks",
    "global-tun",
    "gateway-share",
    "reverse-pivot",
    "ingress-tap",
];
pub const ENGINES: [&str; 9] = [
    "none",
    "hev",
    "wg",
    "ssh",
    "redsocks",
    "sing-box",
    "ligolo",
    "tailscale",
    "tor",
];
pub const KILLSWITCH: [&str; 2] = ["off", "strict"];
pub const TOGGLE: [&str; 2] = ["on", "off"];
pub const STORAGE: [&str; 2] = ["ephemeral", "persistent"];
pub const USB_FLIP: [&str; 3] = ["auto-teardown", "pause-wait", "ignore"];
pub const KEYS: [&str; 8] = [
    "scope",
    "engine",
    "dns",
    "killswitch",
    "lan_bypass",
    "stealth_couple",
    "storage",
    "on_usb_flip",
];

const DEFAULT_GRACE: u32 = 120;

/// An empty value means that the switch is not set.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switches {
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub engine: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub dns: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub killswitch: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub lan_bypass: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub stealth_couple: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub storage: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "String::is_empty")]
    pub on_usb_flip: String,
    #[serde(flatten)]
    pub rest: Map,
}

pub fn scopes_of(scene: &str) -> &'static [&'static str] {
    match scene {
        "sidekick" => &["env-only", "global-tun"],
        "shield" => &["global-tun"],
        "travel-router" => &["gateway-share"],
        "dropbox" => &["reverse-pivot"],
        "surgical" => &["local-socks"],
        "iot-tap" => &["ingress-tap"],
        _ => &[],
    }
}

pub fn engines_of(scope: &str) -> &'static [&'static str] {
    match scope {
        "env-only" => &["none"],
        "local-socks" => &["none", "ssh", "hev", "sing-box", "tor"],
        "global-tun" | "gateway-share" => &["wg", "hev", "sing-box", "tor"],
        "reverse-pivot" => &["wg", "ssh", "ligolo", "tailscale"],
        "ingress-tap" => &["hev", "redsocks"],
        _ => &[],
    }
}

/// Every packet of the device goes through the tunnel.
pub fn is_device_tunnel(scope: &str) -> bool {
    matches!(scope, "global-tun" | "gateway-share")
}

impl Switches {
    pub fn preset(scene: &str) -> Result<Switches> {
        #[rustfmt::skip]
        let values = match scene {
            "sidekick" => ["env-only", "none", "untouched", "off", "on", "off", "ephemeral", "auto-teardown"],
            "shield" => ["global-tun", "wg", "tunnel-strict", "strict", "off", "on", "persistent", "ignore"],
            "travel-router" => ["gateway-share", "wg", "tunnel-strict", "strict", "off", "on", "persistent", "pause-wait"],
            "dropbox" => ["reverse-pivot", "wg", "untouched", "off", "on", "on", "ephemeral", "pause-wait"],
            "surgical" => ["local-socks", "ssh", "untouched", "off", "on", "off", "ephemeral", "ignore"],
            "iot-tap" => ["ingress-tap", "hev", "tunnel-strict", "strict", "off", "on", "ephemeral", "pause-wait"],
            _ => return refused(format!("Unknown --scene {} (allowed: {})", quoted(scene), SCENES.join(", "))),
        };
        let mut switches = Switches::default();
        for (key, value) in KEYS.iter().zip(values) {
            switches.set(key, value);
        }
        Ok(switches)
    }

    pub fn set(&mut self, key: &str, value: &str) {
        let field = match key {
            "scope" => &mut self.scope,
            "engine" => &mut self.engine,
            "dns" => &mut self.dns,
            "killswitch" => &mut self.killswitch,
            "lan_bypass" => &mut self.lan_bypass,
            "stealth_couple" => &mut self.stealth_couple,
            "storage" => &mut self.storage,
            "on_usb_flip" => &mut self.on_usb_flip,
            _ => return,
        };
        *field = value.to_string();
    }

    pub fn is_strict(&self) -> bool {
        self.killswitch == "strict"
    }

    pub fn in_grace(&self) -> bool {
        self.dns.starts_with("portal-grace")
    }

    /// Checks the values and the combination, and writes out a short `portal-grace`.
    pub fn checked(mut self, scene: &str) -> Result<Switches> {
        Switches::preset(scene)?;
        let one_of = |flag: &str, value: &str, allowed: &[&str]| {
            if allowed.contains(&value) {
                return Ok(());
            }
            refused(format!(
                "Invalid --{flag} {} (allowed: {})",
                quoted(value),
                allowed.join(", ")
            ))
        };
        one_of("scope", &self.scope, &SCOPES)?;
        one_of("engine", &self.engine, &ENGINES)?;
        let grace = grace_seconds(&self.dns)?;
        if let Some(seconds) = grace {
            self.dns = format!("portal-grace={seconds}");
        }
        one_of("killswitch", &self.killswitch, &KILLSWITCH)?;
        one_of("lan-bypass", &self.lan_bypass, &TOGGLE)?;
        one_of("stealth-couple", &self.stealth_couple, &TOGGLE)?;
        one_of("storage", &self.storage, &STORAGE)?;
        one_of("on-usb-flip", &self.on_usb_flip, &USB_FLIP)?;

        let (scope, engine) = (quoted(&self.scope), quoted(&self.engine));
        let scopes = scopes_of(scene);
        if !scopes.contains(&self.scope.as_str()) {
            return refused(format!(
                "Incompatible --scope {scope} for scene {} (allowed: {})",
                quoted(scene),
                scopes.join(", ")
            ));
        }
        let engines = engines_of(&self.scope);
        if !engines.contains(&self.engine.as_str()) {
            return refused(format!(
                "Incompatible --engine {engine} for scope {scope} (scene {}; allowed: {})",
                quoted(scene),
                engines.join(", ")
            ));
        }
        let device = is_device_tunnel(&self.scope);
        let filters = device || self.scope == "ingress-tap";
        if self.is_strict() && !filters {
            return refused(format!(
                "--killswitch strict requires a packet-filtering scope \
                 (global-tun, gateway-share, or ingress-tap), not {scope}"
            ));
        }
        if self.dns == "tunnel-strict" && !filters {
            return refused(format!(
                "--dns tunnel-strict requires scope global-tun, gateway-share, or ingress-tap, not {scope}"
            ));
        }
        if grace.is_some() && !device {
            return refused(format!(
                "--dns portal-grace is only supported on global-tun or gateway-share scopes, not {scope}"
            ));
        }
        if scene == "iot-tap" && self.lan_bypass != "off" {
            return refused(
                "Scene 'iot-tap' requires --lan-bypass off to enforce target LAN quarantine",
            );
        }
        Ok(self)
    }

    /// The seconds in `dns`. A state file can hold a value that `checked` refuses.
    pub fn grace_seconds(&self) -> Option<u32> {
        grace_seconds(&self.dns).unwrap_or_default()
    }
}

fn grace_seconds(dns: &str) -> Result<Option<u32>> {
    let seconds = dns
        .strip_prefix("portal-grace=")
        .and_then(|s| number(s, 5..=3600));
    match dns {
        "untouched" | "tunnel-strict" => Ok(None),
        "portal-grace" => Ok(Some(DEFAULT_GRACE)),
        _ if seconds.is_some() => Ok(seconds),
        _ => refused(format!(
            "Invalid --dns value {} (expected untouched, tunnel-strict, or portal-grace=<5..3600>)",
            quoted(dns)
        )),
    }
}

/// The badge in the status bar, and its color.
pub fn badge(scene: &str, switches: &Switches, status: &str) -> (&'static str, &'static str) {
    let name = match status {
        "off" => return ("", "off"),
        "killswitch-hold" => return ("KILL", "crit"),
        "wait-lan" => return ("WAIT-LAN", "warn"),
        "portal-grace" => return ("PORTAL", "warn"),
        _ if switches.in_grace() => return ("PORTAL", "warn"),
        _ => match scene {
            "sidekick" if switches.scope != "global-tun" => "HPRX",
            "shield" if switches.engine == "wg" => "WG",
            "travel-router" => "GW",
            "dropbox" => "DROP",
            "surgical" => "PX",
            "iot-tap" => "TAP",
            _ => "TUN",
        },
    };
    (name, "ok")
}
