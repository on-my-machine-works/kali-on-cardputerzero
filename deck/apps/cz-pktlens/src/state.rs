//! cz-pktlens state: four live aggregations over decoded packets, capture
//! control (pause, interface, BPF preset) and ring-buffer freeze.

use std::collections::{HashMap, VecDeque};

use cz_hub::{Kind, Target};
use cz_kit::geometry::{fit, fit_px, human_bytes, human_rate};
use cz_kit::keys::DeckKey;
use cz_kit::screen::{Body, Col, Screen, Table};
use cz_kit::{Chip, ListNav, Row, Softkey, Tone};

use crate::parse::{NameKind, Pkt, BPF_PRESETS};

pub const APP: &str = "cz-pktlens";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Packet Lens";
/// Rate window for Top Talkers.
pub const RATE_SECS: i64 = 5;
/// Sparkline samples (1 px per second across the header's right part).
pub const SPARK_W: usize = 116;
const MAX_TALKERS: usize = 512;
const MAX_NAMES: usize = 256;
const MAX_EVENTS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Talkers,
    Names,
    Hosts,
    Anomalies,
}

impl Lens {
    pub const ALL: [Lens; 4] = [Lens::Talkers, Lens::Names, Lens::Hosts, Lens::Anomalies];

    pub fn title(self) -> &'static str {
        match self {
            Lens::Talkers => "Top Talkers",
            Lens::Names => "Name Queries",
            Lens::Hosts => "TLS SNI & HTTP",
            Lens::Anomalies => "ARP & Bcast",
        }
    }

    fn step(self, d: i32) -> Lens {
        let i = Self::ALL.iter().position(|l| *l == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(4) as usize]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Start { gen: u64, iface: String, bpf: String },
    Stop,
    Publish(Vec<Target>),
    Freeze,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Packets { gen: u64, pkts: Vec<Pkt> },
    Exited { gen: u64, error: Option<String> },
    Frozen(Result<(usize, String), String>),
    /// dumpcap (the ring buffer) failed; the live view may still run.
    RingFailed(String),
}

#[derive(Clone, Debug, Default)]
struct Talker {
    src: String,
    dst: String,
    pkts: u64,
    bytes: u64,
    proto: String,
    last: f64,
    /// (second, bytes) for the rate window.
    secs: VecDeque<(i64, u64)>,
}

#[derive(Clone, Debug)]
struct NameHit {
    name: String,
    kind: &'static str,
    from: String,
    hits: u32,
    last: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Garp,
    DupIp,
    MacMove,
    DhcpOffer,
    DhcpAck,
    DhcpNak,
}

impl Event {
    fn label(self) -> &'static str {
        match self {
            Event::Garp => "GARP",
            Event::DupIp => "DUP-IP",
            Event::MacMove => "MAC-MV",
            Event::DhcpOffer => "OFFER",
            Event::DhcpAck => "ACK",
            Event::DhcpNak => "NAK",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Event::DupIp | Event::MacMove | Event::DhcpNak => Tone::Bad,
            Event::Garp => Tone::Warn,
            Event::DhcpOffer | Event::DhcpAck => Tone::Accent,
        }
    }
}

#[derive(Clone, Debug)]
struct Anomaly {
    t: f64,
    ev: Event,
    ip: String,
    detail: String,
    sub: String,
}

pub struct Model {
    pub lens: Lens,
    pub paused: bool,
    pub running: bool,
    pub iface: String,
    pub ifaces: Vec<String>,
    pub bpf: usize,
    pub local_ips: Vec<String>,
    pub toast: String,
    pub error: Option<String>,
    gen: u64,
    clock: f64,
    total_pkts: u64,
    talkers: HashMap<(String, String), Talker>,
    names: Vec<NameHit>,
    hosts: Vec<NameHit>,
    events: VecDeque<Anomaly>,
    arp: HashMap<String, String>,
    /// Per-second (second, rx bytes, tx bytes), newest last.
    spark: VecDeque<(i64, u64, u64)>,
    navs: [ListNav; 4],
}

impl Model {
    /// `remote`: SSH / Web KVM / VNC is live, so default to the No-SSH/KVM filter.
    pub fn new(iface: String, ifaces: Vec<String>, local_ips: Vec<String>, remote: bool) -> Self {
        Self {
            lens: Lens::Talkers,
            paused: false,
            running: false,
            iface,
            ifaces,
            bpf: if remote { 1 } else { 0 },
            local_ips,
            toast: String::new(),
            error: None,
            gen: 0,
            clock: 0.0,
            total_pkts: 0,
            talkers: HashMap::new(),
            names: Vec::new(),
            hosts: Vec::new(),
            events: VecDeque::new(),
            arp: HashMap::new(),
            spark: VecDeque::new(),
            navs: [ListNav::table(), ListNav::compact_table(), ListNav::compact_table(), ListNav::table()],
        }
    }

    fn lens_idx(&self) -> usize {
        Lens::ALL.iter().position(|l| *l == self.lens).unwrap_or(0)
    }

    pub fn bpf_label(&self) -> &'static str {
        BPF_PRESETS[self.bpf].0
    }

    /// Start (or restart) the capture.
    pub fn start(&mut self, out: &mut Vec<Effect>) {
        if self.running {
            out.push(Effect::Stop);
        }
        self.gen += 1;
        self.running = true;
        self.paused = false;
        self.error = None;
        out.push(Effect::Start { gen: self.gen, iface: self.iface.clone(), bpf: BPF_PRESETS[self.bpf].1.to_string() });
    }

    fn stop(&mut self, out: &mut Vec<Effect>) {
        if self.running {
            out.push(Effect::Stop);
        }
        self.running = false;
        self.paused = true;
    }

    fn sec(t: f64) -> i64 {
        t.floor() as i64
    }

    /// Advance the clock (live mode, once a second) so rates decay when idle.
    pub fn tick(&mut self, now: f64) {
        if now > self.clock && self.running {
            self.clock = now;
            self.roll_spark(Self::sec(now));
        }
    }

    fn roll_spark(&mut self, s: i64) {
        match self.spark.back().map(|b| b.0) {
            Some(last) if s <= last => {}
            Some(last) => {
                for k in (last + 1).max(s - SPARK_W as i64 + 1)..=s {
                    self.spark.push_back((k, 0, 0));
                }
            }
            None => self.spark.push_back((s, 0, 0)),
        }
        while self.spark.len() > SPARK_W {
            self.spark.pop_front();
        }
    }

    fn is_local(&self, ip: &str) -> bool {
        self.local_ips.iter().any(|l| l == ip)
    }

    pub fn ingest(&mut self, p: &Pkt) {
        self.total_pkts += 1;
        if p.t > self.clock {
            self.clock = p.t;
        }
        let s = Self::sec(p.t);
        self.roll_spark(Self::sec(self.clock));
        let tx = self.is_local(&p.src);
        if let Some(slot) = self.spark.iter_mut().rev().find(|b| b.0 == s) {
            if tx {
                slot.2 += p.len as u64;
            } else {
                slot.1 += p.len as u64;
            }
        }

        if !p.src.is_empty() && !p.dst.is_empty() {
            self.talker(p, s);
        }
        if !p.names.is_empty() && p.is_query() {
            let kind = p.name_kind().as_str();
            for n in &p.names {
                Self::hit(&mut self.names, n.trim_end_matches('.'), kind, &p.src, p.t);
            }
        }
        if let Some(h) = &p.sni {
            Self::hit(&mut self.hosts, h, "SNI", &p.dst, p.t);
        }
        if let Some(h) = &p.http_host {
            Self::hit(&mut self.hosts, h, "HTTP", &p.dst, p.t);
        }
        self.l2(p);
    }

    fn talker(&mut self, p: &Pkt, s: i64) {
        let key = (p.src.clone(), p.dst.clone());
        if !self.talkers.contains_key(&key) && self.talkers.len() >= MAX_TALKERS {
            if let Some(old) = self.talkers.iter().min_by(|a, b| a.1.last.total_cmp(&b.1.last)).map(|(k, _)| k.clone()) {
                self.talkers.remove(&old);
            }
        }
        let t = self.talkers.entry(key).or_insert_with(|| Talker { src: p.src.clone(), dst: p.dst.clone(), ..Default::default() });
        t.pkts += 1;
        t.bytes += p.len as u64;
        t.last = p.t;
        let proto = p.top_proto();
        if !proto.is_empty() && proto != "data" {
            t.proto = proto.to_string();
        }
        match t.secs.back_mut() {
            Some(b) if b.0 == s => b.1 += p.len as u64,
            _ => t.secs.push_back((s, p.len as u64)),
        }
        while t.secs.len() > RATE_SECS as usize + 1 {
            t.secs.pop_front();
        }
    }

    fn hit(list: &mut Vec<NameHit>, name: &str, kind: &'static str, from: &str, t: f64) {
        if let Some(h) = list.iter_mut().find(|h| h.name.eq_ignore_ascii_case(name) && h.kind == kind) {
            h.hits += 1;
            h.last = t;
            h.from = from.to_string();
            return;
        }
        if list.len() >= MAX_NAMES {
            if let Some(i) = (0..list.len()).min_by(|&a, &b| list[a].last.total_cmp(&list[b].last)) {
                list.remove(i);
            }
        }
        list.push(NameHit { name: name.to_string(), kind, from: from.to_string(), hits: 1, last: t });
    }

    fn event(&mut self, t: f64, ev: Event, ip: &str, detail: String, sub: String) {
        self.events.push_front(Anomaly { t, ev, ip: ip.to_string(), detail, sub });
        self.events.truncate(MAX_EVENTS);
    }

    fn l2(&mut self, p: &Pkt) {
        if p.arp_op.is_some() && !p.arp_ip.is_empty() && p.arp_ip != "0.0.0.0" {
            let mac = p.arp_mac.to_ascii_lowercase();
            if p.arp_dup {
                let other = self.arp.get(&p.arp_ip).cloned().unwrap_or_default();
                self.event(p.t, Event::DupIp, &p.arp_ip, format!("{} now {mac}", p.arp_ip), format!("was {other}"));
            } else if let Some(prev) = self.arp.get(&p.arp_ip).filter(|m| **m != mac).cloned() {
                self.event(p.t, Event::MacMove, &p.arp_ip, format!("{} → {mac}", p.arp_ip), format!("was {prev}"));
            }
            if p.arp_gratuitous {
                self.event(p.t, Event::Garp, &p.arp_ip, format!("{} is-at {mac}", p.arp_ip), String::new());
            }
            self.arp.insert(p.arp_ip.clone(), mac);
        }
        if let Some(ty) = p.dhcp_type {
            let server = if p.dhcp_server.is_empty() { p.src.clone() } else { p.dhcp_server.clone() };
            let ev = match ty {
                2 => Event::DhcpOffer,
                5 => Event::DhcpAck,
                6 => Event::DhcpNak,
                _ => return,
            };
            let detail = if p.dhcp_your.is_empty() { format!("from {server}") } else { format!("{} from {server}", p.dhcp_your) };
            self.event(p.t, ev, &server, detail, format!("server {server} mac {}", p.mac));
        }
    }

    fn rate(&self, t: &Talker) -> f64 {
        let now = Self::sec(self.clock);
        let bytes: u64 = t.secs.iter().filter(|(s, _)| *s > now - RATE_SECS).map(|(_, b)| b).sum();
        bytes as f64 / RATE_SECS as f64
    }

    fn ranked_talkers(&self) -> Vec<&Talker> {
        let mut v: Vec<&Talker> = self.talkers.values().collect();
        v.sort_by(|a, b| self.rate(b).total_cmp(&self.rate(a)).then(b.bytes.cmp(&a.bytes)).then(a.src.cmp(&b.src)));
        v
    }

    fn sorted(list: &[NameHit]) -> Vec<&NameHit> {
        let mut v: Vec<&NameHit> = list.iter().collect();
        v.sort_by(|a, b| b.last.total_cmp(&a.last).then(b.hits.cmp(&a.hits)));
        v
    }

    fn lens_len(&self) -> usize {
        match self.lens {
            Lens::Talkers => self.talkers.len(),
            Lens::Names => self.names.len(),
            Lens::Hosts => self.hosts.len(),
            Lens::Anomalies => self.events.len(),
        }
    }

    fn sync_navs(&mut self) {
        let lens = self.lens;
        for (i, l) in Lens::ALL.iter().enumerate() {
            self.lens = *l;
            let n = self.lens_len();
            self.navs[i].set_len(n);
        }
        self.lens = lens;
    }

    /// The selected item's hub target.
    fn selected_target(&self) -> Option<Target> {
        let nav = &self.navs[self.lens_idx()];
        match self.lens {
            Lens::Talkers => {
                let v = self.ranked_talkers();
                let t = nav.selected(&v)?;
                let ip = if self.is_local(&t.dst) { &t.src } else { &t.dst };
                Target::parse(ip, APP, &format!("talker {}", t.proto))
            }
            Lens::Names => {
                let v = Self::sorted(&self.names);
                let n = nav.selected(&v)?;
                Target::parse(&n.name, APP, &format!("{} query", n.kind)).filter(|t| t.kind == Kind::Fqdn)
            }
            Lens::Hosts => {
                let v = Self::sorted(&self.hosts);
                let n = nav.selected(&v)?;
                Target::parse(&n.name, APP, n.kind)
            }
            Lens::Anomalies => {
                let a = if nav.len == 0 { None } else { self.events.get(nav.sel) }?;
                Target::parse(&a.ip, APP, a.ev.label())
            }
        }
    }

    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        let i = self.lens_idx();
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
            DeckKey::Left => self.lens = self.lens.step(-1),
            DeckKey::Right => self.lens = self.lens.step(1),
            DeckKey::Enter => match self.selected_target() {
                Some(t) => {
                    self.toast = format!("Hub: {}", t.value);
                    out.push(Effect::Publish(vec![t]));
                }
                None => self.toast = "Nothing to share".into(),
            },
            DeckKey::Esc => out.push(Effect::Quit),
            DeckKey::Soft(0) => {
                if self.running {
                    self.stop(out);
                    self.toast = "Paused".into();
                } else {
                    self.start(out);
                }
            }
            DeckKey::Soft(1) => {
                if self.ifaces.len() > 1 {
                    let i = self.ifaces.iter().position(|x| *x == self.iface).map(|i| i + 1).unwrap_or(0) % self.ifaces.len();
                    self.iface = self.ifaces[i].clone();
                }
                self.toast = format!("Iface {}", self.iface);
                if !self.paused {
                    self.start(out);
                }
            }
            DeckKey::Soft(2) => {
                self.lens = self.lens.step(1);
            }
            DeckKey::Soft(3) => {
                self.bpf = (self.bpf + 1) % BPF_PRESETS.len();
                self.toast = format!("BPF {}", self.bpf_label());
                if !self.paused {
                    self.start(out);
                }
            }
            DeckKey::Soft(4) => out.push(Effect::Freeze),
            _ => return false,
        }
        true
    }

    pub fn apply(&mut self, m: Msg) {
        match m {
            Msg::Packets { gen, pkts } if gen == self.gen => {
                for p in &pkts {
                    self.ingest(p);
                }
                self.sync_navs();
            }
            Msg::Exited { gen, error } if gen == self.gen => {
                if self.running {
                    self.running = false;
                    self.error = error;
                    if self.error.is_some() {
                        self.toast = "Capture stopped".into();
                    }
                }
            }
            Msg::RingFailed(e) => self.toast = fit(&format!("Ring: {e}"), 17),
            Msg::Frozen(r) => {
                self.toast = match r {
                    Ok((n, _)) if n > 0 => format!("Froze {n} file(s)"),
                    Ok(_) => "Ring is empty".into(),
                    Err(e) => cz_kit::system::save_error("Freeze", &e, 17),
                }
            }
            _ => {}
        }
    }

    /// Sparkline samples (rx, tx), 0..1, oldest first.
    pub fn spark(&self) -> (Vec<f32>, Vec<f32>) {
        let max = self.spark.iter().map(|b| b.1.max(b.2)).max().unwrap_or(0).max(1) as f32;
        (self.spark.iter().map(|b| b.1 as f32 / max).collect(), self.spark.iter().map(|b| b.2 as f32 / max).collect())
    }

    fn now_rates(&self) -> (f64, f64) {
        let now = Self::sec(self.clock);
        let (rx, tx) = self.spark.iter().filter(|b| b.0 > now - RATE_SECS).fold((0, 0), |a, b| (a.0 + b.1, a.1 + b.2));
        (rx as f64 / RATE_SECS as f64, tx as f64 / RATE_SECS as f64)
    }

    const TALK_COLS: &'static [Col] =
        &[("Src", 6, 94, false), ("→ Dst", 104, 102, false), ("Rate", 210, 56, true), ("Pkts", 270, 38, true)];
    const NAME_COLS: &'static [Col] =
        &[("Name", 6, 144, false), ("Kind", 154, 40, false), ("From", 198, 86, false), ("Hit", 288, 20, true)];
    const HOST_COLS: &'static [Col] =
        &[("Host", 6, 148, false), ("Kind", 158, 34, false), ("Server", 196, 88, false), ("Hit", 288, 20, true)];
    const EVENT_COLS: &'static [Col] = &[("UTC", 6, 46, false), ("Event", 56, 44, false), ("Detail", 104, 204, false)];

    pub fn render(&self) -> Screen {
        let nav = &self.navs[self.lens_idx()];
        let empty = match (&self.error, self.running) {
            (Some(e), _) => e.clone(),
            (None, false) => "Paused: [4] Run".to_string(),
            (None, true) => format!("Listening on {} [{}]…", self.iface, self.bpf_label()),
        };
        let bpf = format!("[{}]", self.bpf_label());
        let body = match self.lens {
            Lens::Talkers => {
                let v = self.ranked_talkers();
                let (rx, tx) = self.now_rates();
                Table::windowed(Self::TALK_COLS, nav, |i| {
                    let t = v[i];
                    let rate = self.rate(t);
                    let row = Row::new([
                        fit_px(&t.src, 94),
                        fit_px(&format!("→ {}", t.dst), 102),
                        human_rate(rate),
                        fit_px(&t.pkts.to_string(), 38),
                    ])
                    .sub(fit_px(&format!("{} total  {}", human_bytes(t.bytes), t.proto), 300));
                    if rate == 0.0 {
                        row.tone(Tone::Dim)
                    } else {
                        row
                    }
                })
                .header(fit_px(&format!("RX {}  TX {}", human_rate(rx), human_rate(tx)), 190))
            }
            Lens::Names => {
                let v = Self::sorted(&self.names);
                Table::windowed(Self::NAME_COLS, nav, |i| {
                    let n = v[i];
                    Row::new([fit_px(&n.name, 144), fit_px(n.kind, 40), fit_px(&n.from, 86), fit(&n.hits.to_string(), 3)])
                        .tone(if n.kind == NameKind::Dns.as_str() { Tone::Fg } else { Tone::Accent })
                })
                .header(format!("DNS/mDNS/LLMNR  {bpf}  Enter→hub"))
            }
            Lens::Hosts => {
                let v = Self::sorted(&self.hosts);
                Table::windowed(Self::HOST_COLS, nav, |i| {
                    let n = v[i];
                    Row::new([fit_px(&n.name, 148), fit_px(n.kind, 34), fit_px(&n.from, 88), fit(&n.hits.to_string(), 3)])
                })
                .header(format!("Cleartext server names  {bpf}  Enter→hub"))
            }
            Lens::Anomalies => {
                let ev: Vec<&Anomaly> = self.events.iter().collect();
                Table::windowed(Self::EVENT_COLS, nav, |i| {
                    let a = ev[i];
                    let (_, _, _, h, m, s) = cz_kit::system::civil(a.t as u64);
                    let row = Row::new([format!("{h:02}:{m:02}:{s:02}"), a.ev.label().to_string(), fit_px(&a.detail, 204)]).tone(a.ev.tone());
                    if a.sub.is_empty() {
                        row
                    } else {
                        row.sub(fit_px(&format!("        {}", a.sub), 300))
                    }
                })
                .header(format!("GARP, IP/MAC changes, DHCP  {bpf}"))
            }
        }
        .empty(empty);
        // An error must show even when the tables still hold earlier packets.
        let body = match &self.error {
            Some(e) => body.header(format!("! {e}")),
            None => body,
        };
        let chip = if self.running { Chip::new("[PASSIVE]", Tone::Ok) } else { Chip::new("[PAUSED]", Tone::Dim) };
        Screen {
            title: self.lens.title().to_string(),
            chips: vec![chip],
            softkeys: vec![
                if self.running { Softkey::new("Pause") } else { Softkey::new("Run").active(true) },
                Softkey::new("Iface"),
                Softkey::new("Lens"),
                Softkey::new("BPF").active(self.bpf != 0),
                Softkey::new("Freeze"),
            ],
            busy: self.running,
            progress: compact_count(self.total_pkts),
            toast: self.toast.clone(),
            body: Body::Table(body),
        }
    }

    pub fn total_pkts(&self) -> u64 {
        self.total_pkts
    }
}

/// `842`, `12k`, `3.4M` packets (≤ 4 chars).
pub fn compact_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=9_999 => format!("{:.1}k", n as f64 / 1000.0),
        10_000..=999_999 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_ek;
    use cz_runner::fixture::read_fixture;

    fn pkts(n: &str) -> Vec<Pkt> {
        read_fixture(&format!("pktlens/{n}")).unwrap().lines().filter_map(parse_ek).collect()
    }

    fn model() -> Model {
        let mut m = Model::new("eth0".into(), vec!["eth0".into(), "wlan0".into(), "usb0".into()], vec!["192.168.252.4".into()], false);
        let mut out = Vec::new();
        m.start(&mut out);
        m.apply(Msg::Packets { gen: 1, pkts: pkts("tshark_ek_fields_ext.jsonl") });
        m
    }

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    #[test]
    fn default_bpf_follows_remote_viewers() {
        let mut out = Vec::new();
        let mut m = Model::new("eth0".into(), vec![], vec![], true);
        m.start(&mut out);
        assert!(matches!(&out[..], [Effect::Start { bpf, .. }] if bpf == "not port 22 and not port 8899 and not port 5900"));
        assert_eq!(Model::new("eth0".into(), vec![], vec![], false).bpf_label(), "All");
    }

    #[test]
    fn talkers_ranked_with_sparkline() {
        let m = model();
        assert_eq!(m.total_pkts(), 147);
        let s = m.render();
        assert_eq!(s.title, "Top Talkers");
        let t = s.table().unwrap();
        assert!(t.header.starts_with("RX "), "{}", t.header);
        assert_eq!(t.rows.len(), 4);
        assert!(t.rows.iter().all(|r| r.cells[1].starts_with('→')));
        let (rx, tx) = m.spark();
        assert!(!rx.is_empty() && rx.len() <= SPARK_W);
        assert!(rx.iter().chain(&tx).all(|v| (0.0..=1.0).contains(v)));
        assert!(tx.iter().any(|v| *v > 0.0), "local 192.168.252.4 sends");
    }

    #[test]
    fn name_queries_dedup_and_publish() {
        let mut m = model();
        press(&mut m, DeckKey::Right);
        let s = m.render();
        assert_eq!(s.title, "Name Queries");
        let kali = m.names.iter().filter(|n| n.name == "kali.org").count();
        assert_eq!(kali, 1, "deduplicated");
        assert!(m.names.iter().any(|n| n.kind == "mDNS"));
        assert!(m.names.iter().any(|n| n.kind == "LLMNR"));
        // Enter shares the newest FQDN on the hub.
        let mut found = None;
        for _ in 0..m.names.len() {
            let out = press(&mut m, DeckKey::Enter);
            if let [Effect::Publish(t)] = &out[..] {
                found = Some(t[0].clone());
                break;
            }
            press(&mut m, DeckKey::Down);
        }
        let t = found.expect("some name is an FQDN");
        assert_eq!((t.kind, t.source.as_str()), (Kind::Fqdn, APP));
    }

    #[test]
    fn sni_and_http_hosts() {
        let mut m = model();
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Right);
        let text = m.render().text();
        assert!(text.contains("kali.org | SNI"), "{text}");
        assert!(text.contains("example.com | HTTP"), "{text}");
    }

    #[test]
    fn arp_and_dhcp_anomalies() {
        let mut m = model();
        press(&mut m, DeckKey::Left);
        let s = m.render();
        assert_eq!(s.title, "ARP & Bcast");
        let text = s.text();
        assert!(text.contains("GARP | 10.0.20.50 is-at 00:11:22:33:44:55"), "{text}");
        assert!(text.contains("DUP-IP"), "{text}");
        assert!(text.contains("ACK | 10.0.20.77 from 10.0.20.1"), "{text}");
        let out = press(&mut m, DeckKey::Enter);
        assert!(matches!(&out[..], [Effect::Publish(t)] if t[0].kind == Kind::Ip));
    }

    #[test]
    fn mac_move_detected() {
        let mut m = Model::new("eth0".into(), vec![], vec![], false);
        let a = Pkt { t: 1.0, arp_op: Some(2), arp_ip: "10.0.0.5".into(), arp_mac: "aa:aa:aa:aa:aa:aa".into(), ..Default::default() };
        let b = Pkt { t: 2.0, arp_mac: "bb:bb:bb:bb:bb:bb".into(), ..a.clone() };
        m.ingest(&a);
        m.ingest(&a);
        assert!(m.events.is_empty());
        m.ingest(&b);
        assert_eq!(m.events[0].ev, Event::MacMove);
    }

    #[test]
    fn controls_restart_capture() {
        let mut m = model();
        let s = m.render();
        let labels: Vec<&str> = s.softkeys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["Pause", "Iface", "Lens", "BPF", "Freeze"]);
        assert_eq!(press(&mut m, DeckKey::Soft(0)), vec![Effect::Stop]);
        assert!(m.render().softkeys[0].active);
        assert_eq!(m.render().chips[0].text, "[PAUSED]");
        // While paused, changing iface/BPF does not start anything.
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty());
        assert_eq!(m.iface, "wlan0");
        let out = press(&mut m, DeckKey::Soft(0));
        assert!(matches!(&out[..], [Effect::Start { iface, gen: 2, .. }] if iface == "wlan0"));
        // [6] Lens steps views.
        press(&mut m, DeckKey::Soft(2));
        assert_eq!(m.lens, Lens::Names);
        // Old capture's packets are ignored.
        m.apply(Msg::Packets { gen: 1, pkts: pkts("tshark_ek_fields_crafted.jsonl") });
        assert_eq!(m.total_pkts(), 147);
        let out = press(&mut m, DeckKey::Soft(3));
        assert!(matches!(&out[..], [Effect::Stop, Effect::Start { bpf, .. }] if bpf.starts_with("not port 22")));
        assert_eq!(press(&mut m, DeckKey::Soft(4)), vec![Effect::Freeze]);
        m.apply(Msg::Frozen(Ok((2, "/x".into()))));
        assert_eq!(m.render().toast, "Froze 2 file(s)");
        assert_eq!(press(&mut m, DeckKey::Esc), vec![Effect::Quit]);
    }

    #[test]
    fn capture_error_is_shown() {
        let mut m = model();
        m.apply(Msg::Exited { gen: 1, error: Some("tshark: permission denied on eth0".into()) });
        assert!(m.render().text().contains("permission denied"));
        assert!(!m.running);
    }

    #[test]
    fn counts_and_rates_decay() {
        assert_eq!(compact_count(842), "842");
        assert_eq!(compact_count(3400), "3.4k");
        assert_eq!(compact_count(45_000), "45k");
        let mut m = model();
        let clock = m.clock;
        m.tick(clock + 60.0);
        let (rx, tx) = m.now_rates();
        assert_eq!((rx, tx), (0.0, 0.0));
        assert!(m.ranked_talkers().iter().all(|t| m.rate(t) == 0.0));
    }
}
