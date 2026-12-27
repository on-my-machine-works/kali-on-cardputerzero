//! `state.json`. Its keys stay in this order, because the panel searches the file as text.
//!
//! An update can come while a tunnel is up, so each version keeps the keys of the other one.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize};

use super::json::{lenient, parse, pretty, truth, Map};
use super::switches::{badge, Switches};
use super::uri::redact;

const SCHEMA: u32 = 1;

pub fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |t| t.as_secs() as i64)
}

/// The server, which stays reachable past the kill switch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Upstream {
    #[serde(deserialize_with = "lenient")]
    pub ip: String,
    #[serde(deserialize_with = "lenient")]
    pub port: u16,
    #[serde(deserialize_with = "lenient")]
    pub proto: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WgLink {
    #[serde(deserialize_with = "lenient")]
    pub addresses: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    pub mtu: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub family: String,
    pub table: String,
    pub prefix: String,
    #[serde(default)]
    pub dev: String,
}

/// Routes that were there before, as `ip route` words.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedRoute {
    pub family: String,
    pub table: String,
    pub prefix: String,
    pub specs: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    #[serde(deserialize_with = "lenient")]
    pub rule_prios_v4: Vec<u32>,
    #[serde(deserialize_with = "lenient")]
    pub rule_prios_v6: Vec<u32>,
    #[serde(deserialize_with = "lenient")]
    pub route_tables_v4: Vec<u32>,
    #[serde(deserialize_with = "lenient")]
    pub route_tables_v6: Vec<u32>,
    /// Prefix and interface.
    #[serde(deserialize_with = "lenient")]
    pub pinned_routes: Vec<(String, String)>,
    #[serde(deserialize_with = "lenient")]
    pub added_routes: Vec<Route>,
    #[serde(deserialize_with = "lenient")]
    pub saved_routes: Vec<SavedRoute>,
}

/// Everything that a session changed, and that its end puts back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Owned {
    #[serde(deserialize_with = "lenient")]
    pub ifaces: Vec<String>,
    #[serde(flatten)]
    pub routing: Routing,
    #[serde(deserialize_with = "lenient")]
    pub prev_ip_forward: Option<String>,
    #[serde(deserialize_with = "truth")]
    pub dns_modified: bool,
    #[serde(deserialize_with = "truth")]
    pub nft_table: bool,
    #[serde(deserialize_with = "truth")]
    pub sidekick_shims: bool,
    #[serde(deserialize_with = "truth")]
    pub surgical_shims: bool,
    #[serde(deserialize_with = "truth")]
    pub lan0_unmanaged: bool,
    #[serde(deserialize_with = "truth")]
    pub auto_started_share: bool,
    #[serde(deserialize_with = "lenient")]
    pub prev_share_uplink: Option<String>,
    #[serde(flatten)]
    pub rest: Map,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    #[serde(deserialize_with = "lenient")]
    pub schema: u32,
    #[serde(deserialize_with = "truth")]
    pub active: bool,
    #[serde(deserialize_with = "lenient")]
    pub status: String,
    #[serde(deserialize_with = "lenient")]
    pub badge: String,
    #[serde(deserialize_with = "lenient")]
    pub badge_tone: String,
    #[serde(deserialize_with = "lenient")]
    pub scene: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub profile: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub upstream: String,
    #[serde(deserialize_with = "lenient")]
    pub switches: Switches,
    #[serde(deserialize_with = "lenient")]
    pub interface: String,
    #[serde(deserialize_with = "lenient")]
    pub tun_iface: String,
    #[serde(deserialize_with = "lenient")]
    pub local_port: Option<u16>,
    #[serde(deserialize_with = "lenient")]
    pub worker_unit: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub aux_units: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    pub tunnel_dns: Vec<String>,
    #[serde(deserialize_with = "lenient")]
    pub upstream_allow: Option<Upstream>,
    #[serde(deserialize_with = "lenient")]
    pub bypass_uid: Option<u32>,
    #[serde(deserialize_with = "lenient")]
    pub pinned_routes: Vec<(String, String)>,
    #[serde(deserialize_with = "truth")]
    pub has_ipv6_tun: bool,
    #[serde(deserialize_with = "truth")]
    pub lan0_unmanaged: bool,
    #[serde(deserialize_with = "lenient")]
    pub portal_grace_until: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    pub portal_grace_prev_dns: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub failure_reason: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub owned: Owned,
    #[serde(deserialize_with = "lenient")]
    pub since: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    pub updated_at: i64,
    #[serde(deserialize_with = "lenient")]
    pub detail: String,
    /// `None` when the key is absent, `Some(None)` when it is `null`.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub wg_link: Option<Option<WgLink>>,
    #[serde(flatten)]
    pub rest: Map,
}

fn present<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Option<WgLink>>, D::Error> {
    lenient(from).map(Some)
}

impl Default for State {
    fn default() -> Self {
        State {
            schema: SCHEMA,
            active: false,
            status: "off".into(),
            badge: String::new(),
            badge_tone: "off".into(),
            scene: None,
            profile: None,
            upstream: String::new(),
            switches: Switches::default(),
            interface: String::new(),
            tun_iface: String::new(),
            local_port: None,
            worker_unit: None,
            aux_units: Vec::new(),
            tunnel_dns: Vec::new(),
            upstream_allow: None,
            bypass_uid: None,
            pinned_routes: Vec::new(),
            has_ipv6_tun: false,
            lan0_unmanaged: false,
            portal_grace_until: None,
            portal_grace_prev_dns: None,
            failure_reason: None,
            owned: Owned::default(),
            since: None,
            updated_at: now(),
            detail: "Tunnel subsystem inactive".into(),
            wg_link: None,
            rest: Map::default(),
        }
    }
}

impl State {
    /// A broken file means that no tunnel is up.
    pub fn from_text(text: &str) -> State {
        match parse(text) {
            Ok(value @ super::json::Value::Map(_)) => {
                serde_json::from_str(&super::json::compact(&value)).unwrap_or_default()
            }
            _ => State::default(),
        }
    }

    /// Everybody can read the file, so it never holds a password.
    pub fn stamped_text(&mut self) -> String {
        self.schema = SCHEMA;
        self.updated_at = now();
        self.upstream = redact(&self.upstream);
        pretty(self) + "\n"
    }

    pub fn scene(&self) -> &str {
        self.scene.as_deref().unwrap_or_default()
    }

    pub fn set_status(&mut self, status: &str) {
        let (name, tone) = badge(self.scene(), &self.switches, status);
        self.status = status.into();
        self.badge = name.into();
        self.badge_tone = tone.into();
    }

    pub fn has_grace(&self) -> bool {
        self.portal_grace_until.is_some() || self.switches.in_grace()
    }

    /// The DNS mode that comes after the grace time.
    pub fn dns_after_grace(&self) -> String {
        let saved = self
            .portal_grace_prev_dns
            .clone()
            .filter(|dns| !dns.is_empty());
        saved.unwrap_or_else(|| "tunnel-strict".into())
    }

    /// The tunnel interface, or the one that the scene uses instead.
    pub fn iface(&self) -> &str {
        if self.tun_iface.is_empty() {
            &self.interface
        } else {
            &self.tun_iface
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_keys_stay_and_a_wrong_type_does_not_turn_a_tunnel_off() {
        let text = r#"{"active": true, "status": "up", "aux_units": "x", "bypass_uid": "107", "later": {"b": 1, "a": 2},
            "switches": {"killswitch": "strict", "dns": 5, "new": "x"}, "wg_link": null,
            "owned": {"ifaces": ["wg0"], "rule_prios_v4": [150], "future": [1], "added_routes": 1}, "scene": 3}"#;
        let mut state = State::from_text(text);
        assert!(state.active && state.switches.is_strict());
        assert_eq!(
            (state.scene.clone(), state.bypass_uid, state.aux_units.len()),
            (None, None, 0)
        );
        assert_eq!(state.owned.ifaces, ["wg0"]);
        assert_eq!(state.owned.routing.rule_prios_v4, [150]);
        assert_eq!(state.wg_link, Some(None));

        let written = state.stamped_text();
        for kept in [
            "\"later\": {\n    \"b\": 1,\n    \"a\": 2\n  }",
            "\"new\": \"x\"",
            "\"future\": [\n      1\n    ]",
            "\"wg_link\": null",
        ] {
            assert!(written.contains(kept), "{kept} in {written}");
        }
        assert_eq!(State::from_text(&written), state);
    }

    #[test]
    fn a_broken_file_means_off() {
        for text in ["", "{", "[]", "null", "{\"active\": true"] {
            assert!(!State::from_text(text).active, "{text}");
        }
        assert_eq!(State::from_text("{}").status, "off");
    }

    #[test]
    fn passwords_do_not_get_into_the_file() {
        let mut state = State {
            upstream: "socks5h://bob:secret@h:1".into(),
            ..State::default()
        };
        assert!(!state.stamped_text().contains("secret"));
        assert!(state
            .stamped_text()
            .contains("\"upstream\": \"socks5h://***@h:1\""));
    }
}
