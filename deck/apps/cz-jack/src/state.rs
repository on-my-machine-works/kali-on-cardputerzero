//! cz-jack state: everything a switch port reveals to a silent listener, the
//! zero-TX guard, and the explicit (stealth-locked) DHCP lease mode.

use std::collections::BTreeMap;

use cz_hub::{Kind, Target};
use cz_kit::geometry::{fit, fit_px};
use cz_kit::keys::DeckKey;
use cz_kit::screen::{Body, Col, Detail, Screen, Table};
use cz_kit::{Chip, Kv, ListNav, Row, Softkey, Tone};
use serde::Serialize;

use crate::parse::{mask_prefix, Dhcp, Frame, IpLink, Neighbor, Stp};

pub const APP: &str = "cz-jack";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Jack Profiler";
/// How long a port must stay silent on EAPOL before it is called open.
pub const EAPOL_WAIT_S: f64 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Switch,
    Vlans,
    Health,
}

impl View {
    pub const ALL: [View; 3] = [View::Switch, View::Vlans, View::Health];

    pub fn title(self) -> &'static str {
        match self {
            View::Switch => "Switch & Port",
            View::Vlans => "VLANs & Subnets",
            View::Health => "802.1X & Link",
        }
    }

    fn step(self, d: i32) -> View {
        let i = Self::ALL.iter().position(|v| *v == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(3) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Mode {
    Passive,
    Lease,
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
    StopCapture,
    Lease { iface: String },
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
    Guard(Result<bool, String>),
    Lease(Result<String, String>),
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

#[derive(Serialize)]
struct Report<'a> {
    app: &'static str,
    iface: &'a str,
    generated_at: String,
    mode: Mode,
    tx_packets_since_start: Option<u64>,
    lldp: Option<&'a Neighbor>,
    cdp: Option<&'a Neighbor>,
    stp: Option<&'a Stp>,
    items: Vec<Item>,
    dhcp: Vec<&'a Dhcp>,
    eapol_8021x: String,
}

pub struct Model {
    pub iface: String,
    pub ifaces: Vec<String>,
    pub view: View,
    pub mode: Mode,
    pub stealth: bool,
    pub toast: String,
    pub now_unix: u64,
    pub capturing: bool,
    pub error: Option<String>,
    /// Some(true) guard active, Some(false) could not be applied.
    pub guard: Option<bool>,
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
    start_t: Option<f64>,
    clock: f64,
    tx0: Option<u64>,
    tx_now: Option<u64>,
    last: Option<(f64, Counters)>,
    rx_rate: Option<f64>,
    mc_rate: Option<f64>,
    lease_ip: Option<String>,
    navs: [ListNav; 3],
}

impl Model {
    pub fn new(iface: String, ifaces: Vec<String>, stealth: bool, now_unix: u64) -> Self {
        Self {
            iface,
            ifaces,
            view: View::Switch,
            mode: Mode::Passive,
            stealth,
            toast: String::new(),
            now_unix,
            capturing: false,
            error: None,
            guard: None,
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
            start_t: None,
            clock: 0.0,
            tx0: None,
            tx_now: None,
            last: None,
            rx_rate: None,
            mc_rate: None,
            lease_ip: None,
            navs: [ListNav::detail(), ListNav::compact_table(), ListNav::detail()],
        }
    }

    fn vi(&self) -> usize {
        View::ALL.iter().position(|v| *v == self.view).unwrap_or(0)
    }

    /// Guard the interface, then listen. Nothing is sent.
    pub fn start(&mut self, out: &mut Vec<Effect>) {
        self.gen += 1;
        self.capturing = true;
        self.error = None;
        self.tx0 = None;
        self.start_t = None;
        out.push(Effect::Guard { iface: self.iface.clone(), on: true });
        out.push(Effect::Capture { gen: self.gen, iface: self.iface.clone() });
        out.push(Effect::ActiveIface(self.iface.clone()));
    }

    fn forget(&mut self) {
        self.link = None;
        self.speed.clear();
        self.lldp = None;
        self.cdp = None;
        self.stp = None;
        self.vlans.clear();
        self.arp.clear();
        self.dhcp.clear();
        self.eapol = None;
        self.last = None;
        self.rx_rate = None;
        self.mc_rate = None;
        self.tx_now = None;
        self.lease_ip = None;
        self.navs = [ListNav::detail(), ListNav::compact_table(), ListNav::detail()];
    }

    /// TX packets since listening started (None until sysfs was read twice).
    pub fn tx_delta(&self) -> Option<u64> {
        Some(self.tx_now?.saturating_sub(self.tx0?))
    }

    fn observed_s(&self) -> f64 {
        self.start_t.map(|s| self.clock - s).unwrap_or(0.0)
    }

    pub fn dot1x(&self) -> (String, Tone) {
        match self.eapol {
            Some((v, true, _)) => (format!("Required (EAP Request, v{v})"), Tone::Bad),
            Some((v, false, n)) => (format!("EAPOL seen v{v} ×{n}"), Tone::Warn),
            None if self.observed_s() >= EAPOL_WAIT_S => ("Open drop (no EAPOL 60s)".into(), Tone::Ok),
            None => (format!("Listening… {:.0}s", self.observed_s()), Tone::Dim),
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
        if self.start_t.is_none() {
            self.start_t = Some(f.t);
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
        let link = match &self.link {
            Some(l) if !l.lower_up => ("No carrier".to_string(), Tone::Bad),
            Some(_) if !self.speed.is_empty() => (self.speed.clone(), Tone::Ok),
            Some(l) => (format!("Up ({})", l.operstate), Tone::Ok),
            None => ("?".into(), Tone::Dim),
        };
        v.push(Kv::new("Link", link.0).tone(link.1));
        if let Some(l) = &self.link {
            v.push(Kv::new("MAC", l.mac.clone()));
            v.push(Kv::new("MTU", l.mtu.to_string()));
        }
        let rate = |r: Option<f64>| r.map(|x| format!("{x:.1}/s")).unwrap_or_else(|| "--".into());
        v.push(Kv::new("RX pkts", rate(self.rx_rate)));
        v.push(Kv::new("RX bcast+mc", rate(self.mc_rate)));
        let (tx, tone) = match (self.tx_delta(), self.mode) {
            (Some(0), _) => ("0 packets".to_string(), Tone::Ok),
            (Some(n), Mode::Passive) => (format!("{n} packets!"), Tone::Bad),
            (Some(n), Mode::Lease) => (format!("{n} packets (lease)"), Tone::Warn),
            (None, _) => ("--".to_string(), Tone::Dim),
        };
        v.push(Kv::new("TX since start", tx).tone(tone));
        v.push(Kv::new("Mode", if self.mode == Mode::Passive { "Passive listen" } else { "DHCP lease" }));
        let g = match self.guard {
            Some(true) => ("on: no IPv6 RS/DAD, no DHCP".to_string(), Tone::Ok),
            Some(false) if self.iface.starts_with("wl") => ("Wi-Fi STA: kept associated".to_string(), Tone::Dim),
            Some(false) => ("OFF: helper unavailable".to_string(), Tone::Warn),
            None if self.mode == Mode::Lease => ("off (lease)".to_string(), Tone::Dim),
            None => ("…".to_string(), Tone::Dim),
        };
        v.push(Kv::new("TX guard", g.0).tone(g.1));
        if let Some(ip) = &self.lease_ip {
            v.push(Kv::new("Lease IP", ip.clone()).tone(Tone::Accent));
        }
        v
    }

    fn view_len(&self, view: View) -> usize {
        match view {
            View::Switch => self.switch_kvs().len(),
            View::Vlans => self.items().len(),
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
            DeckKey::Up => {
                self.navs[i].up();
            }
            DeckKey::Down => {
                self.navs[i].down();
            }
            DeckKey::PageUp => {
                self.navs[i].page_up();
            }
            DeckKey::PageDown => {
                self.navs[i].page_down();
            }
            DeckKey::Left => self.view = self.view.step(-1),
            DeckKey::Right => self.view = self.view.step(1),
            DeckKey::Enter if self.view == View::Vlans => {
                let items = self.items();
                match self.navs[1].selected(&items).and_then(|x| x.target.clone()) {
                    Some(t) => {
                        self.toast = format!("Hub: {}", t.value);
                        out.push(Effect::Publish(vec![t]));
                    }
                    None => self.toast = "Nothing to share".into(),
                }
            }
            DeckKey::Esc => {
                out.push(Effect::StopCapture);
                if self.mode == Mode::Lease || self.guard == Some(true) {
                    out.push(Effect::Guard { iface: self.iface.clone(), on: false });
                }
                out.push(Effect::Quit);
            }
            DeckKey::Soft(0) => {
                let sk = &self.softkeys()[0];
                if sk.locked {
                    self.toast = "Stealth: lease locked".into();
                } else {
                    self.toggle_mode(out);
                }
            }
            DeckKey::Soft(1) => self.next_iface(out),
            DeckKey::Soft(2) => self.view = self.view.step(1),
            DeckKey::Soft(3) => {
                let ts = self.hub_targets();
                if ts.is_empty() {
                    self.toast = "Nothing found yet".into();
                } else {
                    self.toast = format!("Hub: {} targets", ts.len());
                    out.push(Effect::Publish(ts));
                }
            }
            DeckKey::Soft(4) => self.save(out),
            _ => return false,
        }
        true
    }

    fn toggle_mode(&mut self, out: &mut Vec<Effect>) {
        match self.mode {
            Mode::Passive => {
                self.mode = Mode::Lease;
                self.guard = None;
                out.push(Effect::Lease { iface: self.iface.clone() });
                self.toast = "Requesting lease…".into();
            }
            Mode::Lease => {
                self.mode = Mode::Passive;
                self.tx0 = None;
                self.lease_ip = None;
                out.push(Effect::Guard { iface: self.iface.clone(), on: true });
                self.toast = "Passive".into();
            }
        }
    }

    fn next_iface(&mut self, out: &mut Vec<Effect>) {
        if self.ifaces.len() < 2 {
            self.toast = format!("Only {}", self.iface);
            return;
        }
        out.push(Effect::StopCapture);
        if self.mode == Mode::Lease || self.guard == Some(true) {
            out.push(Effect::Guard { iface: self.iface.clone(), on: false });
        }
        let i = self.ifaces.iter().position(|x| *x == self.iface).map(|i| i + 1).unwrap_or(0) % self.ifaces.len();
        self.iface = self.ifaces[i].clone();
        self.mode = Mode::Passive;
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
            tx_packets_since_start: self.tx_delta(),
            lldp: self.lldp.as_ref().map(|x| &x.0),
            cdp: self.cdp.as_ref().map(|x| &x.0),
            stp: self.stp.as_ref().map(|x| &x.0),
            items: self.items(),
            dhcp: self.dhcp.iter().collect(),
            eapol_8021x: self.dot1x().0,
        };
        let json = serde_json::to_string_pretty(&r).unwrap_or_default();
        out.push(Effect::Save { name: format!("jack_{}_{}", self.iface, cz_kit::system::stamp(self.now_unix)), json });
    }

    pub fn apply(&mut self, m: Msg) {
        match m {
            Msg::Frames { gen, frames } if gen == self.gen => {
                for f in &frames {
                    self.ingest(f);
                }
            }
            Msg::CaptureExited { gen, error } if gen == self.gen => {
                self.capturing = false;
                if error.is_some() {
                    self.error = error;
                }
            }
            Msg::Link(l) if l.name == self.iface || self.link.is_none() => self.link = Some(l),
            Msg::Speed(s) => self.speed = s,
            Msg::Counters { t, c } => {
                if self.tx0.is_none() {
                    self.tx0 = Some(c.tx_packets);
                }
                self.tx_now = Some(c.tx_packets);
                if let Some((t0, c0)) = self.last {
                    let dt = t - t0;
                    if dt > 0.2 {
                        self.rx_rate = Some(c.rx_packets.saturating_sub(c0.rx_packets) as f64 / dt);
                        self.mc_rate = Some(c.rx_multicast.saturating_sub(c0.rx_multicast) as f64 / dt);
                    }
                }
                self.last = Some((t, c));
                if self.start_t.is_none() {
                    self.start_t = Some(t);
                }
                if t > self.clock {
                    self.clock = t;
                }
            }
            Msg::Guard(r) => {
                if self.mode == Mode::Passive {
                    self.guard = Some(matches!(r, Ok(true)));
                    if let Err(e) = r {
                        self.toast = fit(&format!("Guard: {e}"), 17);
                    }
                }
            }
            Msg::Lease(r) => match r {
                Ok(ip) => {
                    self.toast = format!("Lease {ip}");
                    self.lease_ip = Some(ip);
                }
                Err(e) => self.toast = fit(&format!("Lease: {e}"), 17),
            },
            Msg::Saved(r) => {
                self.toast = match r {
                    Ok(p) => format!("Saved {}", p.rsplit('/').next().unwrap_or(&p)),
                    Err(e) => cz_kit::system::save_error("Save", &e, 17),
                }
            }
            _ => {}
        }
        self.sync_navs();
    }

    /// Brief softkeys: `[4] Mode | [5] Iface | [6] Tab | [7] ToHub | [8] Save`.
    pub fn softkeys(&self) -> Vec<Softkey> {
        let mode_label = if self.mode == Mode::Passive { "Lease" } else { "Passive" };
        vec![
            Softkey::probe(mode_label, self.stealth && self.mode == Mode::Passive).active(self.mode == Mode::Lease),
            Softkey::new("Iface"),
            Softkey::new("Tab"),
            Softkey::new("ToHub"),
            Softkey::new("Save"),
        ]
    }

    fn tx_chip(&self) -> Chip {
        match (self.tx_delta(), self.mode) {
            (Some(0), _) => Chip::new("[TX: 0 PKT]", Tone::Ok),
            (Some(n), Mode::Passive) => Chip::new(format!("[TX: {} PKT]", cz_kit::fit(&n.to_string(), 4)), Tone::Bad),
            (Some(n), Mode::Lease) => Chip::new(format!("[TX: {} PKT]", cz_kit::fit(&n.to_string(), 4)), Tone::Warn),
            (None, _) => Chip::new("[TX: --]", Tone::Dim),
        }
    }

    const VLAN_COLS: &'static [Col] = &[("Kind", 6, 46, false), ("Value", 56, 114, false), ("Detail", 174, 134, false)];

    pub fn render(&self) -> Screen {
        let nav = &self.navs[self.vi()];
        let listening = match (self.capturing, self.gen) {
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
                    .header("Seen passively   Enter/[7] ToHub: share")
                    .empty(empty),
                )
            }
            View::Health => {
                let kvs = self.health_kvs();
                Body::Detail(Detail::windowed(format!("{}  {}", self.iface, if self.mode == Mode::Passive { "PASSIVE" } else { "LEASE" }), nav, &kvs).key_w(96).empty(empty))
            }
        };
        let mode_chip = if self.stealth && self.mode == Mode::Passive {
            Chip::new("[STEALTH]", Tone::Warn)
        } else if self.mode == Mode::Passive {
            Chip::new("[PASSIVE]", Tone::Ok)
        } else {
            Chip::new("[LEASE]", Tone::Warn)
        };
        Screen {
            title: self.view.title().to_string(),
            chips: vec![mode_chip, self.tx_chip()],
            softkeys: self.softkeys(),
            busy: self.capturing,
            progress: String::new(),
            toast: self.toast.clone(),
            body,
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

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    #[test]
    fn switch_view() {
        let m = model();
        let s = m.render();
        assert_eq!(s.title, "Switch & Port");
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
        let out = press(&mut m, DeckKey::Soft(3));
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
        assert_eq!(m.render().chips[0].text, "[PASSIVE]");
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

    #[test]
    fn open_port_after_quiet_minute() {
        let mut m = Model::new("eth0".into(), vec![], false, 0);
        m.apply(Msg::Counters { t: 0.0, c: Counters::default() });
        assert_eq!(m.dot1x().1, Tone::Dim);
        m.apply(Msg::Counters { t: 61.0, c: Counters::default() });
        assert_eq!(m.dot1x(), ("Open drop (no EAPOL 60s)".to_string(), Tone::Ok));
    }

    #[test]
    fn lease_mode_and_stealth() {
        let mut m = model();
        let s = m.render();
        let labels: Vec<&str> = s.softkeys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["Lease", "Iface", "Tab", "ToHub", "Save"]);
        let out = press(&mut m, DeckKey::Soft(0));
        assert_eq!(out, vec![Effect::Lease { iface: "eth0".into() }]);
        m.apply(Msg::Lease(Ok("10.0.20.77".into())));
        assert_eq!(m.render().toast, "Lease 10.0.20.77");
        assert!(m.render().softkeys[0].active);
        assert_eq!(m.render().softkeys[0].label, "Passive");
        let out = press(&mut m, DeckKey::Soft(0));
        assert_eq!(out, vec![Effect::Guard { iface: "eth0".into(), on: true }]);

        let mut m = model();
        m.stealth = true;
        assert!(press(&mut m, DeckKey::Soft(0)).is_empty());
        assert!(m.render().softkeys[0].locked);
        assert_eq!(m.render().toast, "Stealth: lease locked");
        assert_eq!(m.render().chips[0].text, "[STEALTH]");
    }

    #[test]
    fn iface_switch_and_exit_restore_guard() {
        let mut m = model();
        // [6] Tab steps views without pointer input.
        press(&mut m, DeckKey::Soft(2));
        assert_eq!(m.view, View::Vlans);
        // [5] Iface cycles eth0 -> usb0.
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
        for k in [DeckKey::Soft(1), DeckKey::Esc] {
            let mut m = model();
            press(&mut m, DeckKey::Soft(0));
            assert_eq!(press(&mut m, k)[1], Effect::Guard { iface: "eth0".into(), on: false });
        }
    }

    #[test]
    fn save_summary() {
        let mut m = model();
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Save { name, json }] = &out[..] else { panic!() };
        assert!(name.starts_with("jack_eth0_20261204-"));
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(v["lldp"]["port_id"], "Gi1/0/24");
        assert!(v["eapol_8021x"].as_str().unwrap().starts_with("Required"));
    }
}
