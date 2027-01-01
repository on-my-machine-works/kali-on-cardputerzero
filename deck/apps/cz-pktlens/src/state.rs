//! cz-pktlens state: a raw packet stream, four live aggregations over decoded
//! packets, capture control (pause, interface, filter preset), `.pcap`
//! recording and ring-buffer freeze.
//!
//! The app opens on the raw stream, which needs no dissector. tshark runs only
//! while a decoding lens is shown.

use std::collections::{HashMap, VecDeque};

use cz_hub::{Kind, Target};
use cz_kit::geometry::{fit, fit_px, human_bytes, human_rate};
use cz_kit::keys::DeckKey;
use cz_kit::screen::{Body, Col, Detail, Screen, Table};
use cz_kit::{Chip, Kv, ListNav, Row, Softkey, Tone};

use crate::parse::{raw_ips, NameKind, Pkt, BPF_PRESETS, RAW_PRESETS};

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
const MAX_RAW: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    Raw,
    Talkers,
    Names,
    Hosts,
    Anomalies,
}

impl Lens {
    pub const ALL: [Lens; 5] = [Lens::Raw, Lens::Talkers, Lens::Names, Lens::Hosts, Lens::Anomalies];

    pub fn title(self) -> &'static str {
        match self {
            Lens::Raw => "Raw Packets",
            Lens::Talkers => "Top Talkers",
            Lens::Names => "Name Queries",
            Lens::Hosts => "TLS SNI & HTTP",
            Lens::Anomalies => "ARP & Bcast",
        }
    }

    fn step(self, d: i32) -> Lens {
        let i = Self::ALL.iter().position(|l| *l == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(Self::ALL.len() as i32) as usize]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Decode with tshark. `ring`: also start a new ring buffer.
    Start {
        gen: u64,
        iface: String,
        bpf: String,
        ring: bool,
    },
    /// Stop tshark only: the ring buffer goes on.
    StopDecode,
    /// Stream one line a packet, without tshark.
    Raw {
        gen: u64,
        iface: String,
        bpf: String,
    },
    StopRaw,
    /// Stop every capture but a recording.
    Stop,
    Record {
        iface: String,
    },
    StopRecord,
    Publish(Vec<Target>),
    /// Delete the ring buffer: it is from another interface.
    DropRing,
    Freeze,
    FocusInput {
        prompt: String,
        initial: String,
    },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Packets {
        gen: u64,
        pkts: Vec<Pkt>,
    },
    RawLines {
        gen: u64,
        lines: Vec<String>,
    },
    Exited {
        gen: u64,
        error: Option<String>,
    },
    Frozen(Result<(usize, String), String>),
    /// dumpcap (the ring buffer of capture `gen`) failed; the live view may
    /// still run.
    RingFailed {
        gen: u64,
        error: String,
    },
    /// A recording started, to this path, or could not.
    Recording(Result<String, String>),
    /// A recording ended: what became of it, and whether that is good news.
    Recorded {
        said: String,
        ok: bool,
    },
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
    /// Counts up, to tell two of the same kind apart.
    seq: u64,
    t: f64,
    ev: Event,
    ip: String,
    detail: String,
    sub: String,
}

/// What a row is about. Its place changes with every packet.
#[derive(Clone, Debug, PartialEq)]
enum RowKey {
    Flow(String, String),
    Name(String, &'static str),
    Event(u64),
}

/// One line of the raw view: a packet, or what a recording did.
#[derive(Clone, Debug)]
struct RawLine {
    text: String,
    tone: Tone,
}

pub struct Model {
    pub lens: Lens,
    pub paused: bool,
    pub running: bool,
    pub iface: String,
    pub ifaces: Vec<String>,
    pub bpf: usize,
    pub raw_bpf: usize,
    pub custom_bpf: Option<String>,
    pub local_ips: Vec<String>,
    pub toast: String,
    pub error: Option<String>,
    pub recording: bool,
    gen: u64,
    /// The capture that started the ring buffer, while it runs.
    ring: Option<u64>,
    /// A ring buffer of this interface can be on the disk, also after its capture.
    has_ring: bool,
    raw: VecDeque<RawLine>,
    raw_pkts: u64,
    /// The newest line stays selected until the user scrolls up.
    follow: bool,
    clock: f64,
    total_pkts: u64,
    talkers: HashMap<(String, String), Talker>,
    names: Vec<NameHit>,
    hosts: Vec<NameHit>,
    events: VecDeque<Anomaly>,
    event_seq: u64,
    arp: HashMap<String, String>,
    /// Per-second (second, rx bytes, tx bytes), newest last.
    spark: VecDeque<(i64, u64, u64)>,
    navs: [ListNav; 5],
}

impl Model {
    /// `remote`: SSH / Web KVM / VNC is live, so default to the No-SSH/KVM filter.
    pub fn new(iface: String, ifaces: Vec<String>, local_ips: Vec<String>, remote: bool) -> Self {
        Self {
            lens: Lens::Raw,
            paused: false,
            running: false,
            iface,
            ifaces,
            bpf: if remote { 1 } else { 0 },
            raw_bpf: 0,
            custom_bpf: None,
            local_ips,
            toast: String::new(),
            error: None,
            recording: false,
            gen: 0,
            ring: None,
            has_ring: false,
            raw: VecDeque::new(),
            raw_pkts: 0,
            follow: true,
            clock: 0.0,
            total_pkts: 0,
            talkers: HashMap::new(),
            names: Vec::new(),
            hosts: Vec::new(),
            events: VecDeque::new(),
            event_seq: 0,
            arp: HashMap::new(),
            spark: VecDeque::new(),
            navs: Self::new_navs(),
        }
    }

    fn new_navs() -> [ListNav; 5] {
        [ListNav::detail(), ListNav::table(), ListNav::compact_table(), ListNav::compact_table(), ListNav::table()]
    }

    fn lens_idx(&self) -> usize {
        self.lens as usize
    }

    pub fn bpf_label(&self) -> &str {
        self.filter().0
    }

    /// The active filter of the current view: (label, filter).
    fn filter(&self) -> (&str, &str) {
        if let Some(custom) = self.custom_bpf.as_deref() {
            (custom, custom)
        } else if self.lens == Lens::Raw {
            RAW_PRESETS[self.raw_bpf]
        } else {
            BPF_PRESETS[self.bpf]
        }
    }

    /// Start the capture the current view needs, from scratch.
    pub fn start(&mut self, out: &mut Vec<Effect>) {
        if self.running || self.ring.is_some() {
            out.push(Effect::Stop);
            self.ring = None;
        }
        self.stream(out);
    }

    fn stream(&mut self, out: &mut Vec<Effect>) {
        self.gen += 1;
        self.running = true;
        self.paused = false;
        self.error = None;
        let (gen, iface, bpf) = (self.gen, self.iface.clone(), self.filter().1.to_string());
        if self.lens == Lens::Raw {
            self.follow = true;
            out.push(Effect::Raw { gen, iface, bpf });
        } else {
            let ring = self.ring.is_none();
            if ring {
                self.ring = Some(gen);
                self.has_ring = true;
            }
            out.push(Effect::Start { gen, iface, bpf, ring });
        }
    }

    fn stop(&mut self, out: &mut Vec<Effect>) {
        if self.running || self.ring.is_some() {
            out.push(Effect::Stop);
        }
        self.ring = None;
        self.running = false;
        self.paused = true;
    }

    /// Show `lens`. Between the raw view and a decoding lens the tool changes;
    /// the ring buffer keeps what it has.
    fn show(&mut self, lens: Lens, out: &mut Vec<Effect>) {
        let was_raw = self.lens == Lens::Raw;
        self.lens = lens;
        if was_raw == (lens == Lens::Raw) || self.paused || self.gen == 0 {
            return;
        }
        if self.running {
            out.push(if was_raw { Effect::StopRaw } else { Effect::StopDecode });
        }
        self.stream(out);
    }

    fn sec(t: f64) -> i64 {
        t.floor() as i64
    }

    /// Advance the clock (live mode, once a second) so rates decay when idle.
    pub fn tick(&mut self, now: f64) {
        if now > self.clock && self.running && self.lens != Lens::Raw {
            self.keep_rows(|m| {
                m.clock = now;
                m.roll_spark(Self::sec(now));
            });
        }
    }

    fn row_key(&self, lens: Lens) -> Option<RowKey> {
        let nav = &self.navs[lens as usize];
        let name = |list| nav.selected(&Self::sorted(list)).map(|n| RowKey::Name(n.name.clone(), n.kind));
        match lens {
            Lens::Raw => None,
            Lens::Talkers => nav.selected(&self.ranked_talkers()).map(|t| RowKey::Flow(t.src.clone(), t.dst.clone())),
            Lens::Names => name(&self.names),
            Lens::Hosts => name(&self.hosts),
            Lens::Anomalies => self.events.get(nav.sel).map(|e| RowKey::Event(e.seq)),
        }
    }

    fn row_of(&self, key: &RowKey, lens: Lens) -> Option<usize> {
        match key {
            RowKey::Flow(src, dst) => self.ranked_talkers().iter().position(|t| t.src == *src && t.dst == *dst),
            RowKey::Name(name, kind) => {
                let list = if lens == Lens::Hosts { &self.hosts } else { &self.names };
                Self::sorted(list).iter().position(|n| n.name == *name && n.kind == *kind)
            }
            RowKey::Event(seq) => self.events.iter().position(|e| e.seq == *seq),
        }
    }

    /// `change` sorts the lists again. A cursor that left the top stays on its row.
    fn keep_rows(&mut self, change: impl FnOnce(&mut Self)) {
        let keys = Lens::ALL.map(|l| self.row_key(l).filter(|_| self.navs[l as usize].sel > 0));
        change(self);
        self.sync_navs();
        for (lens, key) in Lens::ALL.into_iter().zip(keys) {
            if let Some(at) = key.and_then(|k| self.row_of(&k, lens)) {
                let nav = &mut self.navs[lens as usize];
                nav.moved(at, nav.len);
            }
        }
    }

    /// Go to the next interface. What the last one said is not true of this one: the same
    /// address can have another MAC there.
    fn next_iface(&mut self, out: &mut Vec<Effect>) {
        if self.ifaces.len() < 2 {
            self.toast = format!("Only {}", self.iface);
            return;
        }
        let i = self.ifaces.iter().position(|x| *x == self.iface).map_or(0, |i| i + 1) % self.ifaces.len();
        self.iface = self.ifaces[i].clone();
        self.toast = format!("Iface {}", self.iface);
        if self.recording {
            out.push(Effect::StopRecord);
        }
        self.raw.clear();
        (self.raw_pkts, self.total_pkts, self.clock) = (0, 0, 0.0);
        self.talkers.clear();
        self.names.clear();
        self.hosts.clear();
        self.events.clear();
        self.arp.clear();
        self.spark.clear();
        self.error = None;
        self.navs = Self::new_navs();
        if !self.paused {
            self.start(out);
        }
        if std::mem::replace(&mut self.has_ring, self.ring.is_some()) && self.ring.is_none() {
            out.push(Effect::DropRing);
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
        self.event_seq += 1;
        self.events.push_front(Anomaly { seq: self.event_seq, t, ev, ip: ip.to_string(), detail, sub });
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
            Lens::Raw => self.raw.len(),
            Lens::Talkers => self.talkers.len(),
            Lens::Names => self.names.len(),
            Lens::Hosts => self.hosts.len(),
            Lens::Anomalies => self.events.len(),
        }
    }

    fn push_raw(&mut self, text: &str, tone: Tone) {
        self.raw.push_back(RawLine { text: text.chars().take(200).collect(), tone });
        let nav = &mut self.navs[0];
        if self.raw.len() > MAX_RAW {
            self.raw.pop_front();
            // The selection stays on its packet, not on its position.
            nav.sel = nav.sel.saturating_sub(1);
            nav.top = nav.top.saturating_sub(1);
        }
        nav.set_len(self.raw.len());
        if self.follow {
            nav.end();
        }
    }

    /// The far end of the selected packet: not this device, not a group address.
    fn raw_target(&self) -> Option<Target> {
        let line = if self.raw.is_empty() { None } else { self.raw.get(self.navs[0].sel) }?;
        let ips = raw_ips(&line.text);
        let host = |ip: &std::net::IpAddr| {
            !ip.is_multicast() && !ip.is_unspecified() && !matches!(ip, std::net::IpAddr::V4(v) if v.is_broadcast())
        };
        let far = ips.iter().rev().find(|ip| host(ip) && !self.is_local(&ip.to_string()));
        let ip = far.or_else(|| ips.iter().find(|ip| host(ip)))?;
        Some(Target::new(Kind::Ip, ip.to_string(), APP, "raw packet"))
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
            Lens::Raw => self.raw_target(),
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
            k if self.navs[i].key(k) => {
                if self.lens == Lens::Raw {
                    self.follow = self.navs[0].sel + 1 >= self.navs[0].len;
                }
            }
            DeckKey::Left => self.show(self.lens.step(-1), out),
            DeckKey::Right => self.show(self.lens.step(1), out),
            DeckKey::Search => {
                let initial = self.custom_bpf.clone().unwrap_or_default();
                out.push(Effect::FocusInput { prompt: "BPF>".into(), initial });
            }
            DeckKey::Enter => match self.selected_target() {
                Some(t) => {
                    self.toast = format!("Hub: {}", t.value);
                    out.push(Effect::Publish(vec![t]));
                }
                None => self.toast = "Nothing to share".into(),
            },
            DeckKey::Esc | DeckKey::Soft(0) => {
                if self.recording {
                    out.push(Effect::StopRecord);
                }
                out.push(Effect::Quit);
            }
            DeckKey::Soft(1) => self.next_iface(out),
            DeckKey::Soft(2) => self.next_filter(out),
            DeckKey::Soft(3) if self.recording => out.push(Effect::StopRecord),
            DeckKey::Soft(3) if self.lens != Lens::Raw => out.push(Effect::Freeze),
            DeckKey::Soft(3) => out.push(Effect::Record { iface: self.iface.clone() }),
            DeckKey::Soft(4) if self.running => {
                self.stop(out);
                self.toast = "Paused".into();
            }
            DeckKey::Soft(4) => self.start(out),
            _ => return false,
        }
        true
    }

    fn next_filter(&mut self, out: &mut Vec<Effect>) {
        if self.custom_bpf.take().is_none() {
            if self.lens == Lens::Raw {
                self.raw_bpf = (self.raw_bpf + 1) % RAW_PRESETS.len();
            } else {
                self.bpf = (self.bpf + 1) % BPF_PRESETS.len();
            }
        }
        self.toast = fit_px(&format!("Filter {}", self.bpf_label()), 180);
        self.restart_after_filter_change(out);
    }

    fn restart_after_filter_change(&mut self, out: &mut Vec<Effect>) {
        if self.paused {
            return;
        }
        if self.lens == Lens::Raw {
            // The ring buffer has a filter of its own.
            if self.running {
                out.push(Effect::StopRaw);
            }
            self.stream(out);
        } else {
            self.start(out);
        }
    }

    pub fn input_accepted(&mut self, raw: &str, out: &mut Vec<Effect>) {
        match crate::parse::normalize_bpf_input(raw) {
            Err(why) => self.toast = why.into(),
            Ok(expr) if expr.is_empty() => {
                self.custom_bpf = None;
                if self.lens == Lens::Raw {
                    self.raw_bpf = 0;
                } else {
                    self.bpf = 0;
                }
                self.toast = "Filter All".into();
                self.restart_after_filter_change(out);
            }
            Ok(expr) => {
                self.custom_bpf = Some(expr);
                self.toast = fit_px(&format!("Filter {}", self.bpf_label()), 180);
                self.restart_after_filter_change(out);
            }
        }
    }

    pub fn input_cancelled(&mut self) {}

    pub fn apply(&mut self, m: Msg) {
        match m {
            Msg::Packets { gen, pkts } if gen == self.gen => self.keep_rows(|m| {
                for p in &pkts {
                    m.ingest(p);
                }
            }),
            Msg::RawLines { gen, lines } if gen == self.gen => {
                self.raw_pkts += lines.len() as u64;
                for l in &lines {
                    self.push_raw(l, if l.starts_with("ARP") || l.starts_with("EAPOL") { Tone::Accent } else { Tone::Fg });
                }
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
            Msg::RingFailed { gen, error } if self.ring == Some(gen) => {
                self.ring = None;
                self.toast = format!("Ring: {}", error.strip_prefix("dumpcap: ").unwrap_or(&error));
            }
            Msg::Recording(Ok(path)) => {
                self.recording = true;
                self.toast = "Recording".into();
                self.push_raw(&format!("REC {path}"), Tone::Warn);
            }
            Msg::Recording(Err(e)) => self.toast = cz_kit::system::save_error("Record", &e, 40),
            Msg::Recorded { said, ok } => {
                self.recording = false;
                self.toast = if ok { "Recording saved" } else { "Recording ended" }.into();
                self.push_raw(&said, if ok { Tone::Ok } else { Tone::Bad });
            }
            Msg::Frozen(r) => {
                self.toast = match r {
                    Ok((n, _)) if n > 0 => format!("Froze {n} file(s)"),
                    Ok(_) => "Ring is empty".into(),
                    Err(e) => cz_kit::system::save_error("Freeze", &e, 40),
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
            (None, false) if self.gen == 0 => "Starting…".to_string(),
            (None, false) => "Paused".to_string(),
            (None, true) => format!("Listening on {} [{}]…", self.iface, fit_px(self.bpf_label(), 128)),
        };
        let bpf = format!("[{}]", fit_px(self.bpf_label(), 128));
        let body = match self.lens {
            Lens::Raw => return self.chrome(self.raw_body(empty)),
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
                .header(format!("DNS/mDNS/LLMNR  {bpf}"))
            }
            Lens::Hosts => {
                let v = Self::sorted(&self.hosts);
                Table::windowed(Self::HOST_COLS, nav, |i| {
                    let n = v[i];
                    Row::new([fit_px(&n.name, 148), fit_px(n.kind, 34), fit_px(&n.from, 88), fit(&n.hits.to_string(), 3)])
                })
                .header(format!("Cleartext server names  {bpf}"))
            }
            Lens::Anomalies => {
                let ev: Vec<&Anomaly> = self.events.iter().collect();
                Table::windowed(Self::EVENT_COLS, nav, |i| {
                    let a = ev[i];
                    let (_, _, _, h, m, s) = cz_kit::system::civil(a.t as u64);
                    let row =
                        Row::new([format!("{h:02}:{m:02}:{s:02}"), a.ev.label().to_string(), fit_px(&a.detail, 204)]).tone(a.ev.tone());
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
        self.chrome(Body::Table(body))
    }

    fn raw_body(&self, empty: String) -> Body {
        let nav = &self.navs[0];
        let heading = match &self.error {
            Some(e) => format!("! {e}"),
            None => format!("{} [{}]", self.iface, fit_px(self.bpf_label(), 220)),
        };
        let items: Vec<Kv> =
            nav.visible().filter_map(|i| self.raw.get(i)).map(|l| Kv::new("", fit_px(&l.text, 300)).tone(l.tone)).collect();
        Body::Detail(Detail {
            heading,
            heading_tone: None,
            items,
            selected: nav.sel_in_window(),
            total: nav.len,
            top: nav.top,
            key_w: 8,
            empty,
        })
    }

    fn chrome(&self, body: Body) -> Screen {
        let raw = self.lens == Lens::Raw;
        let mut chips = Vec::new();
        if self.recording {
            chips.push(Chip::new("[REC]", Tone::Bad));
        }
        chips.push(if self.running { Chip::new("[LISTEN]", Tone::Ok) } else { Chip::new("[PAUSED]", Tone::Dim) });
        let has_filter = self.custom_bpf.is_some() || (if raw { self.raw_bpf } else { self.bpf }) != 0;
        Screen {
            title: format!("< {} >", self.lens.title()),
            chips,
            softkeys: vec![
                Softkey::close(false),
                Softkey::new("Iface"),
                Softkey::new("Filter").active(has_filter),
                match (raw, self.recording) {
                    (_, true) => Softkey::new("StopRec").active(true),
                    (true, false) => Softkey::new("Record"),
                    (false, false) => Softkey::new("Freeze"),
                },
                Softkey::new(if self.running { "Pause" } else { "Run" }),
            ],
            busy: self.running,
            progress: compact_count(if raw { self.raw_pkts } else { self.total_pkts }),
            toast: self.toast.clone(),
            search_view: false,
            body,
            popup: None,
            keep_awake: self.running || self.recording,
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

    fn idle() -> Model {
        Model::new(
            "eth0".into(),
            vec!["eth0".into(), "wlan0".into(), "usb0".into()],
            vec!["192.168.252.4".into(), "10.0.20.15".into()],
            false,
        )
    }

    /// Decoding, on the Talkers lens.
    fn model() -> Model {
        let mut m = idle();
        m.lens = Lens::Talkers;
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
    fn a_capture_keeps_the_panel_lit_until_it_ends() {
        let mut m = idle();
        assert!(!m.render().keep_awake);
        let mut out = Vec::new();
        m.start(&mut out);
        assert!(m.render().keep_awake);
        press(&mut m, DeckKey::Soft(4));
        assert!(!m.running && !m.render().keep_awake, "paused");
        m.apply(Msg::Recording(Ok("/tmp/raw.pcap".into())));
        assert!(m.render().keep_awake, "a recording goes on in a pause");
        m.apply(Msg::Recorded { said: "Saved".into(), ok: true });
        assert!(!m.render().keep_awake);

        m.start(&mut out);
        m.apply(Msg::Exited { gen: m.gen, error: Some("tshark: permission denied".into()) });
        assert!(!m.render().keep_awake, "a capture that failed");
    }

    #[test]
    fn default_bpf_follows_remote_viewers() {
        let mut out = Vec::new();
        let mut m = Model::new("eth0".into(), vec![], vec![], true);
        m.lens = Lens::Talkers;
        m.start(&mut out);
        assert!(matches!(&out[..], [Effect::Start { bpf, .. }] if bpf == "not port 22 and not port 8899 and not port 5900"));
        assert_eq!(Model::new("eth0".into(), vec![], vec![], false).bpf_label(), "All");
    }

    #[test]
    fn talkers_ranked_with_sparkline() {
        let m = model();
        assert_eq!(m.total_pkts(), 147);
        let s = m.render();
        assert_eq!(s.title, "< Top Talkers >");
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
        assert_eq!(s.title, "< Name Queries >");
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
        m.lens = Lens::Anomalies;
        let s = m.render();
        assert_eq!(s.title, "< ARP & Bcast >");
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

    fn labels(m: &Model) -> Vec<String> {
        m.render().softkeys.into_iter().map(|k| k.label).collect()
    }

    #[test]
    fn controls_restart_capture() {
        let mut m = model();
        assert_eq!(labels(&m), ["Close", "Iface", "Filter", "Freeze", "Pause"]);
        assert_eq!(press(&mut m, DeckKey::Soft(4)), vec![Effect::Stop]);
        assert_eq!(labels(&m)[4], "Run");
        assert_eq!(m.render().chips[0].text, "[PAUSED]");
        // While paused, changing iface, filter or lens does not start anything.
        assert_eq!(press(&mut m, DeckKey::Soft(1)), [Effect::DropRing]);
        assert_eq!(m.iface, "wlan0");
        assert!(press(&mut m, DeckKey::Left).is_empty());
        assert_eq!(m.lens, Lens::Raw);
        assert!(press(&mut m, DeckKey::Soft(2)).is_empty());
        assert!(press(&mut m, DeckKey::Right).is_empty());
        let out = press(&mut m, DeckKey::Soft(4));
        assert!(matches!(&out[..], [Effect::Start { iface, gen: 2, ring: true, .. }] if iface == "wlan0"), "{out:?}");
        // Old capture's packets are ignored.
        m.apply(Msg::Packets { gen: 1, pkts: pkts("tshark_ek_fields_crafted.jsonl") });
        assert_eq!(m.total_pkts(), 0);
        let out = press(&mut m, DeckKey::Soft(2));
        assert!(matches!(&out[..], [Effect::Stop, Effect::Start { bpf, ring: true, .. }] if bpf.starts_with("not port 22")));
        assert_eq!(press(&mut m, DeckKey::Soft(3)), vec![Effect::Freeze]);
        m.apply(Msg::Frozen(Ok((2, "/x".into()))));
        assert_eq!(m.render().toast, "Froze 2 file(s)");
        assert_eq!(press(&mut m, DeckKey::Esc), vec![Effect::Quit]);
        assert_eq!(press(&mut m, DeckKey::Soft(0)), vec![Effect::Quit]);
    }

    fn raw_lines() -> Vec<String> {
        include_str!("../tests/data/tcpdump_raw.txt").lines().map(String::from).collect()
    }

    #[test]
    fn opens_on_the_raw_view_without_tshark() {
        let mut m = idle();
        let mut out = Vec::new();
        m.start(&mut out);
        assert_eq!(out, [Effect::Raw { gen: 1, iface: "eth0".into(), bpf: String::new() }]);
        assert_eq!(labels(&m), ["Close", "Iface", "Filter", "Record", "Pause"]);
        m.apply(Msg::RawLines { gen: 1, lines: raw_lines() });
        let s = m.render();
        assert_eq!((s.title.as_str(), s.progress.as_str()), ("< Raw Packets >", "13"));
        let d = s.detail().unwrap();
        assert_eq!((d.items.len(), d.selected), (9, 8), "the newest packet is selected");
        assert_eq!(d.items[8].value, "EAPOL start (1) v2, len 0");

        // All five filters, and back to the first.
        for (name, bpf) in RAW_PRESETS.iter().cycle().skip(1).take(5) {
            let out = press(&mut m, DeckKey::Soft(2));
            assert!(matches!(&out[..], [Effect::StopRaw, Effect::Raw { bpf: b, .. }] if b == bpf), "{out:?}");
            assert_eq!(m.bpf_label(), *name);
        }
    }

    #[test]
    fn tshark_runs_only_for_the_decoding_lenses() {
        let mut m = idle();
        let mut out = Vec::new();
        m.start(&mut out);
        let out = press(&mut m, DeckKey::Right);
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Start { ring: true, .. }]), "{out:?}");
        assert!(press(&mut m, DeckKey::Right).is_empty(), "the lenses share one capture");
        press(&mut m, DeckKey::Left);
        // A look at the raw view keeps the ring buffer that Freeze would copy.
        let out = press(&mut m, DeckKey::Left);
        assert!(matches!(&out[..], [Effect::StopDecode, Effect::Raw { .. }]), "{out:?}");
        let out = press(&mut m, DeckKey::Soft(2));
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Raw { .. }]), "{out:?}");
        let out = press(&mut m, DeckKey::Right);
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Start { ring: false, .. }]), "{out:?}");
        // Another interface needs another ring buffer.
        press(&mut m, DeckKey::Left);
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(matches!(&out[..], [Effect::Stop, Effect::Raw { .. }, Effect::DropRing]), "{out:?}");
        let out = press(&mut m, DeckKey::Right);
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Start { ring: true, .. }]), "{out:?}");
        // The failure of an older ring buffer says nothing about this one.
        m.apply(Msg::RingFailed { gen: 2, error: "old".into() });
        assert!(m.toast.is_empty() && m.ring.is_some());
    }

    #[test]
    fn raw_view_follows_until_scrolled_and_pivots_to_the_far_host() {
        let mut m = idle();
        let mut out = Vec::new();
        m.start(&mut out);
        m.apply(Msg::RawLines { gen: 1, lines: raw_lines() });
        let target = |m: &mut Model| match &press(m, DeckKey::Enter)[..] {
            [Effect::Publish(t)] => Some(t[0].value.clone()),
            _ => None,
        };
        assert_eq!(target(&mut m), None, "EAPOL names no host");
        let far: Vec<_> = (0..5)
            .map(|_| {
                press(&mut m, DeckKey::Up);
                target(&mut m)
            })
            .collect();
        let want = ["2001:db8::1", "10.0.20.1", "104.18.4.159", "104.18.4.159", "10.0.20.1"];
        assert_eq!(far, want.map(|w| Some(w.to_string())), "never this device, multicast or broadcast");

        // New packets do not move the selection, even when old ones are dropped.
        let at = m.raw[m.navs[0].sel].text.clone();
        m.apply(Msg::RawLines { gen: 1, lines: vec!["IP 1.1.1.1 > 2.2.2.2: tcp 0".into(); MAX_RAW - 6] });
        assert_eq!(m.raw.len(), MAX_RAW);
        assert_eq!(m.raw[m.navs[0].sel].text, at);
        for _ in 0..MAX_RAW {
            press(&mut m, DeckKey::PageDown);
        }
        m.apply(Msg::RawLines { gen: 1, lines: vec!["IP 3.3.3.3 > 4.4.4.4: tcp 0".into()] });
        assert_eq!(m.navs[0].sel, m.raw.len() - 1, "at the end, it follows again");
    }

    #[test]
    fn recording_is_independent_of_the_view() {
        let mut m = idle();
        let mut out = Vec::new();
        m.start(&mut out);
        assert_eq!(press(&mut m, DeckKey::Soft(3)), [Effect::Record { iface: "eth0".into() }]);
        m.apply(Msg::Recording(Ok("/c/raw_eth0_1.pcap".into())));
        assert_eq!(labels(&m)[3], "StopRec");
        assert!(m.render().text().contains("REC /c/raw_eth0_1.pcap"));
        assert_eq!(press(&mut m, DeckKey::Soft(4)), [Effect::Stop], "Pause leaves the recording alone");
        for _ in Lens::ALL {
            press(&mut m, DeckKey::Right);
            assert_eq!(m.render().chips[0].text, "[REC]", "shown in every lens");
            assert_eq!(labels(&m)[3], "StopRec");
            assert_eq!(press(&mut m, DeckKey::Soft(3)), [Effect::StopRecord]);
        }
        assert_eq!(press(&mut m, DeckKey::Esc), [Effect::StopRecord, Effect::Quit]);
        m.apply(Msg::Recorded { said: "Saved /c/raw_eth0_1.pcap".into(), ok: true });
        assert_eq!(labels(&m)[3], "Record");
        assert!(m.render().text().contains("Saved /c/raw_eth0_1.pcap"));

        m.apply(Msg::Recording(Err(cz_hub::vault::LOCKED.into())));
        assert_eq!((m.toast.as_str(), m.recording), (cz_hub::vault::LOCKED, false));
    }

    fn pkt(t: f64, src: &str, len: u32) -> Pkt {
        Pkt { t, src: src.into(), dst: "10.0.0.1".into(), len, ..Default::default() }
    }

    fn cells(m: &Model) -> Vec<String> {
        let s = m.render();
        let t = s.table().unwrap();
        t.rows[t.selected as usize].cells.clone()
    }

    #[test]
    fn the_cursor_stays_on_its_row_in_every_lens() {
        let mut m = idle();
        m.lens = Lens::Talkers;
        m.start(&mut Vec::new());
        let send = |m: &mut Model, pkts: Vec<Pkt>| m.apply(Msg::Packets { gen: 1, pkts });
        let host = |t, name: &str| Pkt { sni: Some(name.into()), ..pkt(t, "10.0.0.7", 60) };
        let arp = |t, n: u8| {
            let ip = format!("10.0.0.{n}");
            Pkt { t, arp_op: Some(2), arp_ip: ip, arp_mac: "aa:aa:aa:aa:aa:aa".into(), arp_gratuitous: true, ..Default::default() }
        };

        // The second talker falls behind three others, and then all of them go quiet.
        send(&mut m, vec![pkt(1.0, "10.0.0.2", 900), pkt(1.0, "10.0.0.3", 500), pkt(1.0, "10.0.0.4", 100)]);
        press(&mut m, DeckKey::Down);
        assert_eq!(cells(&m)[0], "10.0.0.3");
        send(&mut m, vec![pkt(2.0, "10.0.0.4", 5000), pkt(2.0, "10.0.0.5", 4000), pkt(2.0, "10.0.0.6", 3000)]);
        assert_eq!((m.navs[1].sel, cells(&m)[0].as_str()), (4, "10.0.0.3"));
        send(&mut m, vec![pkt(6.5, "10.0.0.3", 10)]);
        assert_eq!(cells(&m)[0], "10.0.0.3");
        m.tick(8.0);
        assert_eq!((m.navs[1].sel, cells(&m)[0].as_str()), (0, "10.0.0.3"), "the only one that still sends");

        send(&mut m, vec![host(9.0, "a.example"), host(10.0, "b.example"), host(11.0, "c.example")]);
        m.lens = Lens::Hosts;
        press(&mut m, DeckKey::Down);
        assert_eq!(cells(&m)[0], "b.example");
        send(&mut m, vec![host(12.0, "d.example"), host(13.0, "a.example")]);
        assert_eq!((m.navs[3].sel, cells(&m)[0].as_str()), (3, "b.example"));
        send(&mut m, vec![host(14.0, "b.example")]);
        assert_eq!((m.navs[3].sel, cells(&m)[0].as_str()), (0, "b.example"));

        send(&mut m, vec![arp(15.0, 1), arp(16.0, 2), arp(17.0, 3)]);
        m.lens = Lens::Anomalies;
        press(&mut m, DeckKey::Down);
        assert!(cells(&m)[2].starts_with("10.0.0.2 "));
        // The same event again is another row.
        send(&mut m, vec![arp(18.0, 2), arp(19.0, 9)]);
        assert_eq!(m.navs[4].sel, 3);
        assert_eq!(cells(&m)[0], "00:00:16");
        let out = press(&mut m, DeckKey::Enter);
        assert!(matches!(&out[..], [Effect::Publish(t)] if t[0].value == "10.0.0.2"), "{out:?}");

        // From the top it follows what is new.
        press(&mut m, DeckKey::Home);
        send(&mut m, vec![arp(20.0, 8)]);
        assert!(cells(&m)[2].starts_with("10.0.0.8 "));
    }

    #[test]
    fn the_names_keep_their_cursor_too() {
        let mut m = model();
        m.lens = Lens::Names;
        press(&mut m, DeckKey::End);
        let at = cells(&m);
        m.apply(Msg::Packets {
            gen: 1,
            pkts: pkts("tshark_ek_fields_ext.jsonl")
                .into_iter()
                .map(|p| Pkt { t: p.t + 100.0, names: p.names.iter().map(|n| format!("x-{n}")).collect(), ..p })
                .collect(),
        });
        assert_eq!(cells(&m), at);
        assert!(m.names.len() > m.navs[2].rows);
    }

    #[test]
    fn another_interface_starts_from_nothing() {
        let arp = |t, mac: &str| Pkt { t, arp_op: Some(2), arp_ip: "10.0.0.1".into(), arp_mac: mac.into(), ..Default::default() };
        let mut m = model();
        m.apply(Msg::Packets { gen: 1, pkts: vec![arp(9e9, "aa:aa:aa:aa:aa:aa")] });
        m.apply(Msg::Recording(Ok("/c/raw_eth0_1.pcap".into())));
        press(&mut m, DeckKey::Down);
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(
            matches!(&out[..], [Effect::StopRecord, Effect::Stop, Effect::Start { iface, ring: true, gen: 2, .. }] if iface == "wlan0"),
            "{out:?}"
        );
        assert_eq!(m.toast, "Iface wlan0");
        assert_eq!(m.total_pkts(), 0);
        for lens in &Lens::ALL[1..] {
            m.lens = *lens;
            assert!(m.render().table().unwrap().rows.is_empty(), "{lens:?}");
        }
        assert!(m.spark().0.is_empty());
        // The gateway of this network has another MAC, which is no attack.
        m.apply(Msg::Packets { gen: 2, pkts: vec![arp(9e9 + 1.0, "bb:bb:bb:bb:bb:bb")] });
        assert!(m.events.is_empty(), "{:?}", m.events);
        // The recording says how it ended, on the new page.
        m.apply(Msg::Recorded { said: "Saved /c/raw_eth0_1.pcap".into(), ok: true });
        assert!(!m.recording && m.raw.len() == 1);

        press(&mut m, DeckKey::Soft(4));
        let out = press(&mut m, DeckKey::Soft(4));
        assert!(matches!(&out[..], [Effect::Start { ring: true, .. }]), "{out:?}");
        assert_eq!(m.arp.len(), 1);

        let mut m = Model::new("eth0".into(), vec!["eth0".into()], vec![], false);
        m.start(&mut Vec::new());
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty());
        assert_eq!(m.toast, "Only eth0");
    }

    #[test]
    fn a_failed_ring_is_named_once_and_whole() {
        let mut m = model();
        m.apply(Msg::RingFailed { gen: 1, error: "dumpcap: no capture permission (setcap dumpcap)".into() });
        assert_eq!(m.toast, "Ring: no capture permission (setcap dumpcap)");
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

    #[test]
    fn custom_bpf_input_accepts_pasted_targets_and_clears_back_to_presets() {
        let mut m = idle();
        let mut out = Vec::new();
        m.start(&mut out);
        assert_eq!(press(&mut m, DeckKey::Search), vec![Effect::FocusInput { prompt: "BPF>".into(), initial: String::new() }]);
        let mut out = Vec::new();
        m.input_accepted("10.0.20.15", &mut out);
        assert_eq!(m.bpf_label(), "host 10.0.20.15");
        assert!(m.render().softkeys[2].active);
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Raw { bpf, .. }] if bpf == "host 10.0.20.15"), "{out:?}");
        let out = press(&mut m, DeckKey::Soft(2));
        assert!(m.custom_bpf.is_none());
        assert_eq!(m.bpf_label(), "All");
        assert!(matches!(&out[..], [Effect::StopRaw, Effect::Raw { bpf, .. }] if bpf.is_empty()));
    }
}
