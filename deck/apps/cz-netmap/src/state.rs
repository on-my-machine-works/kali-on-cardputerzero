//! cz-netmap state machine: scan profiles -> host list (with diff badges) ->
//! services, plus a history view to compare any two snapshots.

use cz_hub::{HubFile, Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::picker::TargetPicker;
use cz_kit::screen::{Body, Col, Screen, Table};
use cz_kit::{Chip, ListNav, Row, Softkey, Tone};

use crate::db::{ScanMeta, Store};
use crate::scan::{self, Change, Host, NmapEvent};

pub const APP: &str = "cz-netmap";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Net Map";

/// `(slug, label, nmap args)`.
pub const PRESETS: [(&str, &str, &[&str]); 3] = [
    ("sn", "Ping/ARP Sweep", &["-sn"]),
    ("F", "Fast Top-100", &["-F"]),
    ("sV", "Service Version", &["-sV", "--version-light"]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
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
    fn next(self) -> Self {
        match self {
            Filter::All => Filter::Changed,
            Filter::Changed => Filter::Open,
            Filter::Open => Filter::All,
        }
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
    Stop,
    Publish(Vec<Target>),
    FocusInput { prompt: String, initial: String },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Lines { gen: u64, lines: Vec<String> },
    Exited { gen: u64, code: Option<i32>, error: Option<String> },
}

/// What the host list shows: a live/just-finished scan, or two snapshots.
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
}

impl Results {
    fn recompute(&mut self) {
        let probed = self.preset != "sn" && self.baseline.as_ref().is_some_and(ScanMeta::probed_ports);
        let base = self.baseline.as_ref().map(|_| self.baseline_hosts.as_slice());
        let mut rows = scan::diff(&self.hosts, base, probed);
        if !self.complete {
            // Hosts not reached yet are not gone.
            rows.retain(|(_, c)| *c != Change::Gone);
        }
        self.rows = rows;
    }
}

pub struct Model {
    pub stealth: bool,
    pub toast: String,
    pub now_unix: u64,
    /// nmap has raw-socket capabilities: pass `--privileged` (ARP sweep, SYN scan).
    pub privileged: bool,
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
    results: Option<Results>,
    shown: Vec<usize>,
    host_nav: ListNav,
    svc_host: Option<Host>,
    svc_nav: ListNav,
    history: Vec<ScanMeta>,
    history_cidr: String,
    hist_nav: ListNav,
    mark: Option<i64>,
}

impl Model {
    pub fn new(store: Store, presets: Vec<Target>, stealth: bool, privileged: bool, now_unix: u64) -> Self {
        let mut picker = TargetPicker::new(&[Kind::Cidr, Kind::Ip, Kind::Fqdn]);
        picker.set_presets(presets);
        Self {
            stealth,
            toast: String::new(),
            now_unix,
            privileged,
            stack: vec![Level::Profiles],
            picker,
            preset: 1,
            show_cmd: false,
            filter: Filter::All,
            store,
            gen: 0,
            running: false,
            stream: scan::NmapStream::default(),
            progress: None,
            finished_ok: None,
            error: None,
            results: None,
            shown: Vec::new(),
            host_nav: ListNav::table(),
            svc_host: None,
            svc_nav: ListNav::compact_table(),
            history: Vec::new(),
            history_cidr: String::new(),
            hist_nav: ListNav::compact_table(),
            mark: None,
        }
    }

    pub fn level(&self) -> Level {
        *self.stack.last().unwrap_or(&Level::Profiles)
    }

    pub fn running(&self) -> bool {
        self.running
    }

    pub fn refresh_hub(&mut self, f: &HubFile) {
        self.picker.refresh(f);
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

    fn selected_target(&self) -> Option<String> {
        self.picker.selected().map(|t| t.value.clone())
    }

    fn start_scan(&mut self, target: &str, out: &mut Vec<Effect>) {
        if self.stealth {
            self.toast("Stealth: scan locked");
            return;
        }
        if self.running {
            out.push(Effect::Stop);
        }
        self.gen += 1;
        let preset = PRESETS[self.preset].0.to_string();
        let argv = self.argv(target);
        let loaded = self.store.with(|d| d.baseline(target, None));
        if let Err(e) = &loaded {
            self.toast(cz_kit::system::save_error("History", e, 17));
        }
        let history = loaded.is_ok();
        let (baseline, baseline_hosts) = loaded.unwrap_or_default();
        self.results = Some(Results {
            cidr: target.to_string(),
            preset: preset.clone(),
            command: argv.join(" "),
            hosts: Vec::new(),
            baseline,
            baseline_hosts,
            history,
            rows: Vec::new(),
            complete: false,
        });
        self.running = true;
        self.stream = scan::NmapStream::default();
        self.progress = None;
        self.finished_ok = None;
        self.error = None;
        self.host_nav = ListNav::table();
        self.reshow();
        self.stack = vec![Level::Profiles, Level::Hosts];
        out.push(Effect::Scan {
            gen: self.gen,
            argv,
            fixture: format!("netmap/nmap_{preset}_{}.xml", target.replace('/', "_")),
        });
    }

    fn stop(&mut self, out: &mut Vec<Effect>) {
        if self.running {
            out.push(Effect::Stop);
            self.running = false;
            self.toast("Stopped: not saved");
        }
    }

    /// Re-apply the filter to the diff rows, keeping the selected host.
    fn reshow(&mut self) {
        let keep = self.selected_host().map(|h| h.ip.clone());
        let Some(r) = &self.results else {
            self.shown.clear();
            self.host_nav.set_len(0);
            return;
        };
        self.shown = r
            .rows
            .iter()
            .enumerate()
            .filter(|(_, (h, c))| match self.filter {
                Filter::All => true,
                Filter::Changed => *c != Change::Same,
                Filter::Open => !h.ports.is_empty(),
            })
            .map(|(i, _)| i)
            .collect();
        self.host_nav.set_len(self.shown.len());
        if let Some(ip) = keep {
            if let Some(i) = self.shown.iter().position(|&k| r.rows[k].0.ip == ip) {
                self.host_nav.select(i);
            }
        }
    }

    fn selected_host(&self) -> Option<&Host> {
        let r = self.results.as_ref()?;
        let k = *self.host_nav.selected(&self.shown)?;
        r.rows.get(k).map(|(h, _)| h)
    }

    fn open_history(&mut self, cidr: String) {
        match self.store.with(|d| d.history(&cidr)) {
            Ok(h) => self.history = h,
            Err(e) => {
                self.toast(cz_kit::system::save_error("History", &e, 17));
                return;
            }
        }
        self.history_cidr = cidr;
        self.hist_nav.set_len(self.history.len());
        self.hist_nav.home();
        self.mark = None;
        if self.level() != Level::History {
            self.stack.push(Level::History);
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
                self.toast(cz_kit::system::save_error("History", &e, 17));
                return;
            }
        };
        let mut r = Results {
            cidr: other.cidr.clone(),
            preset: other.preset.clone(),
            command: other.command.clone(),
            hosts,
            baseline,
            baseline_hosts,
            history: true,
            rows: Vec::new(),
            complete: true,
        };
        r.recompute();
        if self.running {
            // Viewing history does not stop a scan, but its rows are replaced.
            self.toast("Scan continues");
        }
        self.results = Some(r);
        self.host_nav = ListNav::table();
        self.reshow();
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

    fn nav(&mut self) -> &mut ListNav {
        match self.level() {
            Level::Profiles => &mut self.picker.nav,
            Level::Hosts => &mut self.host_nav,
            Level::Services => &mut self.svc_nav,
            Level::History => &mut self.hist_nav,
        }
    }

    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        match k {
            DeckKey::Up => {
                self.nav().up();
            }
            DeckKey::Down => {
                self.nav().down();
            }
            DeckKey::PageUp => {
                self.nav().page_up();
            }
            DeckKey::PageDown => {
                self.nav().page_down();
            }
            DeckKey::Left | DeckKey::Right if self.level() == Level::Profiles => {
                let d = if k == DeckKey::Left { PRESETS.len() - 1 } else { 1 };
                self.preset = (self.preset + d) % PRESETS.len();
            }
            DeckKey::Left | DeckKey::Right if self.level() == Level::Hosts => {
                self.filter = self.filter.next();
                self.reshow();
            }
            DeckKey::Search if self.level() == Level::Profiles => {
                out.push(Effect::FocusInput { prompt: "Scan>".into(), initial: String::new() });
            }
            DeckKey::TypeChar(c) if self.level() == Level::Profiles => {
                out.push(Effect::FocusInput { prompt: "Scan>".into(), initial: c.to_string() });
            }
            DeckKey::Back | DeckKey::Esc => self.back(k == DeckKey::Esc, out),
            DeckKey::Enter => self.enter(out),
            DeckKey::Soft(n) => {
                let keys = self.softkeys();
                match keys.get(n as usize) {
                    Some(s) if s.usable() => self.soft(n, out),
                    Some(s) if s.locked => self.toast("Stealth: scan locked"),
                    _ => {}
                }
            }
            _ => return false,
        }
        true
    }

    fn enter(&mut self, out: &mut Vec<Effect>) {
        match self.level() {
            Level::Profiles => match self.selected_target() {
                Some(t) => self.start_scan(&t, out),
                None => self.toast("Ctrl+K: type a target"),
            },
            Level::Hosts => {
                if let Some(h) = self.selected_host().cloned() {
                    self.svc_nav = ListNav::compact_table();
                    self.svc_nav.set_len(h.ports.len());
                    self.svc_host = Some(h);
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
        let Some(h) = self.svc_host.clone() else { return };
        let label = match self.svc_nav.selected(&h.ports) {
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
            "Scan" => self.enter(out),
            "Stop" => self.stop(out),
            "Rescan" => {
                if let Some(r) = &self.results {
                    let cidr = r.cidr.clone();
                    if let Some(i) = PRESETS.iter().position(|p| p.0 == r.preset) {
                        self.preset = i;
                    }
                    self.start_scan(&cidr, out);
                }
            }
            "Cmd" => self.show_cmd = !self.show_cmd,
            "Preset" => {
                self.preset = (self.preset + 1) % PRESETS.len();
                self.toast(format!("Preset -{}", PRESETS[self.preset].0));
            }
            "Type" => {
                out.push(Effect::FocusInput { prompt: "Scan>".into(), initial: String::new() });
            }
            "Filter" => {
                self.filter = self.filter.next();
                self.reshow();
                self.toast(format!("Filter {}", self.filter.label()));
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
                if let Some(c) = self.results.as_ref().map(|r| r.cidr.clone()) {
                    self.open_history(c);
                }
            }
            _ => {}
        }
    }

    /// Back out one level; at the top, `quit` (Esc, Close) leaves the app.
    fn back(&mut self, quit: bool, out: &mut Vec<Effect>) {
        if self.stack.len() > 1 {
            self.stack.pop();
        } else if quit {
            out.push(Effect::Quit);
        }
    }

    pub fn input_accepted(&mut self, text: &str, out: &mut Vec<Effect>) {
        self.picker.set_filter("");
        match self.picker.typed(text, APP) {
            Some(mut t) => {
                t.label = "custom scan".into();
                out.push(Effect::Publish(vec![t.clone()]));
                self.start_scan(&t.value, out);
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
        match m {
            Msg::Lines { gen, lines } if gen == self.gen => {
                let mut changed = false;
                for l in &lines {
                    for e in self.stream.feed_line(l) {
                        match e {
                            NmapEvent::Host(h) => {
                                if let Some(r) = &mut self.results {
                                    r.hosts.push(h);
                                    changed = true;
                                }
                            }
                            NmapEvent::Progress(t, p) => self.progress = Some((t, p)),
                            NmapEvent::Finished(ok) => self.finished_ok = Some(ok),
                        }
                    }
                }
                if changed {
                    if let Some(r) = &mut self.results {
                        r.recompute();
                    }
                    self.reshow();
                }
            }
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
                    self.error = Some(error.unwrap_or_else(|| format!("nmap exited {code:?}")));
                    self.toast("Scan failed");
                }
            }
            _ => {}
        }
        out
    }

    /// A scan completed: mark gone hosts, save the snapshot, share findings.
    fn finish(&mut self, out: &mut Vec<Effect>) {
        let Some(r) = &mut self.results else { return };
        r.complete = true;
        r.hosts.sort_by_key(Host::ip_key);
        r.recompute();
        let (cidr, preset, command, hosts) = (r.cidr.clone(), r.preset.clone(), r.command.clone(), r.hosts.clone());
        self.reshow();
        let saved = self.store.with(|d| d.save_scan(&cidr, &preset, self.now_unix, &command, &hosts));
        self.toast(match saved {
            Ok(_) => format!("Saved: {} up", hosts.len()),
            Err(e) => cz_kit::system::save_error("Save", &e, 17),
        });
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

    /// Brief softkey contract:
    /// `[4] Scan/Stop | [5] Cmd | [6] Filter/Preset | [7] Pivot/Type/Mark | [8] Hist`.
    pub fn softkeys(&self) -> Vec<Softkey> {
        let s = self.stealth;
        match self.level() {
            Level::Profiles => vec![
                Softkey::probe("Scan", s),
                Softkey::new("Cmd").active(self.show_cmd),
                Softkey::new("Preset"),
                Softkey::new("Type"),
                Softkey::new("Hist"),
            ],
            Level::Hosts => vec![
                if self.running { Softkey::new("Stop").active(true) } else { Softkey::probe("Rescan", s) },
                Softkey::new("Cmd").active(self.show_cmd),
                Softkey::new("Filter").active(self.filter != Filter::All),
                Softkey::new("Pivot").enabled(!self.shown.is_empty()),
                Softkey::new("Hist"),
            ],
            Level::Services => vec![
                Softkey::close(true),
                Softkey::new("Cmd").active(self.show_cmd),
                Softkey::none(),
                Softkey::new("Pivot"),
                Softkey::new("Hist"),
            ],
            Level::History => vec![
                Softkey::close(true),
                Softkey::none(),
                Softkey::none(),
                Softkey::new("Mark").enabled(!self.history.is_empty()).active(self.mark.is_some()),
                Softkey::none(),
            ],
        }
    }

    const HOST_COLS: &'static [Col] =
        &[("Host", 6, 88, false), ("Ports", 98, 28, true), ("Name / Vendor", 132, 116, false)];
    const SVC_COLS: &'static [Col] = &[("Port", 6, 58, false), ("Service", 68, 72, false), ("Product / Version", 144, 164, false)];
    const HIST_COLS: &'static [Col] = &[("When (UTC)", 6, 118, false), ("Preset", 128, 38, false), ("Up", 170, 28, true)];

    pub fn render(&self) -> Screen {
        let (title, body) = match self.level() {
            Level::Profiles => {
                let (slug, label, _) = PRESETS[self.preset];
                let header = if self.show_cmd {
                    self.selected_target().map(|t| self.argv(&t).join(" ")).unwrap_or_else(|| "nmap …".into())
                } else {
                    format!("Preset < {label} -{slug} >   [6]/Z/C")
                };
                let mut t = Table::windowed(TargetPicker::COLUMNS, &self.picker.nav, |_| Row::default())
                    .header(header)
                    .empty(if self.picker.filter.is_empty() { "No targets: Ctrl+K to type one" } else { "Enter: scan what you typed" });
                t.rows = self.picker.visible_rows();
                ("Scan profile".to_string(), Body::Table(t))
            }
            Level::Hosts => (self.results.as_ref().map(|r| r.cidr.clone()).unwrap_or_default(), Body::Table(self.host_table())),
            Level::Services => {
                let h = self.svc_host.clone().unwrap_or_default();
                let header = if self.show_cmd {
                    self.results.as_ref().map(|r| r.command.clone()).unwrap_or_default()
                } else {
                    [h.ip.as_str(), h.hostname.as_str(), h.mac.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ")
                };
                let empty = if self.results.as_ref().is_some_and(|r| r.preset == "sn") {
                    "Ping sweep: no ports probed"
                } else {
                    "No open ports"
                };
                let t = Table::windowed(Self::SVC_COLS, &self.svc_nav, |i| {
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
                .header(if self.mark.is_some() { "Enter: diff BASE → selected" } else { "Enter: diff vs previous  [7] Mark base" })
                .empty("No saved scans for this target");
                (format!("Hist {}", self.history_cidr), Body::Table(t))
            }
        };
        let chips = if self.stealth {
            vec![Chip::new("[STEALTH]", Tone::Warn)]
        } else if self.running {
            vec![Chip::new("[ACTIVE]", Tone::Warn)]
        } else {
            vec![Chip::new("[PASSIVE]", Tone::Ok)]
        };
        Screen {
            title,
            chips,
            softkeys: self.softkeys(),
            busy: self.running,
            progress: match (&self.progress, self.running) {
                (Some((_, p)), true) => format!("{p:.0}%"),
                _ => String::new(),
            },
            toast: self.toast.clone(),
            body,
        }
    }

    fn host_table(&self) -> Table {
        let Some(r) = &self.results else {
            return Table::default().empty("No scan");
        };
        let header = if self.show_cmd {
            r.command.clone()
        } else {
            let count = |c: Change| r.rows.iter().filter(|(_, x)| *x == c).count();
            let mut h = format!("{} up  -{}", r.hosts.len(), r.preset);
            if r.baseline.is_some() {
                h.push_str(&format!("  +{} -{} Δ{}", count(Change::New), count(Change::Gone), count(Change::Ports)));
            } else {
                h.push_str(if r.history { "  first scan" } else { "  no history" });
            }
            if let Some((task, _)) = self.progress.as_ref().filter(|_| self.running) {
                h.push_str("  ");
                h.push_str(task);
            }
            h.push_str(&format!("  [{}]", self.filter.label()));
            h
        };
        let probed = r.preset != "sn";
        let empty = match (&self.error, self.running) {
            (Some(e), _) => e.clone(),
            (None, true) => "Scanning…".to_string(),
            (None, false) if self.filter != Filter::All => format!("No hosts match [{}]", self.filter.label()),
            (None, false) => "No hosts up".to_string(),
        };
        Table::windowed(Self::HOST_COLS, &self.host_nav, |i| {
            let (h, c) = &r.rows[self.shown[i]];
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
                Change::Ports => Tone::Warn,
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
        Model::new(store, presets, false, true, 1_796_342_400)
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
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Right);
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
        assert!(text.contains("[+NEW]") && text.contains("[-GONE]") && text.contains("[ΔPORT]"), "{text}");
        let [Effect::Publish(ts)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(ts[0].value, NET);
        assert!(ts.iter().skip(1).all(|t| t.kind == Kind::Ip && t.source == APP));

        // Filter: changed only.
        press(&mut m, DeckKey::Soft(2));
        let t = m.render();
        assert!(t.table().unwrap().rows.iter().all(|r| !r.badge.is_empty()), "{}", t.text());
        assert_eq!(t.toast, "Filter Changed");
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
        press(&mut m, DeckKey::Soft(4));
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
    fn a_locked_vault_blocks_the_history_but_not_the_scan() {
        let mut m = model_with_baseline();
        press(&mut m, DeckKey::Soft(4));
        m.store = locked_store();
        press(&mut m, DeckKey::Enter);
        assert_eq!((m.level(), m.toast.as_str()), (Level::History, cz_hub::vault::LOCKED));

        let mut m = model_with_baseline();
        m.store = locked_store();
        press(&mut m, DeckKey::Soft(4));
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
        assert_eq!(press(&mut m, DeckKey::Soft(0)), vec![Effect::Stop]);
        assert!(!m.running());
        assert_eq!(m.render().toast, "Stopped: not saved");
        // The killed scan's exit is ignored, nothing saved.
        assert!(m.apply(Msg::Exited { gen, code: None, error: None }).is_empty());
        press(&mut m, DeckKey::Soft(4));
        assert_eq!(m.render().table().unwrap().total, 1);

        let mut m = model_with_baseline();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Scan { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Exited { gen, code: Some(1), error: Some("nmap: not installed".into()) });
        assert!(m.render().text().contains("nmap: not installed"));
    }

    #[test]
    fn stealth_locks_scans_but_not_history() {
        let mut m = model_with_baseline();
        m.stealth = true;
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert!(press(&mut m, DeckKey::Soft(0)).is_empty());
        assert!(m.render().softkeys[0].locked);
        assert_eq!(m.render().softkeys[0].label, "Scan");
        assert_eq!(m.level(), Level::Profiles);
        press(&mut m, DeckKey::Soft(4));
        assert_eq!(m.level(), Level::History);
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::Hosts);
        assert_eq!(press(&mut m, DeckKey::Esc), vec![]);
        assert_eq!(press(&mut m, DeckKey::Esc), vec![]);
        assert_eq!(press(&mut m, DeckKey::Esc), vec![Effect::Quit]);
    }
}
