//! cz-netmap state machine: the neighbors the kernel knows -> scan profiles ->
//! host list (with diff badges) -> services, plus a history view to compare any
//! two snapshots. Nothing is sent before the user picks a scan.

use cz_hub::{HubFile, Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::picker::{Entry, TargetPicker};
use cz_kit::screen::{Body, Col, Screen, Table};
use cz_kit::system::Neighbor;
use cz_kit::{Chip, ListNav, Row, Softkey, Tone};

use crate::db::{ScanMeta, Store};
use crate::quick::{self, Range};
use crate::scan::{self, Change, Compared, Host, NmapEvent};

pub const APP: &str = "cz-netmap";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Net Map";
/// Longer than the header can show, so the panel cuts an error where it has to.
const TOAST: usize = 40;

/// `(slug, label, nmap args)`. The first runs without nmap.
pub const PRESETS: [(&str, &str, &[&str]); 4] = [
    (quick::SLUG, "Quick /24 (ARP+TCP)", &[]),
    ("sn", "Ping/ARP Sweep", &["-sn"]),
    ("F", "Fast Top-100", &["-F"]),
    ("sV", "Service Version", &["-sV", "--version-light"]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// The kernel's neighbors: read, never asked for.
    Live,
    Profiles,
    Hosts,
    Services,
    History,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Changed,
    Open,
}

impl Filter {
    const ALL: [Filter; 3] = [Filter::All, Filter::Changed, Filter::Open];

    fn step(self, by: usize) -> Self {
        Self::ALL[(self as usize + by) % Self::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Changed => "Changed",
            Filter::Open => "Open>0",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Scan { gen: u64, argv: Vec<String>, fixture: String },
    Quick { gen: u64, range: Range },
    Stop,
    Publish(Vec<Target>),
    FocusInput { prompt: String, initial: String },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Lines { gen: u64, lines: Vec<String> },
    /// What the quick sweep found.
    Found { gen: u64, events: Vec<NmapEvent> },
    Exited { gen: u64, code: Option<i32>, error: Option<String> },
}

/// The hosts of a scan, or of a snapshot from the history, against a baseline. Each has a
/// cursor and an open host of its own.
struct Results {
    cidr: String,
    preset: String,
    command: String,
    hosts: Vec<Host>,
    baseline: Option<ScanMeta>,
    baseline_hosts: Vec<Host>,
    /// The history could be read: no baseline means a first scan.
    history: bool,
    /// Diff rows, recomputed when hosts change.
    rows: Vec<(Host, Change)>,
    complete: bool,
    shown: Vec<usize>,
    nav: ListNav,
    open: Option<Host>,
    svc_nav: ListNav,
}

impl Results {
    fn new(cidr: &str, preset: &str, command: String, hosts: Vec<Host>, complete: bool) -> Self {
        Self {
            cidr: cidr.into(),
            preset: preset.into(),
            command,
            hosts,
            baseline: None,
            baseline_hosts: Vec::new(),
            history: true,
            rows: Vec::new(),
            complete,
            shown: Vec::new(),
            nav: ListNav::table(),
            open: None,
            svc_nav: ListNav::compact_table(),
        }
    }

    fn selected(&self) -> Option<&Host> {
        let k = *self.nav.selected(&self.shown)?;
        self.rows.get(k).map(|(h, _)| h)
    }

    /// Hosts change place while a scan runs. The cursor stays on its host, unless it is
    /// still at the top with nothing open.
    fn recompute(&mut self, filter: Filter) {
        let keep = self.selected().filter(|_| self.nav.sel > 0 || self.open.is_some()).map(|h| h.ip.clone());
        let compared = self.baseline.as_ref().map_or(Compared::None, |b| Compared::of(&b.preset, &self.preset));
        let base = self.baseline.as_ref().map(|_| self.baseline_hosts.as_slice());
        let mut rows = scan::diff(&self.hosts, base, &compared);
        if !self.complete {
            // Hosts not reached yet are not gone.
            rows.retain(|(_, c)| *c != Change::Gone);
        }
        self.rows = rows;
        self.show(filter, keep);
    }

    fn refilter(&mut self, filter: Filter) {
        let keep = self.selected().map(|h| h.ip.clone());
        self.show(filter, keep);
    }

    fn show(&mut self, filter: Filter, keep: Option<String>) {
        self.shown = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, (h, c))| match filter {
                Filter::All => true,
                Filter::Changed => *c != Change::Same,
                Filter::Open => !h.ports.is_empty(),
            })
            .map(|(i, _)| i)
            .collect();
        match keep.and_then(|ip| self.shown.iter().position(|&k| self.rows[k].0.ip == ip)) {
            Some(i) => self.nav.moved(i, self.shown.len()),
            None => self.nav.set_len(self.shown.len()),
        }
    }
}

pub struct Model {
    pub passive: bool,
    pub toast: String,
    pub now_unix: u64,
    /// nmap has raw-socket capabilities: pass `--privileged` (ARP sweep, SYN scan).
    pub privileged: bool,
    /// This device's addresses: a quick sweep of a large network takes its /24.
    pub own: Vec<std::net::Ipv4Addr>,
    neighbors: Vec<Neighbor>,
    live_nav: ListNav,
    pub stack: Vec<Level>,
    pub picker: TargetPicker,
    pub preset: usize,
    pub show_cmd: bool,
    pub filter: Filter,
    store: Store,
    gen: u64,
    running: bool,
    stream: scan::NmapStream,
    progress: Option<(String, f32)>,
    finished_ok: Option<bool>,
    error: Option<String>,
    /// The scan under way, or the last one.
    scan: Option<Results>,
    /// What the history opened. It is shown instead of the scan, until Back closes it.
    snapshot: Option<Results>,
    history: Vec<ScanMeta>,
    history_cidr: String,
    hist_nav: ListNav,
    mark: Option<i64>,
}

impl Model {
    pub fn new(store: Store, presets: Vec<Target>, passive: bool, privileged: bool, now_unix: u64) -> Self {
        let mut picker = TargetPicker::new(&[Kind::Cidr, Kind::Ip, Kind::Fqdn]);
        picker.set_presets(presets);
        Self {
            passive,
            toast: String::new(),
            now_unix,
            privileged,
            own: Vec::new(),
            neighbors: Vec::new(),
            live_nav: ListNav::compact_table(),
            stack: vec![Level::Live],
            picker,
            preset: 2,
            show_cmd: false,
            filter: Filter::All,
            store,
            gen: 0,
            running: false,
            stream: scan::NmapStream::default(),
            progress: None,
            finished_ok: None,
            error: None,
            scan: None,
            snapshot: None,
            history: Vec::new(),
            history_cidr: String::new(),
            hist_nav: ListNav::compact_table(),
            mark: None,
        }
    }

    pub fn level(&self) -> Level {
        *self.stack.last().unwrap_or(&Level::Live)
    }

    pub fn running(&self) -> bool {
        self.running
    }

    fn results(&self) -> Option<&Results> {
        self.snapshot.as_ref().or(self.scan.as_ref())
    }

    fn results_mut(&mut self) -> Option<&mut Results> {
        self.snapshot.as_mut().or(self.scan.as_mut())
    }

    pub fn refresh_hub(&mut self, f: &HubFile) {
        self.picker.refresh(f);
    }

    /// Move a history from before `~/captures`. Slow, so not before the first frame.
    pub fn adopt_old(&self) {
        self.store.adopt_old();
    }

    /// The kernel's neighbors now -> whether the list changed.
    pub fn set_neighbors(&mut self, now: Vec<Neighbor>) -> bool {
        if now == self.neighbors {
            return false;
        }
        let keep = self.live_nav.selected(&self.neighbors).map(|n| n.ip);
        self.neighbors = now;
        self.live_nav.set_len(self.neighbors.len());
        if let Some(i) = self.neighbors.iter().position(|n| Some(n.ip) == keep) {
            self.live_nav.select(i);
        }
        true
    }

    fn toast(&mut self, t: impl Into<String>) {
        self.toast = t.into();
    }

    /// The exact nmap argv for `target` with the selected preset. The target
    /// comes first so the 1-line preview never elides it.
    pub fn argv(&self, target: &str) -> Vec<String> {
        let mut v = vec!["nmap".to_string(), target.to_string()];
        v.extend(PRESETS[self.preset].2.iter().map(|s| s.to_string()));
        if self.privileged {
            v.push("--privileged".into());
        }
        v.extend(["-oX", "-", "--stats-every", "1s"].map(String::from));
        v
    }

    /// What a scan of `target` with the selected preset runs.
    fn command(&self, target: &str) -> String {
        if PRESETS[self.preset].0 == quick::SLUG {
            Range::parse(target, &self.own).map_or_else(|e| e.to_string(), |r| r.command())
        } else {
            self.argv(target).join(" ")
        }
    }

    fn selected_target(&self) -> Option<String> {
        self.picker.selected().map(|t| t.value.clone())
    }

    /// Scan `target` -> whether it can be scanned.
    fn start_scan(&mut self, target: &str, out: &mut Vec<Effect>) -> bool {
        if self.passive {
            self.toast("Passive: scan locked");
            return false;
        }
        let preset = PRESETS[self.preset].0.to_string();
        let command = self.command(target);
        let range = match (preset == quick::SLUG).then(|| Range::parse(target, &self.own)).transpose() {
            Ok(r) => r,
            Err(e) => {
                self.toast(e);
                return false;
            }
        };
        // The network that is really swept, so that its history is its own.
        let target = &range.as_ref().map_or(target.to_string(), |r| r.name.clone())[..];
        if self.running {
            out.push(Effect::Stop);
        }
        self.gen += 1;
        let loaded = self.store.with(|d| d.baseline(target, None));
        if let Err(e) = &loaded {
            self.toast(cz_kit::system::save_error("History", e, TOAST));
        }
        let mut results = Results::new(target, &preset, command, Vec::new(), false);
        results.history = loaded.is_ok();
        (results.baseline, results.baseline_hosts) = loaded.unwrap_or_default();
        self.scan = Some(results);
        self.snapshot = None;
        self.running = true;
        self.stream = scan::NmapStream::default();
        self.progress = None;
        self.finished_ok = None;
        self.error = None;
        // Back goes to where the scan was started from.
        let from = self.stack.iter().position(|l| !matches!(l, Level::Live | Level::Profiles)).unwrap_or(self.stack.len());
        self.stack.truncate(from);
        self.stack.push(Level::Hosts);
        out.push(match range {
            Some(range) => Effect::Quick { gen: self.gen, range },
            None => Effect::Scan {
                gen: self.gen,
                argv: self.argv(target),
                fixture: format!("netmap/nmap_{preset}_{}.xml", target.replace('/', "_")),
            },
        });
        true
    }

    /// Sweep one address with the quick preset, and leave the chosen one as it is.
    fn probe_host(&mut self, ip: &str, out: &mut Vec<Effect>) {
        let chosen = std::mem::replace(&mut self.preset, 0);
        self.start_scan(ip, out);
        self.preset = chosen;
    }

    /// Scan again what the host list shows, the same way.
    fn rescan(&mut self, out: &mut Vec<Effect>) {
        let Some(r) = self.results() else { return };
        let cidr = r.cidr.clone();
        if let Some(i) = PRESETS.iter().position(|p| p.0 == r.preset) {
            self.preset = i;
        }
        self.start_scan(&cidr, out);
    }

    /// Look at the open host again. A ping sweep knows no ports, so the quick
    /// one takes its place.
    fn rescan_host(&mut self, out: &mut Vec<Effect>) {
        let Some(r) = self.results() else { return };
        let Some(ip) = r.open.as_ref().map(|h| h.ip.clone()) else { return };
        let by = PRESETS.iter().position(|p| p.0 == r.preset && p.0 != "sn");
        let chosen = std::mem::replace(&mut self.preset, by.unwrap_or(0));
        self.start_scan(&ip, out);
        self.preset = chosen;
    }

    fn stop(&mut self, out: &mut Vec<Effect>) {
        if self.running {
            self.gen += 1;
            out.push(Effect::Stop);
            self.running = false;
            self.progress = None;
            self.finished_ok = None;
            self.toast("Stopped: not saved");
        }
    }

    pub fn set_passive(&mut self, passive: bool, out: &mut Vec<Effect>) -> bool {
        if passive == self.passive {
            return false;
        }
        self.passive = passive;
        if passive && self.running {
            self.gen += 1;
            self.running = false;
            self.progress = None;
            self.finished_ok = None;
            self.toast("Stopped by Passive");
            out.push(Effect::Stop);
        }
        true
    }

    fn selected_host(&self) -> Option<&Host> {
        self.results()?.selected()
    }

    fn open_history(&mut self, cidr: String) {
        // From a snapshot, this is the way back to the list that it came from.
        if let Some(at) = self.stack.iter().position(|l| *l == Level::History) {
            self.stack.truncate(at + 1);
            self.snapshot = None;
            return;
        }
        match self.store.with(|d| d.history(&cidr)) {
            Ok(h) => self.history = h,
            Err(e) => {
                self.toast(cz_kit::system::save_error("History", &e, TOAST));
                return;
            }
        }
        self.history_cidr = cidr;
        self.hist_nav.set_len(self.history.len());
        self.hist_nav.home();
        self.mark = None;
        self.stack.push(Level::History);
    }

    /// A scan of `cidr` was saved, perhaps below a list of that network. The cursor stays on
    /// its scan, unless it is still at the top with nothing open.
    fn refresh_history(&mut self, cidr: &str) {
        if !self.stack.contains(&Level::History) || self.history_cidr != cidr {
            return;
        }
        let Ok(history) = self.store.with(|d| d.history(cidr)) else { return };
        let keep = self.hist_nav.selected(&self.history).filter(|_| self.hist_nav.sel > 0 || self.snapshot.is_some()).map(|m| m.id);
        self.history = history;
        match keep.and_then(|id| self.history.iter().position(|m| m.id == id)) {
            Some(at) => self.hist_nav.moved(at, self.history.len()),
            None => self.hist_nav.set_len(self.history.len()),
        }
    }

    /// Show snapshot `other` diffed against `base` (or its predecessor).
    fn open_snapshot(&mut self, other: &ScanMeta, base: Option<ScanMeta>) {
        let loaded = self.store.with(|d| {
            let hosts = d.hosts(other.id)?;
            Ok((hosts, match base {
                Some(b) => {
                    let of_base = d.hosts(b.id)?;
                    (Some(b), of_base)
                }
                None => d.baseline(&other.cidr, Some(other.id))?,
            }))
        });
        let (hosts, (baseline, baseline_hosts)) = match loaded {
            Ok(l) => l,
            Err(e) => {
                self.toast(cz_kit::system::save_error("History", &e, TOAST));
                return;
            }
        };
        let mut r = Results::new(&other.cidr, &other.preset, other.command.clone(), hosts, true);
        (r.baseline, r.baseline_hosts) = (baseline, baseline_hosts);
        r.recompute(self.filter);
        if self.running {
            self.toast("Scan continues");
        }
        self.snapshot = Some(r);
        self.stack.push(Level::Hosts);
    }

    fn publish_host(&mut self, h: &Host, label: String, out: &mut Vec<Effect>) {
        let mut ts = vec![Target::new(Kind::Ip, &h.ip, APP, &label)];
        if !h.hostname.is_empty() {
            if let Some(t) = Target::parse(&h.hostname, APP, &label) {
                ts.push(t);
            }
        }
        out.push(Effect::Publish(ts));
        self.toast("Sent to hub");
    }

    fn nav_key(&mut self, k: DeckKey) -> bool {
        match self.level() {
            Level::Live => self.live_nav.key(k),
            Level::Profiles => self.picker.key(k),
            Level::Hosts => self.results_mut().is_some_and(|r| r.nav.key(k)),
            Level::Services => self.results_mut().is_some_and(|r| r.svc_nav.key(k)),
            Level::History => self.hist_nav.key(k),
        }
    }

    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        match k {
            k if self.nav_key(k) => {}
            DeckKey::Left | DeckKey::Right if self.level() == Level::Profiles => {
                let d = if k == DeckKey::Left { PRESETS.len() - 1 } else { 1 };
                self.preset = (self.preset + d) % PRESETS.len();
            }
            DeckKey::Left | DeckKey::Right if self.level() == Level::Hosts => {
                self.filter = self.filter.step(if k == DeckKey::Left { Filter::ALL.len() - 1 } else { 1 });
                let filter = self.filter;
                if let Some(r) = self.results_mut() {
                    r.refilter(filter);
                }
            }
            DeckKey::Search if matches!(self.level(), Level::Live | Level::Profiles) => {
                if self.level() == Level::Live {
                    self.stack.push(Level::Profiles);
                }
                self.ask_target(String::new(), out);
            }
            DeckKey::TypeChar(c) if self.level() == Level::Profiles => self.ask_target(c.to_string(), out),
            DeckKey::Back | DeckKey::Esc => self.back(k == DeckKey::Esc, out),
            DeckKey::Enter => self.enter(out),
            DeckKey::Soft(n) => {
                let keys = self.softkeys();
                match keys.get(n as usize) {
                    Some(s) if s.usable() => self.soft(n, out),
                    Some(s) if s.locked => self.toast("Passive: scan locked"),
                    _ => {}
                }
            }
            _ => return false,
        }
        true
    }

    fn ask_target(&mut self, initial: String, out: &mut Vec<Effect>) {
        self.picker.set_filter(&initial);
        out.push(Effect::FocusInput { prompt: "Scan>".into(), initial });
    }

    fn enter(&mut self, out: &mut Vec<Effect>) {
        match self.level() {
            Level::Live => match self.live_nav.selected(&self.neighbors).map(|n| n.ip.to_string()) {
                Some(ip) => self.probe_host(&ip, out),
                None => self.toast("No neighbors yet"),
            },
            Level::Profiles => match self.selected_target() {
                Some(t) => {
                    self.start_scan(&t, out);
                }
                None => self.toast("Type a target"),
            },
            Level::Hosts => {
                let Some(r) = self.results_mut() else { return };
                if let Some(h) = r.selected().cloned() {
                    r.svc_nav = ListNav::compact_table();
                    r.svc_nav.set_len(h.ports.len());
                    r.open = Some(h);
                    self.stack.push(Level::Services);
                }
            }
            Level::Services => self.pivot_service(out),
            Level::History => {
                if let Some(other) = self.hist_nav.selected(&self.history).cloned() {
                    let base = self.mark.filter(|&m| m != other.id).and_then(|m| self.history.iter().find(|h| h.id == m).cloned());
                    self.open_snapshot(&other, base);
                }
            }
        }
    }

    fn pivot_service(&mut self, out: &mut Vec<Effect>) {
        let Some(r) = self.results() else { return };
        let Some(h) = r.open.clone() else { return };
        let label = match r.svc_nav.selected(&h.ports) {
            Some(p) if !p.service.is_empty() => format!("{}/{}", p.port, p.service),
            Some(p) => format!("{}/{}", p.port, p.proto),
            None => "netmap host".into(),
        };
        self.publish_host(&h, label, out);
    }

    fn soft(&mut self, n: u8, out: &mut Vec<Effect>) {
        let Some(label) = self.softkeys().get(n as usize).map(|k| k.label.clone()) else { return };
        match label.as_str() {
            "Close" | "Back" => self.back(true, out),
            "Scan" => match self.level() {
                Level::Live => self.stack.push(Level::Profiles),
                Level::Hosts => self.rescan(out),
                Level::Services => self.rescan_host(out),
                _ => self.enter(out),
            },
            "Ports" | "Diff" => self.enter(out),
            "Results" => self.stack.push(Level::Hosts),
            "Stop" => self.stop(out),
            "Cmd" => self.show_cmd = !self.show_cmd,
            "Type" => self.ask_target(String::new(), out),
            "Pivot" if self.level() == Level::Live => {
                if let Some(n) = self.live_nav.selected(&self.neighbors) {
                    out.push(Effect::Publish(vec![Target::new(Kind::Ip, n.ip.to_string(), APP, "ARP neighbor")]));
                    self.toast("Sent to hub");
                }
            }
            "Pivot" if self.level() == Level::Services => self.pivot_service(out),
            "Pivot" => {
                if let Some(h) = self.selected_host().cloned() {
                    let label = if h.hostname.is_empty() { h.vendor.clone() } else { h.hostname.clone() };
                    self.publish_host(&h, label, out);
                }
            }
            "Mark" => {
                if let Some(m) = self.hist_nav.selected(&self.history) {
                    self.mark = if self.mark == Some(m.id) { None } else { Some(m.id) };
                }
            }
            "Hist" if self.level() == Level::Profiles => {
                if let Some(t) = self.selected_target() {
                    self.open_history(t);
                }
            }
            "Hist" => {
                if let Some(c) = self.results().map(|r| r.cidr.clone()) {
                    self.open_history(c);
                }
            }
            _ => {}
        }
    }

    /// Back out one level; at the top, `quit` (Esc, Close) leaves the app.
    fn back(&mut self, quit: bool, out: &mut Vec<Effect>) {
        if self.stack.len() > 1 {
            match self.stack.pop() {
                Some(Level::Services) => {
                    if let Some(r) = self.results_mut() {
                        r.open = None;
                    }
                }
                Some(Level::Hosts) => self.snapshot = None,
                _ => {}
            }
        } else if quit {
            out.push(Effect::Quit);
        }
    }

    pub fn input_accepted(&mut self, text: &str, out: &mut Vec<Effect>) {
        let entry = self.picker.accept(text, APP);
        self.picker.set_filter("");
        match entry {
            Some(Entry::Listed(t)) => {
                self.start_scan(&t.value, out);
            }
            Some(Entry::Typed(mut t)) => {
                if self.start_scan(&t.value, out) {
                    t.label = "custom scan".into();
                    out.push(Effect::Publish(vec![t]));
                }
            }
            None if text.trim().is_empty() => {}
            None => self.toast("Not a CIDR, IP or host"),
        }
    }

    pub fn input_edited(&mut self, text: &str) {
        self.picker.set_filter(text);
    }

    pub fn input_cancelled(&mut self) {
        self.picker.set_filter("");
    }

    pub fn apply(&mut self, m: Msg) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.passive {
            return out;
        }
        match m {
            Msg::Lines { gen, lines } if gen == self.gen => {
                let events = lines.iter().flat_map(|l| self.stream.feed_line(l)).collect();
                self.take(events);
            }
            Msg::Found { gen, events } if gen == self.gen => self.take(events),
            Msg::Exited { gen, code, error } if gen == self.gen => {
                let was_running = self.running;
                self.running = false;
                self.progress = None;
                if !was_running {
                    return out;
                }
                if self.finished_ok == Some(true) {
                    self.finish(&mut out);
                } else {
                    self.error = Some(error.unwrap_or_else(|| format!("Scan exited {code:?}")));
                    self.toast("Scan failed");
                }
            }
            _ => {}
        }
        out
    }

    fn take(&mut self, events: Vec<NmapEvent>) {
        let mut changed = false;
        for e in events {
            match e {
                NmapEvent::Host(h) => {
                    if let Some(r) = &mut self.scan {
                        r.hosts.push(h);
                        changed = true;
                    }
                }
                NmapEvent::Progress(t, p) => self.progress = Some((t, p)),
                NmapEvent::Finished(ok) => self.finished_ok = Some(ok),
            }
        }
        if changed {
            if let Some(r) = &mut self.scan {
                r.recompute(self.filter);
            }
        }
    }

    /// A scan completed: mark gone hosts, save the snapshot, share findings.
    fn finish(&mut self, out: &mut Vec<Effect>) {
        let Some(r) = &mut self.scan else { return };
        r.complete = true;
        r.hosts.sort_by_key(Host::ip_key);
        r.recompute(self.filter);
        let (cidr, preset, command, hosts) = (r.cidr.clone(), r.preset.clone(), r.command.clone(), r.hosts.clone());
        let saved = self.store.with(|d| d.save_scan(&cidr, &preset, self.now_unix, &command, &hosts));
        self.toast(match saved {
            Ok(_) => format!("Saved: {} up", hosts.len()),
            Err(e) => cz_kit::system::save_error("Save", &e, TOAST),
        });
        self.refresh_history(&cidr);
        let mut ts = Vec::new();
        if let Some(t) = Target::parse(&cidr, APP, &format!("netmap {} up", hosts.len())) {
            ts.push(t);
        }
        let mut open: Vec<&Host> = hosts.iter().filter(|h| !h.ports.is_empty()).collect();
        open.sort_by_key(|h| std::cmp::Reverse(h.ports.len()));
        for h in open.into_iter().take(8) {
            let label = format!("{} open", h.ports.len());
            ts.push(Target::new(Kind::Ip, &h.ip, APP, label));
        }
        if !ts.is_empty() {
            out.push(Effect::Publish(ts));
        }
    }

    /// `[4]` leaves, `[8]` is the main action (`Stop` while a scan runs), and
    /// Left and Right step the preset or the filter in the header.
    pub fn softkeys(&self) -> Vec<Softkey> {
        let s = self.passive;
        let stop_or = |k: Softkey| if self.running { Softkey::new("Stop").active(true) } else { k };
        let cmd = Softkey::new("Cmd").active(self.show_cmd);
        match self.level() {
            Level::Live => vec![
                Softkey::close(false),
                Softkey::probe("Ports", s).enabled(!self.neighbors.is_empty()),
                Softkey::new("Pivot").enabled(!self.neighbors.is_empty()),
                if self.scan.is_some() { Softkey::new("Results") } else { Softkey::none() },
                stop_or(Softkey::new("Scan")),
            ],
            Level::Profiles => {
                vec![Softkey::close(true), cmd, Softkey::new("Type"), Softkey::new("Hist"), stop_or(Softkey::probe("Scan", s))]
            }
            Level::Hosts => vec![
                Softkey::close(true),
                cmd,
                Softkey::new("Pivot").enabled(self.results().is_some_and(|r| !r.shown.is_empty())),
                Softkey::new("Hist"),
                stop_or(Softkey::probe("Scan", s)),
            ],
            Level::Services => vec![
                Softkey::close(true),
                cmd,
                Softkey::new("Pivot"),
                Softkey::new("Hist"),
                stop_or(Softkey::probe("Scan", s)),
            ],
            Level::History => vec![
                Softkey::close(true),
                Softkey::none(),
                Softkey::none(),
                Softkey::new("Mark").enabled(!self.history.is_empty()).active(self.mark.is_some()),
                Softkey::new("Diff").enabled(!self.history.is_empty()),
            ],
        }
    }

    const LIVE_COLS: &'static [Col] = &[("Neighbor", 6, 100, false), ("MAC", 110, 124, false), ("Iface", 238, 70, false)];
    const HOST_COLS: &'static [Col] =
        &[("Host", 6, 88, false), ("Ports", 98, 28, true), ("Name / Vendor", 132, 116, false)];
    const SVC_COLS: &'static [Col] = &[("Port", 6, 58, false), ("Service", 68, 72, false), ("Product / Version", 144, 164, false)];
    const HIST_COLS: &'static [Col] = &[("When (UTC)", 6, 118, false), ("Preset", 128, 38, false), ("Up", 170, 28, true)]; // not-a-panel-dimension

    pub fn search_view(&self) -> bool {
        self.level() == Level::Profiles
    }

    pub fn render(&self) -> Screen {
        let (title, body) = match self.level() {
            Level::Live => {
                let t = Table::windowed(Self::LIVE_COLS, &self.live_nav, |i| {
                    let n = &self.neighbors[i];
                    Row::new([n.ip.to_string(), n.mac.clone(), fit_px(&n.iface, 70)])
                })
                .empty("No neighbors yet");
                (format!("Neighbors: {}", self.neighbors.len()), Body::Table(t))
            }
            Level::Profiles => {
                let (slug, label, args) = PRESETS[self.preset];
                let header = if self.show_cmd {
                    self.selected_target().map(|t| self.command(&t)).unwrap_or_else(|| "No target".into())
                } else if args.is_empty() {
                    format!("Preset < {label} >")
                } else {
                    format!("Preset < {label} -{slug} >")
                };
                let mut t = Table::windowed(TargetPicker::COLUMNS, &self.picker.nav, |_| Row::default())
                    .header(header)
                    .empty(if self.picker.filter.is_empty() { "No targets" } else { "No saved target matches" });
                t.rows = self.picker.visible_rows();
                ("Scan profile".to_string(), Body::Table(t))
            }
            Level::Hosts => (self.results().map(|r| r.cidr.clone()).unwrap_or_default(), Body::Table(self.host_table())),
            Level::Services => {
                let r = self.results();
                let h = r.and_then(|r| r.open.clone()).unwrap_or_default();
                let header = if self.show_cmd {
                    r.map(|r| r.command.clone()).unwrap_or_default()
                } else {
                    [h.ip.as_str(), h.hostname.as_str(), h.mac.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ")
                };
                let empty = if r.is_some_and(|r| r.preset == "sn") {
                    "Ping sweep: no ports probed"
                } else {
                    "No open ports"
                };
                let nav = r.map_or_else(ListNav::compact_table, |r| r.svc_nav);
                let t = Table::windowed(Self::SVC_COLS, &nav, |i| {
                    let p = &h.ports[i];
                    let pv = p.product_version();
                    Row::new([
                        fit_px(&format!("{}/{}", p.port, p.proto), 58),
                        fit_px(if p.service.is_empty() { "?" } else { &p.service }, 72),
                        fit_px(if pv.is_empty() { "-" } else { &pv }, 164),
                    ])
                })
                .header(header)
                .empty(empty);
                (h.ip.clone(), Body::Table(t))
            }
            Level::History => {
                let t = Table::windowed(Self::HIST_COLS, &self.hist_nav, |i| {
                    let m = &self.history[i];
                    let row = Row::new([cz_kit::system::rfc3339(m.timestamp).replace('T', " ").trim_end_matches('Z').to_string(), m.preset.clone(), m.hosts_up.to_string()]);
                    if self.mark == Some(m.id) {
                        row.badge("[BASE]", Tone::Accent)
                    } else {
                        row
                    }
                })
                .badge(254, 54)
                .header(if self.mark.is_some() { "Compare with BASE" } else { "Compare with the scan before" })
                .empty("No saved scans for this target");
                (format!("Hist {}", self.history_cidr), Body::Table(t))
            }
        };
        let chips = if self.passive {
            vec![Chip::new("[PASSIVE]", Tone::Warn)]
        } else if self.running {
            vec![Chip::new("[ACTIVE]", Tone::Warn)]
        } else {
            vec![Chip::new("[IDLE]", Tone::Ok)]
        };
        Screen {
            title,
            chips,
            softkeys: self.softkeys(),
            busy: self.running,
            search_view: self.search_view(),
            progress: match (&self.progress, self.running) {
                (Some((_, p)), true) => format!("{p:.0}%"),
                _ => String::new(),
            },
            toast: self.toast.clone(),
            body,
            popup: None,
            keep_awake: false,
        }
    }

    fn host_table(&self) -> Table {
        let Some(r) = self.results() else {
            return Table::default().empty("No scan");
        };
        // The scan goes on under a snapshot, which has nothing to do with it.
        let running = self.running && self.snapshot.is_none();
        let error = self.error.as_ref().filter(|_| self.snapshot.is_none());
        let header = if self.show_cmd {
            r.command.clone()
        } else {
            let count = |is: fn(&Change) -> bool| r.rows.iter().filter(|(_, c)| is(c)).count();
            let mut h = format!("{} up  {}{}", r.hosts.len(), if r.preset == quick::SLUG { "" } else { "-" }, r.preset);
            if r.baseline.is_some() {
                h.push_str(&format!("  +{} -{} Δ{}", count(|c| *c == Change::New), count(|c| *c == Change::Gone), count(|c| c.of_ports())));
            } else {
                h.push_str(if r.history { "  first scan" } else { "  no history" });
            }
            if let Some((task, _)) = self.progress.as_ref().filter(|_| running) {
                h.push_str("  ");
                h.push_str(task);
            }
            h.push_str(&format!("  < {} >", self.filter.label()));
            h
        };
        let probed = r.preset != "sn";
        let empty = match (error, running) {
            (Some(e), _) => e.clone(),
            (None, true) => "Scanning…".to_string(),
            (None, false) if self.filter != Filter::All => format!("No hosts match [{}]", self.filter.label()),
            (None, false) => "No hosts up".to_string(),
        };
        Table::windowed(Self::HOST_COLS, &r.nav, |i| {
            let (h, c) = &r.rows[r.shown[i]];
            let name = if !h.hostname.is_empty() { h.hostname.as_str() } else { h.vendor.as_str() };
            let row = Row::new([
                fit_px(&h.ip, 88),
                if probed || *c == Change::Gone { h.ports.len().to_string() } else { "-".into() },
                fit_px(name, 116),
            ]);
            let sub = match (h.hostname.is_empty(), h.mac.is_empty()) {
                (false, false) => format!("{} {}", h.mac, h.vendor),
                (true, false) => h.mac.clone(),
                _ => String::new(),
            };
            let row = if sub.is_empty() { row } else { row.sub(fit_px(&sub, 300)) };
            let tone = match c {
                Change::New => Tone::Ok,
                Change::Gone => Tone::Bad,
                Change::Ports | Change::PortsOpened | Change::PortsClosed => Tone::Warn,
                Change::Same => Tone::Fg,
            };
            let row = if *c == Change::Gone { row.tone(Tone::Dim) } else { row };
            row.badge(c.badge(), tone)
        })
        .badge(252, 56)
        .header(header)
        .empty(empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::{locked_store, temp_store};
    use cz_runner::fixture::read_fixture;

    const NET: &str = "10.0.20.0/24";

    fn fx(n: &str) -> String {
        read_fixture(&format!("netmap/{n}")).unwrap()
    }

    fn model_with_baseline() -> Model {
        let store = temp_store();
        let (prev, _) = scan::parse_document(&fx("nmap_F_10.0.20.0_24_prev.xml"));
        store.with(|d| d.save_scan(NET, "F", 1_796_000_000, "nmap -F", &prev)).unwrap();
        let presets = vec![Target::new(Kind::Cidr, NET, APP, "eth0 network"), Target::new(Kind::Cidr, "10.55.0.0/24", APP, "usb0")];
        let mut m = Model::new(store, presets, false, true, 1_796_342_400);
        m.set_neighbors(neighbors(&[5, 9]));
        press(&mut m, DeckKey::Soft(4));
        assert_eq!(m.level(), Level::Profiles);
        m
    }

    fn neighbors(last: &[u8]) -> Vec<Neighbor> {
        last.iter().map(|n| Neighbor { ip: [10, 0, 20, *n].into(), mac: format!("aa:bb:cc:00:00:{n:02x}"), iface: "lan0".into() }).collect()
    }

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    /// Every host row's text, paging through the 4-row window and back.
    fn all_text(m: &mut Model) -> String {
        let mut text = m.render().text();
        for _ in 0..4 {
            press(m, DeckKey::PageDown);
            text.push_str(&m.render().text());
        }
        for _ in 0..4 {
            press(m, DeckKey::PageUp);
        }
        text
    }

    fn feed(m: &mut Model, gen: u64, fixture: &str) -> Vec<Effect> {
        let lines = fx(fixture).lines().map(String::from).collect();
        m.apply(Msg::Lines { gen, lines });
        m.apply(Msg::Exited { gen, code: Some(0), error: None })
    }

    #[test]
    fn presets_and_command_preview() {
        let mut m = model_with_baseline();
        assert!(m.render().table().unwrap().header.contains("Fast Top-100 -F"));
        press(&mut m, DeckKey::Left);
        assert!(m.render().table().unwrap().header.contains("Ping/ARP Sweep -sn"));
        press(&mut m, DeckKey::Soft(1));
        assert_eq!(m.render().table().unwrap().header, "nmap 10.0.20.0/24 -sn --privileged -oX - --stats-every 1s");
        m.privileged = false;
        press(&mut m, DeckKey::Left);
        assert_eq!(m.render().table().unwrap().header, "ping 10.0.20.0/24 + tcp 22,53,80,443,445,3389,8080,8899");
        press(&mut m, DeckKey::Soft(1));
        assert_eq!(m.render().table().unwrap().header, "Preset < Quick /24 (ARP+TCP) >");
        press(&mut m, DeckKey::Left);
        assert_eq!(m.argv(NET).join(" "), "nmap 10.0.20.0/24 -sV --version-light -oX - --stats-every 1s");
    }

    #[test]
    fn scan_diff_save_and_publish() {
        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let [Effect::Scan { gen, argv, fixture }] = &out[..] else { panic!("{out:?}") };
        assert_eq!(fixture, "netmap/nmap_F_10.0.20.0_24.xml");
        assert_eq!(argv[0], "nmap");
        assert_eq!(m.level(), Level::Hosts);
        let gen = *gen;

        // Mid-scan: progress in the strip, no premature GONE rows.
        let text = fx("nmap_F_10.0.20.0_24.xml");
        let first: Vec<String> = text.lines().take(25).map(String::from).collect();
        m.apply(Msg::Lines { gen, lines: first });
        let s = m.render();
        assert!(s.busy);
        assert!(s.progress.ends_with('%'), "{:?}", s.progress);
        assert!(!s.text().contains("[-GONE]"));

        let rest: Vec<String> = text.lines().skip(25).map(String::from).collect();
        m.apply(Msg::Lines { gen, lines: rest });
        let out = m.apply(Msg::Exited { gen, code: Some(0), error: None });
        let s = m.render();
        assert!(!s.busy);
        assert_eq!(s.toast, "Saved: 4 up");
        let text = all_text(&mut m);
        assert!(text.contains("+1 -1 Δ1"), "{text}");
        assert!(text.contains("[+NEW]") && text.contains("[-GONE]") && text.contains("[+PORT]"), "{text}");
        let [Effect::Publish(ts)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(ts[0].value, NET);
        assert!(ts.iter().skip(1).all(|t| t.kind == Kind::Ip && t.source == APP));

        // Filter: changed only.
        assert!(m.render().table().unwrap().header.ends_with("< All >"));
        press(&mut m, DeckKey::Right);
        let t = m.render();
        assert!(t.table().unwrap().rows.iter().all(|r| !r.badge.is_empty()), "{}", t.text());
        assert!(t.table().unwrap().header.ends_with("< Changed >"));
        press(&mut m, DeckKey::Left);
        assert_eq!(m.filter, Filter::All);
    }

    #[test]
    fn services_drilldown_and_pivot() {
        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        feed(&mut m, gen, "nmap_F_10.0.20.0_24.xml");
        // First host is the gateway with 53/80/443.
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::Services);
        let s = m.render();
        assert_eq!(s.title, "10.0.20.1");
        assert!(s.text().contains("443/tcp | https"), "{}", s.text());
        press(&mut m, DeckKey::Down);
        let out = press(&mut m, DeckKey::Enter);
        let [Effect::Publish(ts)] = &out[..] else { panic!("{out:?}") };
        assert_eq!((ts[0].kind, ts[0].value.as_str()), (Kind::Ip, "10.0.20.1"));
        assert_eq!(ts[1].value, "gw.corp.lan");
        assert!(ts[0].label.contains('/'));
        press(&mut m, DeckKey::Back);
        assert_eq!(m.level(), Level::Hosts);
    }

    #[test]
    fn history_compare_two_snapshots() {
        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        feed(&mut m, gen, "nmap_F_10.0.20.0_24.xml");
        press(&mut m, DeckKey::Soft(3));
        assert_eq!(m.level(), Level::History);
        assert_eq!(m.render().table().unwrap().total, 2);
        // Mark the older one as base, then diff the newer against it.
        press(&mut m, DeckKey::Down);
        press(&mut m, DeckKey::Soft(3));
        assert!(m.render().text().contains("[BASE]"));
        press(&mut m, DeckKey::Up);
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::Hosts);
        let text = all_text(&mut m);
        assert!(text.contains("[+NEW]") && text.contains("[-GONE]"), "{text}");
        // The older snapshot on its own has nothing before it.
        press(&mut m, DeckKey::Back);
        press(&mut m, DeckKey::Down);
        press(&mut m, DeckKey::Soft(3));
        press(&mut m, DeckKey::Enter);
        assert!(m.render().text().contains("first scan"));
    }

    #[test]
    fn a_scan_goes_on_under_an_open_snapshot() {
        let mut m = model_with_baseline();
        m.preset = 0;
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Quick { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let gen = *gen;
        let host = |n: u8| NmapEvent::Host(Host { ip: format!("10.0.20.{n}"), ..Host::default() });
        m.apply(Msg::Found { gen, events: vec![host(1), host(200)] });

        press(&mut m, DeckKey::Soft(3));
        press(&mut m, DeckKey::Enter);
        assert_eq!((m.level(), m.toast.as_str()), (Level::Hosts, "Scan continues"));
        press(&mut m, DeckKey::Down);
        let old = m.render();
        m.apply(Msg::Found { gen, events: vec![host(201), host(3)] });
        assert_eq!(m.render().table(), old.table(), "nothing of the scan goes into the snapshot");
        assert_eq!(m.scan.as_ref().unwrap().hosts.len(), 4);
        assert_eq!(m.softkeys()[4].label, "Stop");

        m.apply(Msg::Found { gen, events: vec![NmapEvent::Finished(true)] });
        m.apply(Msg::Exited { gen, code: Some(0), error: None });
        assert_eq!(m.toast, "Saved: 4 up");
        assert_eq!(m.render().table(), old.table());
        let saved = m.store.with(|d| d.history(NET)).unwrap();
        let mut ips: Vec<String> = m.store.with(|d| d.hosts(saved[0].id)).unwrap().into_iter().map(|h| h.ip).collect();
        ips.sort();
        assert_eq!(ips, ["10.0.20.1", "10.0.20.200", "10.0.20.201", "10.0.20.3"]);

        press(&mut m, DeckKey::Back);
        assert_eq!(m.level(), Level::History);
        assert_eq!((m.history.len(), m.hist_nav.sel), (saved.len(), 1), "the new scan is above the one that was open");
        press(&mut m, DeckKey::Up);
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.snapshot.as_ref().unwrap().hosts.len(), 4);
        press(&mut m, DeckKey::Back);
        press(&mut m, DeckKey::Back);
        assert_eq!(m.level(), Level::Hosts);
        assert!(all_text(&mut m).contains("10.0.20.201"));
    }

    #[test]
    fn hist_on_a_snapshot_goes_back_to_its_list() {
        let mut m = model_with_baseline();
        press(&mut m, DeckKey::Soft(3));
        let stack = m.stack.clone();
        for _ in 0..5 {
            press(&mut m, DeckKey::Enter);
            assert_eq!(m.level(), Level::Hosts);
            press(&mut m, DeckKey::Soft(3));
            assert_eq!(m.stack, stack);
        }
        assert!(m.snapshot.is_none());
    }

    #[test]
    fn the_cursor_stays_on_its_host_while_a_scan_adds_others() {
        let mut m = model_with_baseline();
        m.preset = 0;
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Quick { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let gen = *gen;
        let host = |n: u8| NmapEvent::Host(Host { ip: format!("10.0.20.{n}"), ..Host::default() });
        let at = |m: &Model| m.selected_host().unwrap().ip.clone();
        m.apply(Msg::Found { gen, events: vec![host(15), host(40), host(90)] });
        m.apply(Msg::Found { gen, events: vec![host(9)] });
        assert_eq!(at(&m), "10.0.20.9", "at the top it stays at the top");
        press(&mut m, DeckKey::Down);
        press(&mut m, DeckKey::Down);
        assert_eq!(at(&m), "10.0.20.40");
        m.apply(Msg::Found { gen, events: vec![host(1), host(2), host(3)] });
        assert_eq!(at(&m), "10.0.20.40");
        // The end adds the hosts that are gone.
        m.apply(Msg::Found { gen, events: vec![NmapEvent::Finished(true)] });
        m.apply(Msg::Exited { gen, code: Some(0), error: None });
        assert!(m.scan.as_ref().unwrap().rows.iter().any(|(_, c)| *c == Change::Gone));
        assert_eq!(at(&m), "10.0.20.40");
        press(&mut m, DeckKey::Right);
        assert_eq!((m.filter, at(&m).as_str()), (Filter::Changed, "10.0.20.40"));

        // An open host keeps the cursor, even from the top.
        let out = press(&mut m, DeckKey::Left);
        assert!(out.is_empty());
        press(&mut m, DeckKey::Home);
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Quick { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let gen = *gen;
        m.apply(Msg::Found { gen, events: vec![host(15)] });
        press(&mut m, DeckKey::Enter);
        m.apply(Msg::Found { gen, events: vec![host(1)] });
        press(&mut m, DeckKey::Back);
        assert_eq!(at(&m), "10.0.20.15");
    }

    #[test]
    fn enter_in_the_input_takes_the_highlighted_match() {
        let mut m = model_with_baseline();
        m.preset = 0;
        press(&mut m, DeckKey::TypeChar('5'));
        for part in ["5", "55", "55."] {
            m.input_edited(part);
        }
        let mut out = Vec::new();
        m.input_accepted("55.", &mut out);
        assert!(matches!(&out[..], [Effect::Quick { range, .. }] if range.name == "10.55.0.0/24"), "it is known, so it is not shared again: {out:?}");
        assert!(m.toast.is_empty() || !m.toast.starts_with("Not"), "{}", m.toast);

        let mut m = model_with_baseline();
        m.input_edited("nothing here!");
        let mut out = Vec::new();
        m.input_accepted("nothing here!", &mut out);
        assert!(out.is_empty());
        assert_eq!(m.toast, "Not a CIDR, IP or host");

        m.passive = true;
        let mut out = Vec::new();
        m.input_accepted("192.0.2.7", &mut out);
        assert_eq!((out.len(), m.toast.as_str()), (0, "Passive: scan locked"), "nothing is shared");
    }

    #[test]
    fn a_locked_vault_blocks_the_history_but_not_the_scan() {
        let mut m = model_with_baseline();
        press(&mut m, DeckKey::Soft(3));
        m.store = locked_store();
        press(&mut m, DeckKey::Enter);
        assert_eq!((m.level(), m.toast.as_str()), (Level::History, cz_hub::vault::LOCKED));

        let mut m = model_with_baseline();
        m.store = locked_store();
        press(&mut m, DeckKey::Soft(3));
        assert_eq!((m.level(), m.toast.as_str()), (Level::Profiles, cz_hub::vault::LOCKED));
        let out = press(&mut m, DeckKey::Enter);
        assert_eq!(m.toast, cz_hub::vault::LOCKED);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        let out = feed(&mut m, gen, "nmap_F_10.0.20.0_24.xml");
        assert_eq!(m.toast, cz_hub::vault::LOCKED);
        assert!(matches!(&out[..], [Effect::Publish(_)]));
        let text = all_text(&mut m);
        assert!(text.contains("4 up") && text.contains("no history") && text.contains("10.0.20.1"), "{text}");
    }

    #[test]
    fn stop_and_failures() {
        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        assert_eq!(press(&mut m, DeckKey::Soft(4)), vec![Effect::Stop]);
        assert!(!m.running());
        assert_eq!(m.render().toast, "Stopped: not saved");
        // The killed scan's exit is ignored, nothing saved.
        assert!(m.apply(Msg::Exited { gen, code: None, error: None }).is_empty());
        press(&mut m, DeckKey::Soft(3));
        assert_eq!(m.render().table().unwrap().total, 1);

        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Exited { gen, code: Some(1), error: Some("nmap: not installed".into()) });
        assert!(m.render().text().contains("nmap: not installed"));
    }

    #[test]
    fn passive_locks_scans_but_not_history() {
        let mut m = model_with_baseline();
        m.passive = true;
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert!(press(&mut m, DeckKey::Soft(4)).is_empty());
        assert!(m.render().softkeys[4].locked);
        assert_eq!(m.render().softkeys[4].label, "Scan");
        assert_eq!(m.level(), Level::Profiles);
        press(&mut m, DeckKey::Soft(3));
        assert_eq!(m.level(), Level::History);
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::Hosts);
        for _ in 0..3 {
            assert_eq!(press(&mut m, DeckKey::Esc), vec![]);
        }
        assert_eq!(m.level(), Level::Live);
        assert!(m.softkeys()[1].locked, "a port check is a probe");
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert_eq!(press(&mut m, DeckKey::Esc), vec![Effect::Quit]);
    }

    fn found(m: &mut Model, gen: u64, hosts: &[(u8, &[u16])]) -> Vec<Effect> {
        let mut events: Vec<NmapEvent> = hosts
            .iter()
            .map(|(n, ports)| {
                let ports = ports.iter().map(|p| scan::Port { port: *p, proto: "tcp".into(), ..Default::default() }).collect();
                NmapEvent::Host(Host { ip: format!("10.0.20.{n}"), ports, ..Host::default() })
            })
            .collect();
        events.push(NmapEvent::Finished(true));
        m.apply(Msg::Found { gen, events });
        m.apply(Msg::Exited { gen, code: Some(0), error: None })
    }

    #[test]
    fn opens_on_the_neighbors_and_sends_nothing() {
        let mut m = Model::new(temp_store(), vec![], false, true, 0);
        assert!(m.render().text().contains("No neighbors yet"));
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert!(m.set_neighbors(neighbors(&[5, 9])));
        assert!(!m.set_neighbors(neighbors(&[5, 9])));
        let labels: Vec<String> = m.softkeys().into_iter().map(|k| k.label).collect();
        assert_eq!(labels, ["Close", "Ports", "Pivot", "", "Scan"]);
        press(&mut m, DeckKey::Down);
        m.set_neighbors(neighbors(&[1, 5, 9]));
        let out = press(&mut m, DeckKey::Soft(2));
        assert!(matches!(&out[..], [Effect::Publish(t)] if t[0].value == "10.0.20.9"), "the selection stays: {out:?}");

        let out = press(&mut m, DeckKey::Soft(1));
        assert!(matches!(&out[..], [Effect::Quick { range, .. }] if range.name == "10.0.20.9"), "{out:?}");
        assert_eq!((m.preset, m.level()), (2, Level::Hosts), "the chosen preset stays");
        press(&mut m, DeckKey::Soft(0));
        assert_eq!(m.level(), Level::Live, "back to where it was started");
        assert_eq!(m.softkeys()[4].label, "Stop");
        press(&mut m, DeckKey::Soft(3));
        assert_eq!(m.level(), Level::Hosts);
        press(&mut m, DeckKey::Esc);
        assert_eq!(press(&mut m, DeckKey::Soft(0)), [Effect::Quit]);

        assert!(matches!(&press(&mut m, DeckKey::Search)[..], [Effect::FocusInput { .. }]));
        assert_eq!(m.level(), Level::Profiles);
    }

    #[test]
    fn quick_sweep_is_compared_saved_and_shared() {
        let mut m = model_with_baseline();
        m.preset = 0;
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Quick { gen, range }] = &out[..] else { panic!("{out:?}") };
        assert_eq!((range.name.as_str(), range.hosts.len()), (NET, 254));
        // Against an nmap -F of .1 .15 .23 .40: 22 closed on .15, .23 left, .77 is new.
        let out = found(&mut m, *gen, &[(1, &[53, 80, 443]), (15, &[]), (40, &[445, 3389, 8899]), (77, &[22])]);
        assert_eq!(m.toast, "Saved: 4 up");
        let text = all_text(&mut m);
        for want in ["4 up  quick  +1 -1 Δ1", "[+NEW]", "[-GONE]", "[-PORT]"] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(matches!(&out[..], [Effect::Publish(t)] if t[0].value == NET && t.len() == 4), "{out:?}");

        // The next one has it as its baseline, with all eight ports.
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Quick { gen, .. }] = &out[..] else { panic!("{out:?}") };
        found(&mut m, *gen, &[(1, &[53, 80, 443]), (15, &[]), (40, &[445, 3389]), (77, &[22, 80])]);
        let text = all_text(&mut m);
        assert!(text.contains("+0 -0 Δ2") && text.contains("[+PORT]") && text.contains("[-PORT]"), "{text}");
        press(&mut m, DeckKey::Soft(3));
        assert_eq!(m.render().table().unwrap().total, 3);

        // One host again from its services.
        press(&mut m, DeckKey::Esc);
        press(&mut m, DeckKey::Enter);
        let out = press(&mut m, DeckKey::Soft(4));
        assert!(matches!(&out[..], [Effect::Quick { range, .. }] if range.name == "10.0.20.1"), "{out:?}");
        assert_eq!(m.stack, [Level::Live, Level::Profiles, Level::Hosts]);
    }

    #[test]
    fn quick_sweep_takes_the_near_24_of_a_large_network() {
        let mut m = model_with_baseline();
        m.preset = 0;
        m.own = vec![[172, 16, 5, 9].into()];
        let mut out = Vec::new();
        m.input_accepted("172.16.0.0/12", &mut out);
        assert!(matches!(&out[..], [Effect::Quick { range, .. }, Effect::Publish(_)] if range.name == "172.16.5.0/24"), "{out:?}");
        assert_eq!(m.render().title, "172.16.5.0/24", "the title and history name what was swept");
        for refused in ["10.9.0.0/16", "kali.org"] {
            let mut out = Vec::new();
            m.input_accepted(refused, &mut out);
            assert!(out.is_empty(), "a target that cannot be scanned is not shared: {out:?}");
            assert!(m.toast.starts_with("Quick: "), "{}", m.toast);
            assert!(m.running(), "the sweep under way goes on");
        }
    }

    #[test]
    fn passive_cancels_running_scan_and_discards_late_completions() {
        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Soft(4));
        let [Effect::Scan { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let gen = *gen;
        assert!(m.running());

        let mut stop_out = Vec::new();
        assert!(m.set_passive(true, &mut stop_out));
        assert_eq!(stop_out, vec![Effect::Stop]);
        assert!(!m.running());
        assert_eq!(m.toast, "Stopped by Passive");

        let xml = fx("nmap_F_10.0.20.0_24.xml");
        assert!(m
            .apply(Msg::Lines {
                gen,
                lines: xml.lines().map(String::from).collect(),
            })
            .is_empty());
        assert!(m
            .apply(Msg::Exited {
                gen,
                code: Some(0),
                error: None,
            })
            .is_empty());
        assert_eq!(m.results().unwrap().hosts.len(), 0);
    }
}
