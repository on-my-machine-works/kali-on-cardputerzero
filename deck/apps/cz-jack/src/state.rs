//! cz-jack state: everything a switch port reveals to a silent listener, the
//! zero-TX guard, and the explicit DHCP lease mode.
//!
//! A port that is idle when the app opens is isolated at once. A link that is
//! already in use is only observed until the user asks to isolate it.

use std::collections::BTreeMap;

use cz_hub::{Kind, Target};
use cz_kit::geometry::{fit, fit_px};
use cz_kit::keys::DeckKey;
use cz_kit::screen::{Body, Col, Detail, Screen, Table};
use cz_kit::{Chip, Kv, ListNav, Row, Softkey, Tone};
use serde::Serialize;

use crate::parse::{mac_suffix, mask_prefix, normalize_unicast_mac, Dhcp, Frame, IpLink, LeaseInfo, Neighbor, Stp};

pub const APP: &str = "cz-jack";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Jack Profiler";
/// How long a port must stay silent on EAPOL before it is called open.
pub const EAPOL_WAIT_S: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Switch,
    Vlans,
    Neighbors,
    Health,
}

impl View {
    pub const ALL: [View; 4] = [View::Switch, View::Vlans, View::Neighbors, View::Health];

    pub fn title(self) -> &'static str {
        match self {
            View::Switch => "Switch & Port",
            View::Vlans => "VLANs & Subnets",
            View::Neighbors => "L2 Neighbors",
            View::Health => "802.1X & Link",
        }
    }

    fn step(self, d: i32) -> View {
        let i = Self::ALL.iter().position(|v| *v == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Mode {
    /// The link was in use: listen without touching its addresses or routes.
    Observe,
    /// Isolated by the zero-TX guard.
    Passive,
    Lease,
    Clone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    pub mac: String,
    pub ip: Option<String>,
    pub vlan: Option<u16>,
    pub protos: Vec<&'static str>,
    pub name: String,
    pub packets: u32,
}

impl Endpoint {
    pub fn proto_tag(&self) -> String {
        self.protos.join("/")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CloneOverride {
    pub mac: String,
    pub observed_ip: Option<String>,
    pub observed_vlan: Option<u16>,
    pub proto_tag: String,
    pub lease: Option<LeaseInfo>,
}

/// sysfs statistics of the interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub rx_multicast: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Apply (`on`) or undo the zero-TX guard on `iface` (privileged helper).
    Guard { iface: String, on: bool },
    Capture { gen: u64, iface: String },
    /// Decode on after the end of a capture. Its recorded snippet stays.
    CaptureMore { gen: u64, iface: String },
    StopCapture,
    Lease { iface: String },
    Clone { iface: String, mac: String },
    Restore { iface: String, permaddr: Option<String> },
    Publish(Vec<Target>),
    ActiveIface(String),
    Save { name: String, json: String },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Frames { gen: u64, frames: Vec<Frame> },
    CaptureExited { gen: u64, error: Option<String> },
    Link(IpLink),
    /// Link speed/duplex summary from sysfs (`100M Full`).
    Speed(String),
    Counters { t: f64, c: Counters },
    Carrier(bool),
    Guard(Result<bool, String>),
    Permaddr(String),
    Lease(Result<String, String>),
    CloneLease(Result<LeaseInfo, String>),
    Saved(Result<String, String>),
}

/// One row of the VLANs & Subnets table.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Item {
    pub kind: &'static str,
    pub value: String,
    pub detail: String,
    #[serde(skip)]
    pub tone: Tone,
    #[serde(skip)]
    pub target: Option<Target>,
}

impl Item {
    /// What a row keeps while its name, its count or its place changes.
    fn id(&self) -> (&'static str, &str) {
        let value = match self.kind {
            "VLAN" => self.value.split(' ').next().unwrap_or_default(),
            // There is only one of each.
            "STP" | "MGMT" => "",
            _ => self.value.as_str(),
        };
        (self.kind, value)
    }
}

/// `what: why`. The helper puts its own name before some messages.
fn failed(what: &str, why: &str) -> String {
    format!("{what}: {}", why.strip_prefix("cz-jack-guard: ").unwrap_or(why))
}

#[derive(Serialize)]
struct Report<'a> {
    app: &'static str,
    iface: &'a str,
    generated_at: String,
    mode: Mode,
    permaddr: Option<&'a str>,
    clone_override: Option<&'a CloneOverride>,
    tx_packets_since_start: Option<u64>,
    lldp: Option<&'a Neighbor>,
    cdp: Option<&'a Neighbor>,
    stp: Option<&'a Stp>,
    items: Vec<Item>,
    endpoints: &'a [Endpoint],
    dhcp: Vec<&'a Dhcp>,
    eapol_8021x: String,
}

pub struct Model {
    pub iface: String,
    pub ifaces: Vec<String>,
    pub view: View,
    pub mode: Mode,
    pub passive: bool,
    pub toast: String,
    pub now_unix: u64,
    pub capturing: bool,
    pub error: Option<String>,
    /// Some(true) guard active, Some(false) could not be applied.
    pub guard: Option<bool>,
    pub endpoints: Vec<Endpoint>,
    pub permaddr: Option<String>,
    pub clone_override: Option<CloneOverride>,
    /// Whether an interface carries a working link (a field for the tests).
    pub link_live: fn(&str) -> bool,
    /// The isolation under way was asked for on a live link.
    from_live: bool,
    carrier: Option<bool>,
    gen: u64,
    link: Option<IpLink>,
    speed: String,
    lldp: Option<(Neighbor, f64)>,
    cdp: Option<(Neighbor, f64)>,
    stp: Option<(Stp, f64)>,
    vlans: BTreeMap<u16, u32>,
    arp: BTreeMap<String, (String, Option<u16>)>,
    dhcp: Vec<Dhcp>,
    eapol: Option<(u8, bool, u32)>,
    /// How long a capture on a connected port has listened for EAPOL.
    quiet_s: f64,
    /// `quiet_s` when the capture under way started.
    quiet_from: f64,
    clock: f64,
    tx0: Option<u64>,
    tx_now: Option<u64>,
    last: Option<(f64, Counters)>,
    rx_rate: Option<f64>,
    mc_rate: Option<f64>,
    lease_ip: Option<String>,
    navs: [ListNav; 4],
}

impl Model {
    pub fn new(iface: String, ifaces: Vec<String>, passive: bool, now_unix: u64) -> Self {
        Self {
            iface,
            ifaces,
            view: View::Switch,
            mode: Mode::Passive,
            passive,
            toast: String::new(),
            now_unix,
            capturing: false,
            error: None,
            guard: None,
            endpoints: Vec::new(),
            permaddr: None,
            clone_override: None,
            link_live: cz_kit::system::link_live,
            from_live: false,
            carrier: None,
            gen: 0,
            link: None,
            speed: String::new(),
            lldp: None,
            cdp: None,
            stp: None,
            vlans: BTreeMap::new(),
            arp: BTreeMap::new(),
            dhcp: Vec::new(),
            eapol: None,
            quiet_s: 0.0,
            quiet_from: 0.0,
            clock: 0.0,
            tx0: None,
            tx_now: None,
            last: None,
            rx_rate: None,
            mc_rate: None,
            lease_ip: None,
            navs: [ListNav::detail(), ListNav::compact_table(), ListNav::table(), ListNav::detail()],
        }
    }

    pub fn active_lease_ip(&self) -> Option<&str> {
        self.lease_ip.as_deref()
    }

    fn set_view(&mut self, view: View) {
        self.view = view;
    }

    fn vi(&self) -> usize {
        View::ALL.iter().position(|v| *v == self.view).unwrap_or(0)
    }

    /// Choose how to start on this interface: a link in use is not disturbed.
    pub fn assess(&mut self) {
        self.mode = if (self.link_live)(&self.iface) { Mode::Observe } else { Mode::Passive };
    }

    /// Guard an idle interface, or leave a live one as it is, then listen.
    /// Listening itself sends nothing.
    pub fn start(&mut self, out: &mut Vec<Effect>) {
        self.assess();
        self.tx0 = None;
        if self.mode == Mode::Passive {
            out.push(Effect::Guard { iface: self.iface.clone(), on: true });
        }
        self.listen(out);
        out.push(Effect::ActiveIface(self.iface.clone()));
    }

    fn listen(&mut self, out: &mut Vec<Effect>) {
        self.gen += 1;
        self.capturing = true;
        self.error = None;
        (self.quiet_s, self.quiet_from) = (0.0, 0.0);
        out.push(Effect::Capture { gen: self.gen, iface: self.iface.clone() });
    }

    /// A cable that went in during the capture has not had its whole minute yet.
    fn listen_on(&mut self, out: &mut Vec<Effect>) {
        // Not for a capture that ends at once, or this would never stop.
        let some = self.quiet_s >= self.quiet_from + 1.0;
        let own = matches!(self.mode, Mode::Observe | Mode::Passive);
        if some && own && self.carrier == Some(true) && self.eapol.is_none() && self.quiet_s < EAPOL_WAIT_S {
            self.gen += 1;
            self.capturing = true;
            self.quiet_from = self.quiet_s;
            out.push(Effect::CaptureMore { gen: self.gen, iface: self.iface.clone() });
        }
    }

    /// Whether there was a capture, and it ended.
    fn stopped(&self) -> bool {
        !self.capturing && self.gen > 0
    }

    /// Silence the interface now, whatever it was doing.
    fn isolate(&mut self, out: &mut Vec<Effect>) {
        self.from_live = self.mode == Mode::Observe;
        self.mode = Mode::Passive;
        self.guard = None;
        self.tx0 = None;
        self.lease_ip = None;
        out.push(Effect::Guard { iface: self.iface.clone(), on: true });
        if !self.capturing {
            self.listen(out);
        }
        self.toast = "Isolating…".into();
    }

    /// Whether the helper changed the interface and must put it back.
    fn needs_release(&self) -> bool {
        self.clone_override.is_some()
            || match self.mode {
                Mode::Lease | Mode::Clone => true,
                Mode::Passive => self.guard == Some(true),
                Mode::Observe => self.guard.is_some(),
            }
    }

    fn forget(&mut self) {
        self.link = None;
        self.speed.clear();
        self.lldp = None;
        self.cdp = None;
        self.stp = None;
        self.vlans.clear();
        self.arp.clear();
        self.endpoints.clear();
        self.permaddr = None;
        self.clone_override = None;
        self.dhcp.clear();
        self.eapol = None;
        self.last = None;
        self.carrier = None;
        self.from_live = false;
        self.rx_rate = None;
        self.mc_rate = None;
        self.tx_now = None;
        self.lease_ip = None;
        self.navs = [ListNav::detail(), ListNav::compact_table(), ListNav::table(), ListNav::detail()];
    }

    /// TX packets since listening started (None until sysfs was read twice).
    pub fn tx_delta(&self) -> Option<u64> {
        Some(self.tx_now?.saturating_sub(self.tx0?))
    }

    pub fn dot1x(&self) -> (String, Tone) {
        match self.eapol {
            Some((v, true, _)) => (format!("Required (EAP Request, v{v})"), Tone::Bad),
            Some((v, false, n)) => (format!("EAPOL seen v{v} ×{n}"), Tone::Warn),
            None if self.quiet_s >= EAPOL_WAIT_S => ("Open drop (no EAPOL 60s)".into(), Tone::Ok),
            None if self.carrier == Some(false) => ("No cable".into(), Tone::Dim),
            None if self.stopped() => (format!("Not known, stopped at {:.0}s of 60s", self.quiet_s), Tone::Dim),
            None => (format!("Listening… {:.0}s", self.quiet_s), Tone::Dim),
        }
    }

    /// Merged neighbour: LLDP first, CDP filling the gaps.
    fn neighbor(&self) -> Option<Neighbor> {
        match (&self.lldp, &self.cdp) {
            (None, None) => None,
            (Some((l, _)), None) => Some(l.clone()),
            (None, Some((c, _))) => Some(c.clone()),
            (Some((l, _)), Some((c, _))) => {
                let mut m = l.clone();
                m.proto = "LLDP+CDP";
                let fill = |a: &mut String, b: &String| {
                    if a.is_empty() {
                        *a = b.clone();
                    }
                };
                fill(&mut m.name, &c.name);
                fill(&mut m.mgmt_ip, &c.mgmt_ip);
                fill(&mut m.port_desc, &c.port_id);
                m.platform = if c.platform.is_empty() { m.platform } else { c.platform.clone() };
                m.vtp_domain = c.vtp_domain.clone();
                m.native_vlan = m.native_vlan.or(c.native_vlan);
                m.voice_vlan = m.voice_vlan.or(c.voice_vlan);
                Some(m)
            }
        }
    }

    pub fn ingest(&mut self, f: &Frame) {
        if f.t > self.clock {
            self.clock = f.t;
        }
        if let Some(v) = f.vlan {
            *self.vlans.entry(v).or_insert(0) += 1;
        }
        if let Some(n) = &f.lldp {
            self.lldp = Some((n.clone(), f.t));
        }
        if let Some(n) = &f.cdp {
            self.cdp = Some((n.clone(), f.t));
        }
        if let Some(s) = &f.stp {
            self.stp = Some((s.clone(), f.t));
        }
        if let Some((v, code, _)) = f.eapol {
            let req = code == Some(1);
            let n = self.eapol.map(|e| e.2).unwrap_or(0) + 1;
            let was_req = self.eapol.is_some_and(|e| e.1);
            self.eapol = Some((v, req || was_req, n));
        }
        if let Some((ip, mac)) = &f.arp {
            if ip != "0.0.0.0" {
                // Keep the 802.1Q tag once seen: the same host may also ARP untagged.
                let vlan = f.vlan.or_else(|| self.arp.get(ip).and_then(|x| x.1));
                self.arp.insert(ip.clone(), (mac.clone(), vlan));
            }
        }
        if let Some(d) = &f.dhcp {
            if matches!(d.msg, 2 | 5) && !self.dhcp.iter().any(|x| x.server == d.server && x.your_ip == d.your_ip) {
                self.dhcp.push(d.clone());
            }
        }
        self.ingest_endpoint(f);
    }

    fn ingest_endpoint(&mut self, f: &Frame) {
        let Some(mac) = f
            .arp
            .as_ref()
            .and_then(|(_, m)| normalize_unicast_mac(m))
            .or_else(|| normalize_unicast_mac(&f.src_mac))
        else {
            return;
        };
        if self.permaddr.as_deref() == Some(mac.as_str())
            || self.clone_override.as_ref().is_some_and(|c| c.mac == mac)
        {
            return;
        }
        let mut protos: Vec<&'static str> = Vec::new();
        if f.arp.is_some() {
            protos.push("ARP");
        }
        if f.dhcp.is_some() {
            protos.push("DHCP");
        }
        if f.lldp.is_some() {
            protos.push("LLDP");
        }
        if f.cdp.is_some() {
            protos.push("CDP");
        }
        if f.stp.is_some() {
            protos.push("STP");
        }
        if f.eapol.is_some() {
            protos.push("EAPOL");
        }
        if protos.is_empty() {
            protos.push("L2");
        }
        let non_zero = |s: &str| (!s.is_empty() && s != "0.0.0.0").then(|| s.to_string());
        let ip = f
            .arp
            .as_ref()
            .and_then(|(ip, _)| non_zero(ip))
            .or_else(|| f.dhcp.as_ref().filter(|d| matches!(d.msg, 2 | 5)).and_then(|d| non_zero(&d.server)))
            .or_else(|| f.lldp.as_ref().and_then(|n| non_zero(&n.mgmt_ip)))
            .or_else(|| f.cdp.as_ref().and_then(|n| non_zero(&n.mgmt_ip)));
        let native_vlan = f
            .lldp
            .as_ref()
            .and_then(|n| n.native_vlan)
            .or_else(|| f.cdp.as_ref().and_then(|n| n.native_vlan));
        let name = f
            .lldp
            .as_ref()
            .map(|n| n.name.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| f.cdp.as_ref().map(|n| n.name.as_str()).filter(|s| !s.is_empty()))
            .unwrap_or("")
            .to_string();

        if let Some(ep) = self.endpoints.iter_mut().find(|e| e.mac == mac) {
            ep.packets = ep.packets.saturating_add(1);
            if let Some(ip) = ip {
                ep.ip = Some(ip);
            }
            ep.vlan = f.vlan.or(ep.vlan).or(native_vlan);
            for p in protos {
                if !ep.protos.contains(&p) {
                    ep.protos.push(p);
                }
            }
            if ep.name.is_empty() && !name.is_empty() {
                ep.name = name;
            }
        } else {
            self.endpoints.push(Endpoint {
                mac,
                ip,
                vlan: f.vlan.or(native_vlan),
                protos,
                name,
                packets: 1,
            });
        }
    }

    /// The VLANs & Subnets rows.
    pub fn items(&self) -> Vec<Item> {
        let mut v = Vec::new();
        let src = |t: Kind, val: &str, label: &str| Target::parse(val, APP, label).filter(|x| x.kind == t);
        let nb = self.neighbor();
        let mut listed = Vec::new();
        if let Some(n) = &nb {
            if let Some(id) = n.native_vlan {
                let name = if n.vlan_name.is_empty() { String::new() } else { format!(" {}", n.vlan_name) };
                v.push(Item { kind: "VLAN", value: format!("{id}{name}"), detail: format!("native ({})", n.proto), tone: Tone::Ok, target: None });
                listed.push(id);
            }
            if let Some(id) = n.voice_vlan {
                v.push(Item { kind: "VLAN", value: id.to_string(), detail: "voice".into(), tone: Tone::Accent, target: None });
                listed.push(id);
            }
        }
        for (id, n) in &self.vlans {
            if !listed.contains(id) {
                v.push(Item { kind: "VLAN", value: id.to_string(), detail: format!("tagged ×{n}"), tone: Tone::Warn, target: None });
            }
        }
        if let Some((s, _)) = &self.stp {
            v.push(Item {
                kind: "STP",
                value: format!("root {}.{}", s.root_prio, s.root_ext),
                detail: format!("{} {}", s.version, s.root_mac),
                tone: Tone::Fg,
                target: None,
            });
        }
        for d in &self.dhcp {
            let prefix = mask_prefix(&d.mask).unwrap_or(24);
            if let Ok(ip) = d.your_ip.parse() {
                let cidr = cz_kit::system::network_cidr(ip, prefix);
                v.push(Item { kind: "SUBNET", value: cidr.clone(), detail: "DHCP".into(), tone: Tone::Ok, target: src(Kind::Cidr, &cidr, "DHCP subnet") });
            }
            if !d.router.is_empty() {
                v.push(Item { kind: "GW", value: d.router.clone(), detail: "router (DHCP)".into(), tone: Tone::Ok, target: src(Kind::Ip, &d.router, "Default GW") });
            }
            let what = if d.msg == 5 { "ACK" } else { "offer" };
            v.push(Item {
                kind: "DHCP",
                value: d.server.clone(),
                detail: format!("{what} {}/{prefix}", d.your_ip),
                tone: Tone::Accent,
                target: src(Kind::Ip, &d.server, "DHCP server"),
            });
        }
        // ARP senders grouped per /24 (and VLAN tag).
        let mut nets: BTreeMap<(String, Option<u16>), usize> = BTreeMap::new();
        for (ip, (_, vlan)) in &self.arp {
            if let Ok(a) = ip.parse() {
                *nets.entry((cz_kit::system::network_cidr(a, 24), *vlan)).or_insert(0) += 1;
            }
        }
        for ((cidr, vlan), n) in nets {
            if v.iter().any(|i| i.kind == "SUBNET" && i.value == cidr) {
                continue;
            }
            let tag = vlan.map(|x| format!(" v{x}")).unwrap_or_default();
            let label = match vlan {
                Some(x) => format!("ARP VLAN {x}"),
                None => "ARP senders".to_string(),
            };
            v.push(Item { kind: "SUBNET", value: cidr.clone(), detail: format!("ARP {n} host{}{tag}", if n == 1 { "" } else { "s" }), tone: Tone::Fg, target: src(Kind::Cidr, &cidr, &label) });
        }
        if let Some(n) = &nb {
            if !n.mgmt_ip.is_empty() {
                v.push(Item { kind: "MGMT", value: n.mgmt_ip.clone(), detail: fit(&n.name, 16), tone: Tone::Fg, target: src(Kind::Ip, &n.mgmt_ip, &format!("Switch {}", n.name)) });
            }
        }
        v
    }

    fn switch_kvs(&self) -> Vec<Kv> {
        let Some(n) = self.neighbor() else { return Vec::new() };
        let seen = self.lldp.as_ref().map(|x| x.1).into_iter().chain(self.cdp.as_ref().map(|x| x.1)).fold(0.0f64, f64::max);
        let mut v = vec![
            Kv::new("System", n.name.clone()).tone(Tone::Accent),
            Kv::new("Port ID", n.port_id.clone()).tone(Tone::Ok),
        ];
        let mut opt = |k: &str, val: String, tone: Tone| {
            if !val.is_empty() {
                v.push(Kv::new(k, val).tone(tone));
            }
        };
        opt("Port desc", n.port_desc.clone(), Tone::Fg);
        opt("Mgmt IP", n.mgmt_ip.clone(), Tone::Fg);
        opt("Native VLAN", n.native_vlan.map(|x| x.to_string()).unwrap_or_default(), Tone::Ok);
        opt("VLAN name", n.vlan_name.clone(), Tone::Fg);
        opt("Voice VLAN", n.voice_vlan.map(|x| x.to_string()).unwrap_or_default(), Tone::Accent);
        opt("Caps", n.caps.clone(), Tone::Fg);
        opt("Platform", n.platform.clone(), Tone::Fg);
        opt("VTP domain", n.vtp_domain.clone(), Tone::Fg);
        opt("Chassis", n.chassis.clone(), Tone::Dim);
        opt("Heard via", format!("{}  {:.0}s ago", n.proto, (self.clock - seen).max(0.0)), Tone::Dim);
        v
    }

    fn health_kvs(&self) -> Vec<Kv> {
        let mut v = Vec::new();
        let (d, t) = self.dot1x();
        v.push(Kv::new("802.1X", d).tone(t));
        let link = match (&self.link, self.carrier) {
            (_, Some(false)) => ("No carrier".to_string(), Tone::Bad),
            (Some(l), None) if !l.lower_up => ("No carrier".to_string(), Tone::Bad),
            (Some(_), _) if !self.speed.is_empty() => (self.speed.clone(), Tone::Ok),
            // The link was read when the capture started.
            (Some(l), _) if l.lower_up => (format!("Up ({})", l.operstate), Tone::Ok),
            (Some(_), _) => ("Up".into(), Tone::Ok),
            (None, _) => ("?".into(), Tone::Dim),
        };
        v.push(Kv::new("Link", link.0).tone(link.1));
        if let Some(l) = &self.link {
            v.push(Kv::new("MAC", l.mac.clone()));
            if let Some(pm) = &self.permaddr {
                if pm != &l.mac {
                    v.push(Kv::new("Perm MAC", pm.clone()).tone(Tone::Dim));
                }
            }
            v.push(Kv::new("MTU", l.mtu.to_string()));
        } else if let Some(pm) = &self.permaddr {
            v.push(Kv::new("Perm MAC", pm.clone()).tone(Tone::Dim));
        }
        let rate = |r: Option<f64>| r.map(|x| format!("{x:.1}/s")).unwrap_or_else(|| "--".into());
        v.push(Kv::new("RX pkts", rate(self.rx_rate)));
        v.push(Kv::new("RX bcast+mc", rate(self.mc_rate)));
        let (tx, tone) = match (self.tx_delta(), self.mode) {
            (Some(0), _) => ("0 packets".to_string(), Tone::Ok),
            (Some(n), Mode::Observe) => (format!("{n} packets (live link)"), Tone::Fg),
            (Some(n), Mode::Passive) => (format!("{n} packets!"), Tone::Bad),
            (Some(n), Mode::Lease) => (format!("{n} packets (lease)"), Tone::Warn),
            (Some(n), Mode::Clone) => (format!("{n} packets (clone)"), Tone::Warn),
            (None, _) => ("--".to_string(), Tone::Dim),
        };
        v.push(Kv::new("TX since start", tx).tone(tone));
        let mode_str = match self.mode {
            Mode::Observe => "Observe, link untouched",
            Mode::Passive => "Silent, isolated",
            Mode::Lease => "DHCP lease",
            Mode::Clone => "MAC override + DHCP",
        };
        v.push(Kv::new("Mode", mode_str));
        if let Some(ov) = &self.clone_override {
            v.push(Kv::new("Override", format!("CLONED {}", ov.mac)).tone(Tone::Warn));
        }
        let g = match self.guard {
            Some(true) => ("on: no IPv6 RS/DAD, no DHCP".to_string(), Tone::Ok),
            Some(false) if self.iface.starts_with("wl") => ("Wi-Fi STA: kept associated".to_string(), Tone::Dim),
            Some(false) => ("OFF: helper unavailable".to_string(), Tone::Warn),
            None if self.mode == Mode::Observe => ("off: live link kept".to_string(), Tone::Dim),
            None if self.mode == Mode::Lease => ("off (lease)".to_string(), Tone::Dim),
            None if self.mode == Mode::Clone => ("off (cloned MAC)".to_string(), Tone::Warn),
            None => ("…".to_string(), Tone::Dim),
        };
        v.push(Kv::new("TX guard", g.0).tone(g.1));
        if let Some(ip) = &self.lease_ip {
            let val = match self.clone_override.as_ref().and_then(|o| o.lease.as_ref()).and_then(|l| l.gateway.as_deref()) {
                Some(gw) => format!("{ip} (gw {gw})"),
                None => ip.clone(),
            };
            v.push(Kv::new("Lease IP", val).tone(Tone::Accent));
        }
        v
    }

    fn view_len(&self, view: View) -> usize {
        match view {
            View::Switch => self.switch_kvs().len(),
            View::Vlans => self.items().len(),
            View::Neighbors => self.endpoints.len(),
            View::Health => self.health_kvs().len(),
        }
    }

    fn sync_navs(&mut self) {
        for (i, v) in View::ALL.iter().enumerate() {
            let n = self.view_len(*v);
            self.navs[i].set_len(n);
        }
    }

    pub fn hub_targets(&self) -> Vec<Target> {
        let mut ts: Vec<Target> = Vec::new();
        let order = ["SUBNET", "GW", "MGMT", "DHCP"];
        let items = self.items();
        for k in order {
            for it in items.iter().filter(|i| i.kind == k) {
                if let Some(t) = &it.target {
                    if !ts.iter().any(|x| x.key() == t.key()) {
                        ts.push(t.clone());
                    }
                }
            }
        }
        if let Some(n) = self.neighbor() {
            if let Some(t) = Target::parse(&n.name, APP, "Switch name").filter(|t| t.kind == Kind::Fqdn) {
                ts.push(t);
            }
        }
        ts
    }

    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        let i = self.vi();
        match k {
            k if self.navs[i].key(k) => {}
            DeckKey::Left => self.set_view(self.view.step(-1)),
            DeckKey::Right => self.set_view(self.view.step(1)),
            DeckKey::Enter if self.view == View::Vlans => {
                let items = self.items();
                match self.navs[1].selected(&items).and_then(|x| x.target.clone()) {
                    Some(t) => {
                        self.toast = format!("Hub: {}", t.value);
                        out.push(Effect::Publish(vec![t]));
                    }
                    None if self.stopped() => self.listen(out),
                    None => self.toast = "Nothing to share".into(),
                }
            }
            DeckKey::Enter if self.view == View::Neighbors => {
                if let Some(ep) = self.navs[2].selected(&self.endpoints).cloned() {
                    let mut ts = Vec::new();
                    if let Some(ip) = &ep.ip {
                        if let Some(t) = Target::parse(ip, APP, &format!("Host {}", mac_suffix(&ep.mac))) {
                            ts.push(t);
                        }
                    }
                    let label = match ep.vlan {
                        Some(v) => format!("VLAN {v} {}", ep.proto_tag()),
                        None => ep.proto_tag(),
                    };
                    ts.push(Target::new(Kind::Mac, &ep.mac, APP, label));
                    self.toast = format!("Hub: {}", ts[0].value);
                    out.push(Effect::Publish(ts));
                } else if self.stopped() {
                    self.listen(out);
                } else {
                    self.toast = "Nothing to share".into();
                }
            }
            DeckKey::Esc => self.close(out),
            DeckKey::Enter if self.stopped() => self.listen(out),
            DeckKey::Soft(n) => return self.soft(n, out),
            _ => return false,
        }
        true
    }

    fn close(&mut self, out: &mut Vec<Effect>) {
        out.push(Effect::StopCapture);
        if self.needs_release() {
            out.push(Effect::Guard { iface: self.iface.clone(), on: false });
        }
        out.push(Effect::Quit);
    }

    fn soft(&mut self, n: u8, out: &mut Vec<Effect>) -> bool {
        let Some(sk) = self.softkeys().into_iter().nth(n as usize) else { return false };
        if sk.locked {
            self.toast = format!("Passive: {} locked", sk.label.to_lowercase());
            return true;
        }
        match sk.label.as_str() {
            "Close" => self.close(out),
            "Iface" => self.next_iface(out),
            "ToHub" => {
                let ts = self.hub_targets();
                if ts.is_empty() {
                    self.toast = "Nothing found yet".into();
                } else {
                    self.toast = format!("Hub: {} targets", ts.len());
                    out.push(Effect::Publish(ts));
                }
            }
            "Lease" if sk.enabled => self.toggle_mode(out),
            "Save" => self.save(out),
            "Isolate" => self.isolate(out),
            "Restore" => self.restore_passive(out),
            "Clone" => self.clone_selected(out),
            "Listen" if sk.enabled => self.listen(out),
            _ => {}
        }
        true
    }

    fn clone_selected(&mut self, out: &mut Vec<Effect>) {
        let Some(ep) = self.navs[2].selected(&self.endpoints).cloned() else {
            self.toast = "No neighbor MAC".into();
            return;
        };
        self.mode = Mode::Clone;
        self.guard = None;
        self.lease_ip = None;
        self.clone_override = Some(CloneOverride {
            mac: ep.mac.clone(),
            observed_ip: ep.ip.clone(),
            observed_vlan: ep.vlan,
            proto_tag: ep.proto_tag(),
            lease: None,
        });
        self.toast = format!("Clone ..{}", mac_suffix(&ep.mac));
        out.push(Effect::Clone { iface: self.iface.clone(), mac: ep.mac });
    }

    fn restore_passive(&mut self, out: &mut Vec<Effect>) {
        self.mode = Mode::Passive;
        self.clone_override = None;
        self.lease_ip = None;
        self.tx0 = None;
        if let (Some(pm), Some(link)) = (&self.permaddr, &mut self.link) {
            link.mac = pm.clone();
        }
        self.toast = match &self.permaddr {
            Some(pm) => format!("Restored ..{}", mac_suffix(pm)),
            None => "Restored MAC".into(),
        };
        out.push(Effect::Restore { iface: self.iface.clone(), permaddr: self.permaddr.clone() });
    }

    fn toggle_mode(&mut self, out: &mut Vec<Effect>) {
        match self.mode {
            Mode::Observe | Mode::Passive => {
                self.mode = Mode::Lease;
                self.guard = None;
                out.push(Effect::Lease { iface: self.iface.clone() });
                self.toast = "Requesting lease…".into();
            }
            Mode::Lease => self.isolate(out),
            Mode::Clone => self.restore_passive(out),
        }
    }

    fn next_iface(&mut self, out: &mut Vec<Effect>) {
        if self.ifaces.len() < 2 {
            self.toast = format!("Only {}", self.iface);
            return;
        }
        out.push(Effect::StopCapture);
        if self.needs_release() {
            out.push(Effect::Guard { iface: self.iface.clone(), on: false });
        }
        let i = self.ifaces.iter().position(|x| *x == self.iface).map(|i| i + 1).unwrap_or(0) % self.ifaces.len();
        self.iface = self.ifaces[i].clone();
        self.guard = None;
        self.forget();
        self.toast = format!("Iface {}", self.iface);
        self.start(out);
    }

    fn save(&mut self, out: &mut Vec<Effect>) {
        let r = Report {
            app: APP,
            iface: &self.iface,
            generated_at: cz_kit::system::rfc3339(self.now_unix),
            mode: self.mode,
            permaddr: self.permaddr.as_deref(),
            clone_override: self.clone_override.as_ref(),
            tx_packets_since_start: self.tx_delta(),
            lldp: self.lldp.as_ref().map(|x| &x.0),
            cdp: self.cdp.as_ref().map(|x| &x.0),
            stp: self.stp.as_ref().map(|x| &x.0),
            items: self.items(),
            endpoints: &self.endpoints,
            dhcp: self.dhcp.iter().collect(),
            eapol_8021x: self.dot1x().0,
        };
        let json = serde_json::to_string_pretty(&r).unwrap_or_default();
        out.push(Effect::Save { name: format!("jack_{}_{}", self.iface, cz_kit::system::stamp(self.now_unix)), json });
    }

    fn enrich_lease(&self, info: &mut LeaseInfo) {
        let parsed_ip = info.ip.parse::<std::net::Ipv4Addr>().ok();
        let matched = self.dhcp.iter().find(|d| d.your_ip == info.ip).or_else(|| {
            let ip = parsed_ip?;
            self.dhcp.iter().find(|d| {
                let Some(prefix) = mask_prefix(&d.mask) else { return false };
                let Ok(your_ip) = d.your_ip.parse::<std::net::Ipv4Addr>() else { return false };
                cz_kit::system::network_cidr(your_ip, prefix) == cz_kit::system::network_cidr(ip, prefix)
            })
        });
        if let Some(d) = matched {
            if info.prefix.is_none() {
                info.prefix = mask_prefix(&d.mask);
            }
            if info.gateway.is_none() && !d.router.is_empty() {
                info.gateway = Some(d.router.clone());
            }
        }
    }

    /// The selected row of VLANs & Subnets once it is off the top: which one it is, and how
    /// many rows like it are above it.
    fn vlan_row(&self) -> Option<(&'static str, String, usize)> {
        let nav = &self.navs[1];
        if nav.sel == 0 {
            return None;
        }
        let items = self.items();
        let (kind, value) = nav.selected(&items)?.id();
        let nth = items[..nav.sel].iter().filter(|i| i.id() == (kind, value)).count();
        Some((kind, value.to_string(), nth))
    }

    pub fn apply(&mut self, m: Msg) -> Vec<Effect> {
        let row = self.vlan_row();
        let mut out = Vec::new();
        match m {
            Msg::Frames { gen, frames } if gen == self.gen => {
                for f in &frames {
                    self.ingest(f);
                }
            }
            Msg::CaptureExited { gen, error } if gen == self.gen => {
                self.capturing = false;
                match error {
                    Some(_) => self.error = error,
                    None => self.listen_on(&mut out),
                }
            }
            Msg::Link(l) if l.name == self.iface || self.link.is_none() => {
                if let Some(pm) = &l.permaddr {
                    self.permaddr = Some(pm.clone());
                } else if self.permaddr.is_none() && self.clone_override.is_none() && matches!(self.mode, Mode::Observe | Mode::Passive) {
                    self.permaddr = normalize_unicast_mac(&l.mac);
                }
                self.link = Some(l);
            }
            Msg::Speed(s) => self.speed = s,
            Msg::Counters { t, c } => {
                if self.tx0.is_none() {
                    self.tx0 = Some(c.tx_packets);
                }
                self.tx_now = Some(c.tx_packets);
                if let Some((t0, c0)) = self.last {
                    let dt = t - t0;
                    if self.capturing && self.carrier == Some(true) && self.error.is_none() {
                        // Time sync can move the clock.
                        self.quiet_s += dt.clamp(0.0, 2.0);
                    }
                    if dt > 0.2 {
                        self.rx_rate = Some(c.rx_packets.saturating_sub(c0.rx_packets) as f64 / dt);
                        self.mc_rate = Some(c.rx_multicast.saturating_sub(c0.rx_multicast) as f64 / dt);
                    }
                }
                self.last = Some((t, c));
                if t > self.clock {
                    self.clock = t;
                }
            }
            Msg::Carrier(up) => {
                // A capture lasts about a minute. The cable often goes in later,
                // and what the port says then is what the user came for.
                let plugged = up && self.carrier == Some(false);
                self.carrier = Some(up);
                if !up {
                    (self.quiet_s, self.quiet_from) = (0.0, 0.0);
                }
                if plugged && !self.capturing && matches!(self.mode, Mode::Observe | Mode::Passive) {
                    self.listen(&mut out);
                }
            }
            Msg::Guard(r) => {
                if self.mode == Mode::Passive {
                    let on = matches!(r, Ok(true));
                    self.guard = Some(on);
                    if !on && self.from_live {
                        // Still a live link, so do not call it passive.
                        self.mode = Mode::Observe;
                        self.toast = "Not isolated".into();
                    }
                    self.from_live = false;
                    if let Err(e) = r {
                        self.toast = failed("Guard", &e);
                    }
                }
            }
            Msg::Permaddr(pm) => {
                if let Some(clean) = normalize_unicast_mac(&pm) {
                    self.permaddr = Some(clean);
                }
            }
            Msg::Lease(r) => match r {
                Ok(ip) => {
                    self.toast = format!("Lease {ip}");
                    self.lease_ip = Some(ip);
                }
                Err(e) => self.toast = failed("Lease", &e),
            },
            Msg::CloneLease(r) => {
                if self.mode == Mode::Clone && self.clone_override.is_some() {
                    match r {
                        Ok(mut info) => {
                            self.enrich_lease(&mut info);
                            self.lease_ip = Some(info.ip.clone());
                            let mac = self.clone_override.as_ref().map(|o| o.mac.clone()).unwrap_or_default();
                            if let Some(ov) = &mut self.clone_override {
                                ov.lease = Some(info.clone());
                            }
                            let suffix = mac_suffix(&mac);
                            let mut targets = Vec::new();
                            if let Some(gw) = &info.gateway {
                                targets.push(Target::new(Kind::Ip, gw, APP, format!("Verified GW {suffix}")));
                            }
                            targets.push(Target::new(Kind::Ip, &info.ip, APP, format!("Verified lease {suffix}")));
                            if let (Ok(ip4), Some(p)) = (info.ip.parse::<std::net::Ipv4Addr>(), info.prefix) {
                                targets.push(Target::new(
                                    Kind::Cidr,
                                    cz_kit::system::network_cidr(ip4, p),
                                    APP,
                                    format!("Verified subnet {suffix}"),
                                ));
                            }
                            targets.push(Target::new(Kind::Mac, &mac, APP, format!("Cloned MAC {}", info.ip)));
                            self.toast = match &info.gateway {
                                Some(gw) => format!("{} gw {}", info.ip, gw),
                                None => format!("Cloned {}", info.ip),
                            };
                            out.push(Effect::Publish(targets));
                        }
                        Err(e) => self.toast = failed("Clone", &e),
                    }
                }
            }
            Msg::Saved(r) => {
                self.toast = match r {
                    Ok(p) => format!("Saved {}", p.rsplit('/').next().unwrap_or(&p)),
                    Err(e) => cz_kit::system::save_error("Save", &e, 40),
                }
            }
            _ => {}
        }
        self.sync_navs();
        if let Some((kind, value, nth)) = row {
            let items = self.items();
            let mut same = items.iter().enumerate().filter(|(_, i)| i.id() == (kind, value.as_str()));
            if let Some((at, _)) = same.nth(nth) {
                self.navs[1].moved(at, items.len());
            }
        }
        out
    }

    /// `[4] Close | [5] Iface or ToHub | [6] Lease | [7] Save | [8] primary`.
    /// Left and Right step through the views.
    pub fn softkeys(&self) -> Vec<Softkey> {
        let primary = match self.mode {
            Mode::Clone => Softkey::new("Restore").active(true),
            _ if self.view == View::Neighbors && self.stopped() && (self.passive || self.endpoints.is_empty()) => Softkey::new("Listen"),
            _ if self.view == View::Neighbors && !self.endpoints.is_empty() => Softkey::probe("Clone", self.passive),
            Mode::Observe | Mode::Lease => Softkey::new("Isolate"),
            Mode::Passive if self.guard == Some(false) && !self.iface.starts_with("wl") => Softkey::new("Isolate"),
            Mode::Passive => Softkey::new("Listen").enabled(!self.capturing),
        };
        vec![
            Softkey::close(false),
            Softkey::new(match self.view {
                View::Switch | View::Health => "Iface",
                View::Vlans | View::Neighbors => "ToHub",
            }),
            Softkey::probe("Lease", self.passive && self.mode != Mode::Lease)
                .active(self.mode == Mode::Lease)
                .enabled(self.mode != Mode::Clone),
            Softkey::new("Save"),
            primary,
        ]
    }

    fn tx_chip(&self) -> Chip {
        match (self.tx_delta(), self.mode) {
            (Some(0), _) => Chip::new("[TX: 0 PKT]", Tone::Ok),
            (Some(n), Mode::Observe) => Chip::new(format!("[TX: {} PKT]", cz_kit::fit(&n.to_string(), 4)), Tone::Dim),
            (Some(n), Mode::Passive) => Chip::new(format!("[TX: {} PKT]", cz_kit::fit(&n.to_string(), 4)), Tone::Bad),
            (Some(n), Mode::Lease | Mode::Clone) => {
                Chip::new(format!("[TX: {} PKT]", cz_kit::fit(&n.to_string(), 4)), Tone::Warn)
            }
            (None, _) => Chip::new("[TX: --]", Tone::Dim),
        }
    }

    const VLAN_COLS: &'static [Col] = &[("Kind", 6, 46, false), ("Value", 56, 114, false), ("Detail", 174, 134, false)];
    const NEIGHBOR_COLS: &'static [Col] = &[("MAC", 6, 112, false), ("IP", 122, 92, false), ("Tag", 218, 90, false)];

    pub fn render(&self) -> Screen {
        let nav = &self.navs[self.vi()];
        let listening = match (self.capturing, self.gen) {
            (true, _) if self.mode == Mode::Observe => format!("Observing {} (link kept)…", self.iface),
            (true, _) => format!("Listening on {} (zero TX)…", self.iface),
            (false, 0) => "Starting…".into(),
            (false, _) => "Capture stopped".into(),
        };
        let empty = self.error.clone().unwrap_or(listening);
        let body = match self.view {
            View::Switch => {
                let kvs = self.switch_kvs();
                Body::Detail(Detail::windowed("LLDP / CDP neighbour", nav, &kvs).empty(empty))
            }
            View::Vlans => {
                let items = self.items();
                Body::Table(
                    Table::windowed(Self::VLAN_COLS, nav, |i| {
                        let it = &items[i];
                        Row::new([it.kind.to_string(), fit_px(&it.value, 114), fit_px(&it.detail, 134)]).tone(it.tone)
                    })
                    .header("Seen passively")
                    .empty(empty),
                )
            }
            View::Neighbors => {
                let header = match &self.clone_override {
                    Some(ov) => match &ov.lease {
                        Some(l) => format!(
                            "CLONED ..{}  {} gw {}",
                            mac_suffix(&ov.mac),
                            l.ip,
                            l.gateway.as_deref().unwrap_or("--")
                        ),
                        None => format!("CLONED ..{}  DHCPv4 check…", mac_suffix(&ov.mac)),
                    },
                    None => "Observed L2 endpoints".to_string(),
                };
                Body::Table(
                    Table::windowed(Self::NEIGHBOR_COLS, nav, |i| {
                        let ep = &self.endpoints[i];
                        let vlan_tag = ep.vlan.map(|v| format!("v{v}")).unwrap_or_default();
                        let tag = if vlan_tag.is_empty() {
                            ep.proto_tag()
                        } else {
                            format!("{vlan_tag} {}", ep.proto_tag())
                        };
                        let active = self.clone_override.as_ref().filter(|o| o.mac == ep.mac);
                        let row = Row::new([
                            ep.mac.clone(),
                            fit_px(ep.ip.as_deref().unwrap_or("--"), 92),
                            fit_px(&tag, 90),
                        ]);
                        if let Some(ov) = active {
                            let sub = match &ov.lease {
                                Some(l) => format!("OVERRIDE {}  gw {}", l.ip, l.gateway.as_deref().unwrap_or("--")),
                                None => "OVERRIDE requesting DHCPv4…".to_string(),
                            };
                            row.tone(Tone::Accent).badge("CLONED", Tone::Warn).sub(fit_px(&sub, 298))
                        } else {
                            let vlan_label = ep.vlan.map(|v| format!("VLAN {v}  ")).unwrap_or_default();
                            let desc = if !ep.name.is_empty() {
                                format!("{vlan_label}{}", ep.name)
                            } else {
                                format!("{vlan_label}{}  x{}", ep.proto_tag(), ep.packets)
                            };
                            row.sub(fit_px(&desc, 298))
                        }
                    })
                    .badge(254, 54)
                    .header(header)
                    .empty(empty),
                )
            }
            View::Health => {
                let kvs = self.health_kvs();
                let state = match (&self.mode, &self.clone_override) {
                    (Mode::Observe, _) => "OBSERVE".to_string(),
                    (Mode::Passive, _) => "SILENT".to_string(),
                    (Mode::Lease, _) => "LEASE".to_string(),
                    (Mode::Clone, Some(ov)) => format!("CLONED ..{}", mac_suffix(&ov.mac)),
                    (Mode::Clone, None) => "CLONED".to_string(),
                };
                Body::Detail(Detail::windowed(format!("{}  {state}", self.iface), nav, &kvs).key_w(96).empty(empty))
            }
        };
        let mode_chip = match (&self.mode, &self.clone_override) {
            (Mode::Clone, Some(ov)) => Chip::new(format!("[CLONED {}]", mac_suffix(&ov.mac)), Tone::Warn),
            (Mode::Clone, None) => Chip::new("[CLONED]", Tone::Warn),
            (Mode::Observe, _) => Chip::new("[OBSERVE]", Tone::Accent),
            (Mode::Passive, _) if self.passive => Chip::new("[PASSIVE]", Tone::Warn),
            (Mode::Passive, _) => Chip::new("[SILENT]", Tone::Ok),
            (Mode::Lease, _) => Chip::new("[LEASE]", Tone::Warn),
        };
        Screen {
            title: format!("< {} >", self.view.title()),
            chips: vec![mode_chip, self.tx_chip()],
            softkeys: self.softkeys(),
            busy: self.capturing,
            progress: String::new(),
            toast: self.toast.clone(),
            search_view: false,
            body,
            popup: None,
            keep_awake: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{parse_frame, parse_ip_link};
    use cz_runner::fixture::read_fixture;

    fn model() -> Model {
        let mut m = Model::new("eth0".into(), vec!["eth0".into(), "usb0".into()], false, 1_796_342_400);
        m.link_live = |_| false;
        let mut out = Vec::new();
        m.start(&mut out);
        assert_eq!(out[0], Effect::Guard { iface: "eth0".into(), on: true }, "guard before listening");
        assert!(matches!(out[1], Effect::Capture { gen: 1, .. }));
        m.apply(Msg::Guard(Ok(true)));
        let frames = read_fixture("jack/tshark_ek_passive.jsonl").unwrap().lines().filter_map(parse_frame).collect();
        m.apply(Msg::Frames { gen: 1, frames });
        m.apply(Msg::Link(parse_ip_link(&read_fixture("jack/ip_link_eth0.json").unwrap()).unwrap()));
        m
    }

    /// A link that carries traffic when the app opens.
    fn live_model() -> Model {
        let mut m = Model::new("eth0".into(), vec!["eth0".into(), "usb0".into()], false, 1_796_342_400);
        m.link_live = |i| i == "eth0";
        let mut out = Vec::new();
        m.start(&mut out);
        assert_eq!(
            out,
            [Effect::Capture { gen: 1, iface: "eth0".into() }, Effect::ActiveIface("eth0".into())],
            "a live link is not touched"
        );
        m
    }

    fn labels(m: &Model) -> Vec<String> {
        m.softkeys().into_iter().map(|k| k.label).collect()
    }

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    #[test]
    fn switch_view() {
        let m = model();
        let s = m.render();
        assert_eq!(s.title, "< Switch & Port >");
        let t = s.text();
        for want in ["System: core-sw1.corp.lan", "Port ID: Gi1/0/24", "Mgmt IP: 10.0.20.2", "Native VLAN: 20", "Voice VLAN: 120"] {
            assert!(t.contains(want), "{want}\n{t}");
        }
        let mut m = m;
        press(&mut m, DeckKey::PageDown);
        press(&mut m, DeckKey::PageDown);
        assert!(m.render().text().contains("VTP domain: CORP"), "{}", m.render().text());
        assert!(m.items().iter().any(|i| i.detail == "native (LLDP+CDP)"));
    }

    #[test]
    fn vlans_subnets_and_hub() {
        let mut m = model();
        press(&mut m, DeckKey::Right);
        let items = m.items();
        let has = |k: &str, v: &str| items.iter().any(|i| i.kind == k && i.value.starts_with(v));
        assert!(has("VLAN", "20 DATA") && has("VLAN", "120") && has("VLAN", "30"), "{items:?}");
        assert!(has("STP", "root 24576.20"));
        assert!(has("SUBNET", "10.0.20.0/24") && has("GW", "10.0.20.1") && has("DHCP", "10.0.20.1"));
        assert!(items.iter().any(|i| i.kind == "SUBNET" && i.detail.contains("v30")), "{items:?}");
        assert_eq!(labels(&m), ["Close", "ToHub", "Lease", "Save", "Listen"]);
        let out = press(&mut m, DeckKey::Soft(1));
        let [Effect::Publish(ts)] = &out[..] else { panic!("{out:?}") };
        assert_eq!((ts[0].kind, ts[0].value.as_str(), ts[0].label.as_str()), (Kind::Cidr, "10.0.20.0/24", "DHCP subnet"));
        assert!(ts.iter().any(|t| t.label == "Default GW" && t.value == "10.0.20.1"));
        assert!(ts.iter().any(|t| t.kind == Kind::Fqdn && t.value == "core-sw1.corp.lan"));
        assert!(ts.iter().all(|t| t.source == APP));
        assert_eq!(m.render().toast, format!("Hub: {} targets", ts.len()));
    }

    #[test]
    fn dot1x_and_zero_tx() {
        let mut m = model();
        press(&mut m, DeckKey::Left);
        assert_eq!(m.view, View::Health);
        assert_eq!(m.dot1x().1, Tone::Bad, "{:?}", m.dot1x());
        assert_eq!(m.render().chips[0].text, "[SILENT]");
        assert_eq!(m.render().chips[1].text, "[TX: --]");
        let c = Counters { tx_packets: 1000, rx_packets: 50, rx_multicast: 10 };
        m.apply(Msg::Counters { t: 100.0, c });
        m.apply(Msg::Counters { t: 101.0, c: Counters { rx_packets: 70, rx_multicast: 14, ..c } });
        let s = m.render();
        assert_eq!(s.chips[1].text, "[TX: 0 PKT]");
        assert_eq!(s.chips[1].tone, Tone::Ok);
        assert!(s.text().contains("RX pkts: 20.0/s"), "{}", s.text());
        assert!(s.text().contains("TX guard: on"), "{}", s.text());
        m.apply(Msg::Counters { t: 102.0, c: Counters { tx_packets: 1003, ..c } });
        assert_eq!(m.render().chips[1].tone, Tone::Bad, "any TX in passive mode is an alarm");
    }

    fn silent() -> Model {
        let mut m = Model::new("eth0".into(), vec![], false, 0);
        m.link_live = |_| false;
        m.start(&mut Vec::new());
        m.apply(Msg::Guard(Ok(true)));
        m
    }

    fn seconds(m: &mut Model, n: u32, carrier: bool) -> Vec<Effect> {
        let mut out = Vec::new();
        for _ in 0..n {
            let t = m.clock + 1.0;
            out.extend(m.apply(Msg::Counters { t, c: Counters::default() }));
            out.extend(m.apply(Msg::Carrier(carrier)));
        }
        out
    }

    #[test]
    fn open_port_after_quiet_minute() {
        let mut m = silent();
        assert_eq!(m.dot1x(), ("Listening… 0s".to_string(), Tone::Dim));
        // The first two ticks tell the carrier and the time.
        seconds(&mut m, 60, true);
        assert_eq!(m.dot1x(), ("Listening… 59s".to_string(), Tone::Dim));
        seconds(&mut m, 1, true);
        let open = ("Open drop (no EAPOL 60s)".to_string(), Tone::Ok);
        assert_eq!(m.dot1x(), open);
        m.apply(Msg::CaptureExited { gen: 1, error: None });
        seconds(&mut m, 5, true);
        assert_eq!((m.dot1x(), m.capturing), (open, false), "the end of the capture changes nothing");
        seconds(&mut m, 1, false);
        assert_eq!(m.dot1x().0, "No cable");
        seconds(&mut m, 1, true);
        assert_eq!(m.dot1x(), ("Listening… 0s".to_string(), Tone::Dim));
    }

    #[test]
    fn a_port_is_not_called_open_without_a_whole_quiet_minute() {
        let mut m = silent();
        seconds(&mut m, 200, false);
        assert_eq!(m.dot1x(), ("No cable".to_string(), Tone::Dim));

        let mut m = silent();
        seconds(&mut m, 30, true);
        m.apply(Msg::CaptureExited { gen: 1, error: Some("tshark: not installed".into()) });
        seconds(&mut m, 200, true);
        assert_eq!(m.dot1x(), ("Not known, stopped at 29s of 60s".to_string(), Tone::Dim));

        let mut m = silent();
        seconds(&mut m, 5, true);
        m.apply(Msg::Counters { t: m.clock + 3600.0, c: Counters::default() });
        assert_eq!(m.dot1x().0, "Listening… 6s");
    }

    #[test]
    fn the_link_row_follows_the_cable() {
        let mut m = silent();
        let link = |m: &Model| m.health_kvs().into_iter().find(|k| k.key == "Link").map(|k| (k.value, k.tone)).unwrap();
        m.apply(Msg::Link(crate::parse::IpLink { name: "eth0".into(), operstate: "DOWN".into(), ..Default::default() }));
        assert_eq!(link(&m), ("No carrier".into(), Tone::Bad));
        m.apply(Msg::Carrier(true));
        assert_eq!(link(&m), ("Up".into(), Tone::Ok), "without the old state of the interface");
        m.apply(Msg::Speed("1G FULL".into()));
        assert_eq!(link(&m), ("1G FULL".into(), Tone::Ok));
        m.apply(Msg::Carrier(false));
        assert_eq!(link(&m), ("No carrier".into(), Tone::Bad), "the speed is the last one");
    }

    #[test]
    fn a_cable_that_goes_in_late_gets_its_whole_minute() {
        let mut m = silent();
        seconds(&mut m, 40, false);
        seconds(&mut m, 25, true);
        let out = m.apply(Msg::CaptureExited { gen: 1, error: None });
        assert_eq!(out, [Effect::CaptureMore { gen: 2, iface: "eth0".into() }]);
        assert_eq!(m.dot1x().0, "Listening… 24s");
        assert!(m.apply(Msg::CaptureExited { gen: 2, error: None }).is_empty(), "one that ends at once is not repeated");

        let mut m = silent();
        seconds(&mut m, 40, false);
        seconds(&mut m, 25, true);
        m.apply(Msg::CaptureExited { gen: 1, error: None });
        seconds(&mut m, 36, true);
        assert_eq!(m.dot1x().1, Tone::Ok);
    }

    #[test]
    fn a_stopped_capture_can_be_started_again_from_every_view() {
        for view in View::ALL {
            for k in [DeckKey::Enter, DeckKey::Soft(4)] {
                let mut m = silent();
                m.view = view;
                let busy = press(&mut m, k);
                assert!(busy.is_empty(), "{view:?} {k:?}: {busy:?}");
                m.apply(Msg::CaptureExited { gen: 1, error: None });
                let sk = &m.softkeys()[4];
                assert!(sk.label == "Listen" && sk.usable(), "{view:?}: {}", sk.label);
                assert_eq!(press(&mut m, k), [Effect::Capture { gen: 2, iface: "eth0".into() }], "{view:?} {k:?}");
                assert!(m.toast.is_empty(), "{}", m.toast);
            }
        }
        let mut m = model();
        m.view = View::Neighbors;
        m.apply(Msg::CaptureExited { gen: 1, error: None });
        assert_eq!(m.softkeys()[4].label, "Clone");
        m.passive = true;
        assert!(m.softkeys()[4].label == "Listen" && m.softkeys()[4].usable());
    }

    #[test]
    fn the_cursor_stays_on_its_network_while_others_arrive() {
        let mut m = silent();
        m.view = View::Vlans;
        let arp = |ip: &str| Frame { t: 1.0, arp: Some((ip.into(), "00:50:56:aa:30:07".into())), ..Default::default() };
        m.apply(Msg::Frames { gen: 1, frames: vec![arp("10.0.1.5"), arp("10.0.9.5")] });
        press(&mut m, DeckKey::Down);
        let at = |m: &Model| m.navs[1].selected(&m.items()).unwrap().value.clone();
        assert_eq!(at(&m), "10.0.9.0/24");
        // LLDP, STP, tags and DHCP all go above the ARP networks.
        let frames = read_fixture("jack/tshark_ek_passive.jsonl").unwrap().lines().filter_map(parse_frame).collect();
        m.apply(Msg::Frames { gen: 1, frames });
        m.apply(Msg::Frames { gen: 1, frames: vec![arp("10.0.9.6"), arp("10.0.0.7")] });
        assert!(m.navs[1].sel > 5, "{}", m.navs[1].sel);
        assert_eq!(at(&m), "10.0.9.0/24");
        assert!(m.render().text().contains("ARP 2 hosts"));

        // A VLAN keeps the cursor when its name arrives.
        let mut m = silent();
        m.view = View::Vlans;
        let tag = |vlan| Frame { t: 1.0, vlan: Some(vlan), ..Default::default() };
        m.apply(Msg::Frames { gen: 1, frames: vec![tag(7), tag(20)] });
        press(&mut m, DeckKey::Down);
        assert_eq!(at(&m), "20");
        let lldp = Neighbor { proto: "LLDP", native_vlan: Some(20), vlan_name: "DATA".into(), ..Default::default() };
        m.apply(Msg::Frames { gen: 1, frames: vec![Frame { t: 2.0, lldp: Some(lldp), ..Default::default() }, tag(3)] });
        assert_eq!(at(&m), "20 DATA");
        press(&mut m, DeckKey::Home);
        m.apply(Msg::Frames { gen: 1, frames: vec![tag(1)] });
        assert_eq!(m.navs[1].sel, 0);
    }

    #[test]
    fn a_failure_is_named_once_and_whole() {
        let mut m = model();
        m.apply(Msg::Guard(Err("cz-jack-guard: reserved interface".into())));
        assert_eq!(m.toast, "Guard: reserved interface");
        m.apply(Msg::Lease(Err("sudoers rule missing".into())));
        assert_eq!(m.toast, "Lease: sudoers rule missing");
    }

    #[test]
    fn lease_mode_and_passive() {
        let mut m = model();
        assert_eq!(labels(&m), ["Close", "Iface", "Lease", "Save", "Listen"]);
        let out = press(&mut m, DeckKey::Soft(2));
        assert_eq!(out, vec![Effect::Lease { iface: "eth0".into() }]);
        m.apply(Msg::Lease(Ok("10.0.20.77".into())));
        assert_eq!(m.render().toast, "Lease 10.0.20.77");
        assert!(m.render().softkeys[2].active);
        assert_eq!(m.render().softkeys[4].label, "Isolate");
        // The primary key and the toggle both end the lease.
        for k in [DeckKey::Soft(4), DeckKey::Soft(2)] {
            let out = press(&mut m, k);
            assert_eq!(out, vec![Effect::Guard { iface: "eth0".into(), on: true }]);
            assert_eq!((m.mode, m.active_lease_ip()), (Mode::Passive, None));
            press(&mut m, DeckKey::Soft(2));
        }

        let mut m = model();
        m.passive = true;
        assert!(press(&mut m, DeckKey::Soft(2)).is_empty());
        assert!(m.render().softkeys[2].locked);
        assert_eq!(m.render().toast, "Passive: lease locked");
        assert_eq!(m.render().chips[0].text, "[PASSIVE]");
    }

    #[test]
    fn iface_switch_and_exit_restore_guard() {
        let mut m = model();
        press(&mut m, DeckKey::Right);
        assert_eq!(m.view, View::Vlans);
        press(&mut m, DeckKey::Left);
        let out = press(&mut m, DeckKey::Soft(1));
        assert_eq!(out[0], Effect::StopCapture);
        assert_eq!(out[1], Effect::Guard { iface: "eth0".into(), on: false });
        assert_eq!(out[2], Effect::Guard { iface: "usb0".into(), on: true });
        assert!(matches!(&out[3], Effect::Capture { iface, gen: 2 } if iface == "usb0"));
        assert!(m.items().is_empty(), "facts are per interface");
        // Old capture's frames are ignored.
        let frames = read_fixture("jack/tshark_ek_passive.jsonl").unwrap().lines().filter_map(parse_frame).collect();
        m.apply(Msg::Frames { gen: 1, frames });
        assert!(m.items().is_empty());
        m.apply(Msg::Guard(Ok(true)));
        let out = press(&mut m, DeckKey::Esc);
        assert_eq!(out, vec![Effect::StopCapture, Effect::Guard { iface: "usb0".into(), on: false }, Effect::Quit]);

        // A lease has a DHCP client to stop, with or without a guard before it.
        for k in [DeckKey::Soft(1), DeckKey::Soft(0), DeckKey::Esc] {
            let mut m = model();
            press(&mut m, DeckKey::Soft(2));
            assert_eq!(press(&mut m, k)[1], Effect::Guard { iface: "eth0".into(), on: false });
        }
    }

    #[test]
    fn a_live_link_is_observed_until_isolated() {
        let mut m = live_model();
        let c = Counters { tx_packets: 1000, ..Default::default() };
        m.apply(Msg::Counters { t: 1.0, c });
        m.apply(Msg::Counters { t: 2.0, c: Counters { tx_packets: 1003, ..c } });
        let s = m.render();
        assert_eq!((s.chips[0].text.as_str(), s.chips[1].tone), ("[OBSERVE]", Tone::Dim), "its own traffic is no alarm");
        assert!(s.text().contains("Observing eth0"), "{}", s.text());
        assert_eq!(labels(&m), ["Close", "Iface", "Lease", "Save", "Isolate"]);
        m.passive = true;
        assert_eq!(m.render().chips[0].text, "[OBSERVE]");
        assert!(m.softkeys()[4].usable(), "going silent is never locked");

        // Leaving without isolating leaves the link alone.
        assert_eq!(press(&mut m, DeckKey::Esc), [Effect::StopCapture, Effect::Quit]);

        assert_eq!(press(&mut m, DeckKey::Soft(4)), [Effect::Guard { iface: "eth0".into(), on: true }]);
        m.apply(Msg::Guard(Ok(true)));
        assert_eq!((m.mode, m.guard), (Mode::Passive, Some(true)));
        assert_eq!(press(&mut m, DeckKey::Soft(0))[1], Effect::Guard { iface: "eth0".into(), on: false });
    }

    #[test]
    fn a_refused_isolation_is_not_called_passive() {
        for refused in [Ok(false), Err("reserved interface".to_string())] {
            let mut m = live_model();
            press(&mut m, DeckKey::Soft(4));
            m.apply(Msg::Guard(refused));
            assert_eq!(m.mode, Mode::Observe);
            assert_eq!(m.render().chips[0].text, "[OBSERVE]");
            assert!(!m.toast.is_empty());
            assert_eq!(m.softkeys()[4].label, "Isolate", "can be tried again");
            // The helper may have stopped halfway.
            assert_eq!(press(&mut m, DeckKey::Esc)[1], Effect::Guard { iface: "eth0".into(), on: false });
        }
    }

    #[test]
    fn each_interface_is_judged_on_its_own() {
        let mut m = live_model();
        let out = press(&mut m, DeckKey::Soft(1));
        assert_eq!(out[0], Effect::StopCapture);
        assert_eq!(out[1], Effect::Guard { iface: "usb0".into(), on: true }, "eth0 needs no release");
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(!out.iter().any(|e| matches!(e, Effect::Guard { on: true, .. })), "{out:?}");
        assert_eq!(m.mode, Mode::Observe);
    }

    #[test]
    fn plugging_in_after_the_capture_ended_listens_again() {
        let mut m = model();
        m.apply(Msg::Carrier(false));
        assert!(m.apply(Msg::Carrier(true)).is_empty(), "still listening");
        m.apply(Msg::CaptureExited { gen: 1, error: None });
        assert!(m.apply(Msg::Carrier(true)).is_empty(), "nothing was plugged in");
        m.apply(Msg::Carrier(false));
        assert_eq!(m.apply(Msg::Carrier(true)), [Effect::Capture { gen: 2, iface: "eth0".into() }]);
        assert_eq!(m.guard, Some(true), "the port stays isolated");

        m.apply(Msg::CaptureExited { gen: 2, error: None });
        assert!(m.softkeys()[4].usable());
        assert_eq!(press(&mut m, DeckKey::Soft(4)), [Effect::Capture { gen: 3, iface: "eth0".into() }]);
    }

    #[test]
    fn save_summary() {
        let mut m = model();
        let out = press(&mut m, DeckKey::Soft(3));
        let [Effect::Save { name, json }] = &out[..] else { panic!() };
        assert!(name.starts_with("jack_eth0_20261204-"));
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(v["lldp"]["port_id"], "Gi1/0/24");
        assert!(v["eapol_8021x"].as_str().unwrap().starts_with("Required"));
        assert_eq!(v["permaddr"], "52:54:00:f6:8a:7a");
        assert!(!v["endpoints"].as_array().unwrap().is_empty());
    }

    #[test]
    fn neighbor_dedup_preserves_vlan_and_filters_self() {
        let mut m = Model::new("eth0".into(), vec!["eth0".into()], false, 1_796_342_400);
        m.link_live = |_| false;
        m.apply(Msg::Permaddr("52:54:00:f6:8a:7a".into()));
        let mut out = Vec::new();
        m.start(&mut out);
        let mk_frame = |t, src: &str, vlan, arp: Option<(&str, &str)>, lldp: bool| Frame {
            t,
            src_mac: src.into(),
            dst_mac: "ff:ff:ff:ff:ff:ff".into(),
            vlan,
            arp: arp.map(|(ip, mac)| (ip.into(), mac.into())),
            lldp: lldp.then(|| crate::parse::Neighbor {
                proto: "LLDP",
                name: "sw-a".into(),
                native_vlan: Some(20),
                ..Default::default()
            }),
            ..Default::default()
        };
        m.apply(Msg::Frames {
            gen: 1,
            frames: vec![
                // Multicast source ignored.
                mk_frame(1.0, "01:80:c2:00:00:0e", None, None, false),
                // Own permaddr ignored.
                mk_frame(2.0, "52:54:00:f6:8a:7a", None, Some(("10.0.20.99", "52:54:00:f6:8a:7a")), false),
                // Tagged ARP probe with 0.0.0.0 stores MAC + VLAN 30.
                mk_frame(3.0, "00:50:56:AA:30:07", Some(30), Some(("0.0.0.0", "00:50:56:AA:30:07")), false),
                // Untagged ARP from same host (hyphen format) fills IP and keeps VLAN 30.
                mk_frame(4.0, "00-50-56-aa-30-07", None, Some(("10.0.30.7", "00-50-56-aa-30-07")), false),
                // LLDP frame from same MAC merges protocol tag and name.
                mk_frame(5.0, "00:50:56:aa:30:07", None, None, true),
            ],
        });
        assert_eq!(m.endpoints.len(), 1, "{:?}", m.endpoints);
        let ep = &m.endpoints[0];
        assert_eq!(ep.mac, "00:50:56:aa:30:07");
        assert_eq!(ep.ip.as_deref(), Some("10.0.30.7"));
        assert_eq!(ep.vlan, Some(30));
        assert_eq!(ep.protos, vec!["ARP", "LLDP"]);
        assert_eq!(ep.name, "sw-a");
        assert_eq!(ep.packets, 3);
    }

    #[test]
    fn clone_softkey_passive_lock_and_restore_tracking() {
        let mut m = model();
        // Switch -> Vlans -> Neighbors
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Right);
        assert_eq!(m.view, View::Neighbors);
        assert_eq!(m.permaddr.as_deref(), Some("52:54:00:f6:8a:7a"));
        assert_eq!(m.softkeys()[4].label, "Clone");

        m.passive = true;
        let sk = &m.softkeys()[4];
        assert!(sk.locked && !sk.usable());
        assert!(press(&mut m, DeckKey::Soft(4)).is_empty());
        assert_eq!(m.mode, Mode::Passive);
        assert_eq!(m.render().toast, "Passive: clone locked");

        m.passive = false;
        let idx = m.endpoints.iter().position(|e| e.mac == "00:50:56:aa:30:07").unwrap();
        for _ in 0..idx {
            press(&mut m, DeckKey::Down);
        }
        let out = press(&mut m, DeckKey::Soft(4));
        assert_eq!(out, vec![Effect::Clone { iface: "eth0".into(), mac: "00:50:56:aa:30:07".into() }]);
        assert_eq!(m.mode, Mode::Clone);
        assert_eq!(m.render().chips[0].text, "[CLONED aa:30:07]");
        assert_eq!(m.softkeys()[4].label, "Restore");

        // Even if Passive turns on mid-clone, [Restore] remains usable.
        m.passive = true;
        assert!(m.softkeys()[4].usable());

        let fx = m.apply(Msg::CloneLease(Ok(LeaseInfo {
            ip: "10.0.20.77".into(),
            prefix: None,
            gateway: None,
        })));
        let [Effect::Publish(ts)] = &fx[..] else { panic!("{fx:?}") };
        assert_eq!(ts[0].value, "10.0.20.1");
        assert_eq!(ts[0].kind, Kind::Ip);
        assert!(ts.iter().any(|t| t.value == "10.0.20.77" && t.kind == Kind::Ip));
        assert!(ts.iter().any(|t| t.value == "10.0.20.0/24" && t.kind == Kind::Cidr));
        assert!(ts.iter().any(|t| t.value == "00:50:56:aa:30:07" && t.kind == Kind::Mac));
        let screen = m.render();
        assert!(screen.text().contains("CLONED"), "{}", screen.text());
        assert!(screen.text().contains("OVERRIDE 10.0.20.77"), "{}", screen.text());

        let out = press(&mut m, DeckKey::Soft(4));
        assert_eq!(
            out,
            vec![Effect::Restore {
                iface: "eth0".into(),
                permaddr: Some("52:54:00:f6:8a:7a".into()),
            }]
        );
        assert_eq!(m.mode, Mode::Passive);
        assert!(m.clone_override.is_none());
        assert_eq!(m.link.as_ref().unwrap().mac, "52:54:00:f6:8a:7a");

        m.passive = false;
        press(&mut m, DeckKey::Soft(4));
        let out = press(&mut m, DeckKey::Esc);
        assert_eq!(out, vec![Effect::StopCapture, Effect::Guard { iface: "eth0".into(), on: false }, Effect::Quit]);

        let mut m = model();
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Soft(4));
        press(&mut m, DeckKey::Right);
        assert_eq!(press(&mut m, DeckKey::Soft(1))[1], Effect::Guard { iface: "eth0".into(), on: false });
    }
}
