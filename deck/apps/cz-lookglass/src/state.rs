//! cz-lookglass state machine: keys in, [`Effect`]s out, results applied back,
//! and a [`Screen`] rendered from it. No Slint here, so it is unit-testable.

use cz_hub::{HubFile, Kind, Target};
use cz_kit::geometry::{fit_px, wrap_px};
use cz_kit::keys::DeckKey;
use cz_kit::picker::{Entry, TargetPicker};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};
use cz_kit::{Chip, Kv, ListNav, Row, Softkey, Tone};
use serde::Serialize;

use crate::parse::{self, DnsResult, Hop, HttpResponse, MtrTrace, TlsInfo};

pub const APP: &str = "cz-lookglass";
/// The name the panel shows in the breadcrumb, as on the launcher.
pub const TITLE: &str = "Looking Glass";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum View {
    Dns,
    Mtr,
    Tls,
}

impl View {
    pub const ALL: [View; 3] = [View::Dns, View::Mtr, View::Tls];

    pub fn name(self) -> &'static str {
        match self {
            View::Dns => "DNS",
            View::Mtr => "MTR",
            View::Tls => "TLS",
        }
    }

    fn step(self, d: i32) -> View {
        let i = Self::ALL.iter().position(|v| *v == self).unwrap_or(0) as i32;
        Self::ALL[(i + d).rem_euclid(3) as usize]
    }
}

/// One drilldown level. The bottom of the stack is the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Picker,
    Results,
    ItemDetail,
    Pivot,
}

/// A resolver choice for `Rslvr`: label and `@server` (None = system).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolver {
    pub label: String,
    pub server: Option<String>,
}

/// Default resolver cycle: System, LAN DHCP (when known), 1.1.1.1, 9.9.9.9.
pub fn resolvers(lan: Option<String>) -> Vec<Resolver> {
    let mut v = vec![Resolver { label: "System".into(), server: None }];
    if let Some(ip) = lan {
        v.push(Resolver { label: "LAN DHCP".into(), server: Some(ip) });
    }
    v.push(Resolver { label: "1.1.1.1".into(), server: Some("1.1.1.1".into()) });
    v.push(Resolver { label: "9.9.9.9".into(), server: Some("9.9.9.9".into()) });
    v
}

/// The first non-loopback `nameserver` in resolv.conf text (what DHCP gave).
pub fn lan_resolver(resolv_conf: &str) -> Option<String> {
    resolv_conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .map(str::trim)
        .find(|ip| !ip.starts_with("127.") && *ip != "::1")
        .map(str::to_string)
}

/// Side effects the glue performs.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Dig { gen: u64, target: String, server: Option<String> },
    Mtr { gen: u64, target: String },
    StopMtr,
    StopAll,
    Tls { gen: u64, target: String },
    Publish(Vec<Target>),
    Save { name: String, json: String },
    FocusInput { prompt: String, initial: String },
    Quit,
}

/// Results coming back from the glue.
#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Dns { gen: u64, result: DnsResult },
    DnsFailed { gen: u64, error: String },
    MtrLines { gen: u64, lines: Vec<String> },
    MtrDone { gen: u64, error: Option<String> },
    Http { gen: u64, chain: Vec<HttpResponse>, error: Option<String> },
    TlsSession { gen: u64, text: String },
    X509 { gen: u64, text: String },
    TlsPartFailed { gen: u64, error: String },
    Saved(Result<String, String>),
}

/// The JSON report `Export` writes.
#[derive(Serialize)]
struct Report<'a> {
    app: &'static str,
    target: &'a str,
    resolver: &'a str,
    generated_at: String,
    dns: Option<&'a DnsResult>,
    mtr: Vec<Hop>,
    http: &'a [HttpResponse],
    tls: Option<&'a TlsInfo>,
}

pub struct Model {
    pub target: Option<Target>,
    pub view: View,
    pub stack: Vec<Level>,
    pub picker: TargetPicker,
    pub resolvers: Vec<Resolver>,
    pub resolver: usize,
    pub passive: bool,
    pub toast: String,
    pub now_unix: u64,
    gen: u64,

    dns: Option<DnsResult>,
    dns_err: Option<String>,
    dns_gen: u64,
    dns_busy: bool,
    dns_nav: ListNav,

    mtr: MtrTrace,
    mtr_gen: u64,
    mtr_running: bool,
    mtr_started: bool,
    mtr_err: Option<String>,
    mtr_nav: ListNav,

    http: Vec<HttpResponse>,
    tls: TlsInfo,
    tls_gen: u64,
    tls_pending: u8,
    tls_errs: Vec<String>,
    tls_started: bool,
    tls_nav: ListNav,

    detail_heading: String,
    detail_items: Vec<Kv>,
    detail_nav: ListNav,
    /// What the open detail can pivot to. The list below it can change meanwhile.
    detail_tokens: Vec<(Kind, String)>,
    /// The hop that the open detail shows, so that it follows the trace.
    detail_hop: Option<u32>,

    pivot: Vec<(Kind, String)>,
    pivot_nav: ListNav,
}

/// A long value on as many detail lines as it needs, with `key` before the first.
fn wrapped(key: &str, value: &str, tone: Tone) -> Vec<Kv> {
    let value = if value.is_empty() { "-" } else { value };
    let lines = wrap_px(value, 224).into_iter().enumerate();
    lines.map(|(i, line)| Kv::new(if i == 0 { key } else { "" }, line).tone(tone)).collect()
}

fn tokens(text: &str) -> Vec<(Kind, String)> {
    let mut toks: Vec<(Kind, String)> = Vec::new();
    for (k, v) in cz_hub::extract(text) {
        if !toks.iter().any(|(_, x)| x.eq_ignore_ascii_case(&v)) {
            toks.push((k, v));
        }
    }
    toks
}

fn hop_text(h: &Hop) -> String {
    format!("{} {}", h.ip.as_deref().unwrap_or_default(), h.name.as_deref().unwrap_or_default())
}

fn hop_items(h: &Hop) -> Vec<Kv> {
    let fmt = |v: Option<f32>| v.map(|x| format!("{x:.1} ms")).unwrap_or_else(|| "--".into());
    let loss = h.loss_pct();
    let loss_tone = if h.ip.is_none() || loss >= 100.0 {
        Tone::Bad
    } else if loss > 0.0 {
        Tone::Warn
    } else {
        Tone::Ok
    };
    vec![
        Kv::new("Hop", format!("#{}", h.idx + 1)).tone(Tone::Accent),
        Kv::new("Host", h.name.clone().unwrap_or_else(|| "-".into())),
        Kv::new("IP", h.ip.clone().unwrap_or_else(|| "??? (no reply)".into())),
        Kv::new("Loss", format!("{loss:.0}%  ({} sent, {} recv)", h.sent, h.recv)).tone(loss_tone),
        Kv::new("Last", fmt((h.recv > 0).then_some(h.last_us as f32 / 1000.0))),
        Kv::new("Best", fmt((h.recv > 0).then_some(h.best_us as f32 / 1000.0))),
        Kv::new("Avg", fmt(h.avg_ms())),
        Kv::new("Worst", fmt(h.worst_ms())),
    ]
}

impl Model {
    pub fn new(resolvers: Vec<Resolver>, passive: bool, now_unix: u64) -> Self {
        Self {
            target: None,
            view: View::Dns,
            stack: vec![Level::Picker],
            picker: TargetPicker::new(&[Kind::Fqdn, Kind::Ip]),
            resolvers,
            resolver: 0,
            passive,
            toast: String::new(),
            now_unix,
            gen: 0,
            dns: None,
            dns_err: None,
            dns_gen: 0,
            dns_busy: false,
            dns_nav: ListNav::compact_table(),
            mtr: MtrTrace::default(),
            mtr_gen: 0,
            mtr_running: false,
            mtr_started: false,
            mtr_err: None,
            mtr_nav: ListNav::compact_table(),
            http: Vec::new(),
            tls: TlsInfo::default(),
            tls_gen: 0,
            tls_pending: 0,
            tls_errs: Vec::new(),
            tls_started: false,
            tls_nav: ListNav::detail(),
            detail_heading: String::new(),
            detail_items: Vec::new(),
            detail_nav: ListNav::detail(),
            detail_tokens: Vec::new(),
            detail_hop: None,
            pivot: Vec::new(),
            pivot_nav: ListNav::compact_table(),
        }
    }

    pub fn level(&self) -> Level {
        *self.stack.last().unwrap_or(&Level::Picker)
    }

    pub fn busy(&self) -> bool {
        self.dns_busy || self.mtr_running || self.tls_pending > 0
    }

    pub fn set_passive(&mut self, passive: bool, out: &mut Vec<Effect>) -> bool {
        if passive == self.passive {
            return false;
        }
        self.passive = passive;
        if passive {
            let was_busy = self.busy();
            if self.dns_busy {
                self.dns_busy = false;
                self.dns_gen = self.next_gen();
            }
            if self.mtr_running {
                self.mtr_running = false;
                self.mtr_gen = self.next_gen();
            }
            if self.tls_pending > 0 {
                self.tls_pending = 0;
                self.tls_gen = self.next_gen();
            }
            if was_busy {
                self.toast("Stopped by Passive");
                out.push(Effect::StopAll);
            }
        }
        true
    }

    pub fn refresh_hub(&mut self, file: &HubFile) {
        self.picker.refresh(file);
    }

    fn next_gen(&mut self) -> u64 {
        self.gen += 1;
        self.gen
    }

    fn toast(&mut self, t: impl Into<String>) {
        self.toast = t.into();
    }

    fn resolver_label(&self) -> &str {
        self.resolvers.get(self.resolver).map(|r| r.label.as_str()).unwrap_or("System")
    }

    fn forget_dns(&mut self) {
        self.dns = None;
        self.dns_err = None;
        self.dns_busy = false;
        self.dns_nav.set_len(0);
        // An answer that is still on its way is not wanted any more.
        self.dns_gen = self.next_gen();
    }

    /// Choose a target and fetch the current view. Another target than before has no results
    /// yet; the same one keeps those of the other views.
    pub fn set_target(&mut self, t: Target, out: &mut Vec<Effect>) {
        if self.target.as_ref().is_some_and(|now| now.key() == t.key()) {
            self.stack = vec![Level::Results];
            self.fetch_view(true, out);
            return;
        }
        if self.mtr_running {
            out.push(Effect::StopMtr);
        }
        self.target = Some(t);
        self.forget_dns();
        self.mtr = MtrTrace::default();
        self.mtr_running = false;
        self.mtr_started = false;
        self.mtr_err = None;
        self.http.clear();
        self.tls = TlsInfo::default();
        self.tls_pending = 0;
        self.tls_errs.clear();
        self.tls_started = false;
        self.mtr_nav.set_len(0);
        self.tls_nav.set_len(0);
        self.stack = vec![Level::Results];
        self.fetch_view(true, out);
    }

    /// Run the probe behind the current view (if it has not run yet, or `force`).
    fn fetch_view(&mut self, force: bool, out: &mut Vec<Effect>) {
        let Some(t) = self.target.as_ref().map(|t| t.value.clone()) else { return };
        let wanted = match self.view {
            View::Dns => self.dns.is_none() && !self.dns_busy && self.dns_err.is_none(),
            View::Mtr => !self.mtr_started,
            View::Tls => !self.tls_started,
        };
        if !wanted && !force {
            return;
        }
        if self.passive {
            self.toast("Passive: probes locked");
            return;
        }
        match self.view {
            View::Dns => {
                let gen = self.next_gen();
                self.dns_gen = gen;
                self.dns_busy = true;
                self.dns_err = None;
                let server = self.resolvers.get(self.resolver).and_then(|r| r.server.clone());
                out.push(Effect::Dig { gen, target: t, server });
            }
            View::Mtr => {
                if self.mtr_running {
                    out.push(Effect::StopMtr);
                }
                let gen = self.next_gen();
                self.mtr_gen = gen;
                self.mtr = MtrTrace::default();
                self.mtr_nav.set_len(0);
                self.mtr_running = true;
                self.mtr_started = true;
                self.mtr_err = None;
                out.push(Effect::Mtr { gen, target: t });
            }
            View::Tls => {
                let gen = self.next_gen();
                self.tls_gen = gen;
                self.http.clear();
                self.tls = TlsInfo::default();
                self.tls_errs.clear();
                self.tls_nav.set_len(0);
                self.tls_pending = 3;
                self.tls_started = true;
                out.push(Effect::Tls { gen, target: t });
            }
        }
    }

    fn open_picker(&mut self, initial: Option<String>, out: &mut Vec<Effect>) {
        if self.level() != Level::Picker {
            self.stack.push(Level::Picker);
        }
        if let Some(init) = initial {
            self.picker.set_filter(&init);
            out.push(Effect::FocusInput { prompt: "Target>".into(), initial: init });
        }
    }

    fn pop(&mut self) -> bool {
        if self.stack.len() > 1 {
            self.stack.pop();
            true
        } else {
            false
        }
    }

    /// One level back -> whether there was one. A view that lost its results fetches them.
    fn back(&mut self, out: &mut Vec<Effect>) -> bool {
        let popped = self.pop();
        if popped && self.level() == Level::Results {
            self.fetch_view(false, out);
        }
        popped
    }

    /// Text tokens of the selected item, for the pivot sheet.
    fn selected_tokens(&self) -> Vec<(Kind, String)> {
        if self.level() == Level::ItemDetail {
            return self.detail_tokens.clone();
        }
        let text = match self.view {
            View::Dns => self
                .dns
                .as_ref()
                .and_then(|d| self.dns_nav.selected(&d.records))
                .map(|r| format!("{} {}", r.name, parse::value_cell(r))),
            View::Mtr => {
                let hops = self.mtr.hops();
                self.mtr_nav.selected(&hops).map(hop_text)
            }
            View::Tls => {
                let items = self.tls_items();
                self.tls_nav.selected(&items).map(|kv| kv.value.replace("*.", ""))
            }
        };
        tokens(&text.unwrap_or_default())
    }

    fn open_pivot(&mut self) {
        self.pivot = self.selected_tokens();
        if self.pivot.is_empty() {
            self.toast("Nothing to pivot on");
            return;
        }
        self.pivot_nav.set_len(self.pivot.len());
        self.pivot_nav.home();
        if self.level() != Level::Pivot {
            self.stack.push(Level::Pivot);
        }
    }

    /// Drill into the selected record, hop or TLS line, to read the whole of a long value and
    /// all the times of a hop.
    fn open_item_detail(&mut self) {
        let toks = self.selected_tokens();
        self.detail_hop = None;
        let (heading, items) = match self.view {
            View::Dns => {
                let Some(d) = &self.dns else { return };
                let Some(r) = self.dns_nav.selected(&d.records) else { return };
                let ty = parse::type_cell(r);
                let val = parse::value_cell(r);
                let mut items = vec![
                    Kv::new("Name", r.name.clone()).tone(Tone::Accent),
                    Kv::new("Type", ty.clone()).tone(Tone::Ok),
                    Kv::new("TTL", format!("{}s", r.ttl)),
                ];
                if let Some(srv) = &d.server {
                    items.push(Kv::new("Resolver", srv.clone()));
                }
                items.extend(wrapped("Value", &val, Tone::Fg));
                if !toks.is_empty() {
                    items.push(Kv::new("Pivot", format!("{} found here", toks.len())).tone(Tone::Accent));
                }
                (format!("{}  {}", r.name, ty), items)
            }
            View::Mtr => {
                let hops = self.mtr.hops();
                let Some(h) = self.mtr_nav.selected(&hops) else { return };
                self.detail_hop = Some(h.idx);
                (format!("Hop #{}  {}", h.idx + 1, h.host()), hop_items(h))
            }
            View::Tls => {
                let items = self.tls_items();
                let Some(at) = self.tls_nav.selected(&items) else { return };
                // The lines of a list have a key on the first one only.
                let key = items[..=self.tls_nav.sel].iter().rev().find(|kv| !kv.key.is_empty());
                let key = key.map_or("", |kv| kv.key.as_str());
                // The list shows the common name and the days that are left.
                let whole = match key {
                    "Subject" => self.tls.subject.as_deref(),
                    "Issuer" => self.tls.issuer.as_deref(),
                    _ => None,
                };
                let mut lines = wrapped("Value", whole.unwrap_or(&at.value), at.tone);
                if let ("Expires", Some(until)) = (key, &self.tls.not_after) {
                    lines.extend(wrapped("Not after", until, Tone::Fg));
                }
                if !toks.is_empty() {
                    lines.push(Kv::new("Pivot", format!("{} found here", toks.len())).tone(Tone::Accent));
                }
                let target = self.target.as_ref().map_or("", |t| t.value.as_str());
                (format!("{key}  {target}"), lines)
            }
        };
        self.detail_heading = heading;
        self.detail_items = items;
        self.detail_tokens = toks;
        self.detail_nav = ListNav::detail();
        self.detail_nav.set_len(self.detail_items.len());
        self.stack.push(Level::ItemDetail);
    }

    /// The trace goes on under an open hop.
    fn refresh_hop(&mut self) {
        let hops = self.mtr.hops();
        let Some(h) = hops.iter().find(|h| Some(h.idx) == self.detail_hop) else { return };
        self.detail_heading = format!("Hop #{}  {}", h.idx + 1, h.host());
        self.detail_items = hop_items(h);
        self.detail_tokens = tokens(&hop_text(h));
    }

    fn nav_key(&mut self, k: DeckKey) -> bool {
        let nav = match self.level() {
            Level::Picker => return self.picker.key(k),
            Level::ItemDetail => &mut self.detail_nav,
            Level::Pivot => &mut self.pivot_nav,
            Level::Results => match self.view {
                View::Dns => &mut self.dns_nav,
                View::Mtr => &mut self.mtr_nav,
                View::Tls => &mut self.tls_nav,
            },
        };
        nav.key(k)
    }

    fn save(&mut self, out: &mut Vec<Effect>) {
        let Some(t) = self.target.as_ref() else {
            self.toast("Nothing to export");
            return;
        };
        let report = Report {
            app: APP,
            target: &t.value,
            resolver: self.resolver_label(),
            generated_at: cz_kit::system::rfc3339(self.now_unix),
            dns: self.dns.as_ref(),
            mtr: self.mtr.hops(),
            http: &self.http,
            tls: self.tls_started.then_some(&self.tls),
        };
        let json = serde_json::to_string_pretty(&report).unwrap_or_default();
        let safe: String = t.value.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
        out.push(Effect::Save { name: format!("{safe}_{}.json", cz_kit::system::stamp(self.now_unix)), json });
    }

    /// The next resolver. The answers of the one before are not its own, so they go.
    fn cycle_resolver(&mut self, out: &mut Vec<Effect>) {
        self.resolver = (self.resolver + 1) % self.resolvers.len().max(1);
        self.forget_dns();
        if self.view == View::Dns && self.level() == Level::Results {
            self.fetch_view(false, out);
        }
        self.toast(format!("Resolver {}", self.resolver_label()));
    }

    fn cycle_view(&mut self, d: i32, out: &mut Vec<Effect>) {
        self.view = self.view.step(d);
        self.fetch_view(false, out);
    }

    /// Handle one key. Returns whether the screen may have changed.
    pub fn key(&mut self, k: DeckKey, out: &mut Vec<Effect>) -> bool {
        self.toast.clear();
        match k {
            k if self.nav_key(k) => {}
            DeckKey::Search => self.open_picker(Some(String::new()), out),
            DeckKey::TypeChar(c) if self.level() == Level::Picker => {
                self.open_picker(Some(c.to_string()), out);
            }
            DeckKey::Esc | DeckKey::Back => {
                if !self.back(out) && k == DeckKey::Esc {
                    out.push(Effect::Quit);
                }
            }
            DeckKey::Left | DeckKey::Right if matches!(self.level(), Level::Results | Level::ItemDetail) => {
                if self.level() == Level::ItemDetail {
                    self.pop();
                }
                self.cycle_view(if k == DeckKey::Left { -1 } else { 1 }, out);
            }
            DeckKey::Enter => match self.level() {
                Level::Picker => match self.picker.selected().cloned() {
                    Some(t) => self.set_target(t, out),
                    None => self.open_picker(Some(String::new()), out),
                },
                Level::Results => self.open_item_detail(),
                Level::ItemDetail => self.open_pivot(),
                Level::Pivot => self.query_selected_pivot(out),
            },
            DeckKey::Soft(n) => {
                let keys = self.softkeys();
                if !keys.get(n as usize).map(Softkey::usable).unwrap_or(false) {
                    if keys.get(n as usize).map(|s| s.locked).unwrap_or(false) {
                        self.toast("Passive: probes locked");
                    }
                    return true;
                }
                self.soft(n, out);
            }
            _ => return false,
        }
        true
    }

    fn query_selected_pivot(&mut self, out: &mut Vec<Effect>) {
        if let Some((kind, v)) = self.pivot_nav.selected(&self.pivot).cloned() {
            if matches!(kind, Kind::Ip | Kind::Fqdn) {
                self.set_target(Target::new(kind, v, APP, "pivot"), out);
            } else {
                out.push(Effect::Publish(vec![Target::new(kind, v, APP, "pivot")]));
                self.toast("Sent to hub");
            }
        }
    }

    fn soft(&mut self, n: u8, out: &mut Vec<Effect>) {
        let Some(label) = self.softkeys().get(n as usize).map(|k| k.label.clone()) else { return };
        match label.as_str() {
            "Close" | "Back" => {
                if !self.back(out) {
                    out.push(Effect::Quit);
                }
            }
            "Rslvr" => self.cycle_resolver(out),
            "Pivot" => self.open_pivot(),
            "Export" => self.save(out),
            "Type" => self.open_picker(Some(String::new()), out),
            "Clear" => self.picker.set_filter(""),
            "ToHub" => {
                if let Some((kind, v)) = self.pivot_nav.selected(&self.pivot).cloned() {
                    out.push(Effect::Publish(vec![Target::new(kind, v, APP, self.view.name())]));
                    self.toast("Sent to hub");
                }
            }
            "Query" => match self.level() {
                Level::Picker => {
                    if let Some(t) = self.picker.selected().cloned() {
                        self.set_target(t, out);
                    }
                }
                Level::Results | Level::ItemDetail => self.open_picker(None, out),
                Level::Pivot => self.query_selected_pivot(out),
            },
            _ => {}
        }
    }

    /// Text accepted from the input bar.
    pub fn input_accepted(&mut self, text: &str, out: &mut Vec<Effect>) {
        let entry = self.picker.accept(text, APP);
        self.picker.set_filter("");
        match entry {
            Some(Entry::Listed(t)) => self.set_target(t, out),
            Some(Entry::Typed(mut t)) => {
                t.label = "query".into();
                out.push(Effect::Publish(vec![t.clone()]));
                self.set_target(t, out);
            }
            None if text.trim().is_empty() => {}
            None => self.toast("Not an IP or hostname"),
        }
    }

    /// Live filter while typing in the picker.
    pub fn input_edited(&mut self, text: &str) {
        if self.level() == Level::Picker {
            self.picker.set_filter(text);
        }
    }

    pub fn input_cancelled(&mut self) {
        self.picker.set_filter("");
    }

    pub fn apply(&mut self, m: Msg) {
        if self.passive && !matches!(m, Msg::Saved(_)) {
            return;
        }
        match m {
            Msg::Dns { gen, result } if gen == self.dns_gen => {
                self.dns_busy = false;
                self.dns_err = result.error.clone();
                self.dns_nav.set_len(result.records.len());
                self.dns = Some(result);
            }
            Msg::DnsFailed { gen, error } if gen == self.dns_gen => {
                self.forget_dns();
                self.dns_err = Some(error);
            }
            Msg::MtrLines { gen, lines } if gen == self.mtr_gen => {
                for l in &lines {
                    self.mtr.feed(l);
                }
                self.mtr_nav.set_len(self.mtr.hops().len());
                self.refresh_hop();
            }
            Msg::MtrDone { gen, error } if gen == self.mtr_gen => {
                self.mtr_running = false;
                if self.mtr.hops().is_empty() {
                    self.mtr_err = error.or(Some("mtr: no hops".into()));
                }
            }
            Msg::Http { gen, chain, error } if gen == self.tls_gen => {
                let before = self.tls_items();
                self.http = chain;
                if let Some(e) = error {
                    self.tls_errs.push(e);
                }
                self.tls_done_part(&before);
            }
            Msg::TlsSession { gen, text } if gen == self.tls_gen => {
                let before = self.tls_items();
                parse::parse_openssl_brief(&text, &mut self.tls);
                self.tls_done_part(&before);
            }
            Msg::X509 { gen, text } if gen == self.tls_gen => {
                let before = self.tls_items();
                parse::parse_x509(&text, &mut self.tls);
                self.tls_done_part(&before);
            }
            Msg::TlsPartFailed { gen, error } if gen == self.tls_gen => {
                let before = self.tls_items();
                self.tls_errs.push(error);
                self.tls_done_part(&before);
            }
            Msg::Saved(r) => match r {
                Ok(path) => self.toast(format!("Saved {}", path.rsplit('/').next().unwrap_or(&path))),
                Err(e) => self.toast(cz_kit::system::save_error("Save failed", &e, 60)),
            },
            _ => {}
        }
    }

    fn tls_done_part(&mut self, before: &[Kv]) {
        self.tls_pending = self.tls_pending.saturating_sub(1);
        let items = self.tls_items();
        // The parts come in any order, and a late one can go above the cursor.
        let at = self.tls_nav.selected(before).filter(|_| self.tls_nav.sel > 0);
        match at.and_then(|kv| items.iter().position(|x| x == kv)) {
            Some(i) => self.tls_nav.moved(i, items.len()),
            None => self.tls_nav.set_len(items.len()),
        }
    }

    /// `[4]` leaves, `[8]` queries, and what stays between them keeps its place
    /// from level to level. Left and Right step through the views.
    pub fn softkeys(&self) -> Vec<Softkey> {
        let has = self.target.is_some();
        let export = Softkey::new("Export").enabled(has);
        let query = Softkey::probe("Query", self.passive);
        let resolver = Softkey::probe("Rslvr", self.passive);
        let leave = Softkey::close(self.stack.len() > 1);
        match self.level() {
            Level::Results => vec![leave, resolver, Softkey::new("Pivot").enabled(has), export, query],
            Level::Picker => vec![
                leave,
                resolver,
                Softkey::new("Type"),
                Softkey::new("Clear").enabled(!self.picker.filter.is_empty()),
                query.enabled(self.picker.selected().is_some()),
            ],
            Level::ItemDetail => {
                vec![leave, Softkey::none(), Softkey::new("Pivot").enabled(!self.selected_tokens().is_empty()), export, query]
            }
            Level::Pivot => vec![leave, resolver, Softkey::new("ToHub"), export, query],
        }
    }

    fn tls_items(&self) -> Vec<Kv> {
        let mut v = Vec::new();
        for e in &self.tls_errs {
            v.push(Kv::new("Error", e.clone()).tone(Tone::Bad));
        }
        if !self.http.is_empty() {
            let last = self.http.last().map(|r| r.status).unwrap_or(0);
            let tone = match last {
                200..=299 => Tone::Ok,
                300..=399 => Tone::Warn,
                _ => Tone::Bad,
            };
            v.push(Kv::new("Status", parse::status_chain(&self.http)).tone(tone));
            for r in &self.http {
                if let Some(loc) = r.header("location") {
                    v.push(Kv::new(format!("{} →", r.status), loc));
                }
            }
            let fin = self.http.last().unwrap();
            if let Some(s) = fin.header("server") {
                v.push(Kv::new("Server", s));
            }
            for (key, h) in [
                ("HSTS", "strict-transport-security"),
                ("CSP", "content-security-policy"),
                ("X-Frame", "x-frame-options"),
                ("X-CType", "x-content-type-options"),
                ("Referrer", "referrer-policy"),
            ] {
                match fin.header(h) {
                    Some(val) => v.push(Kv::new(key, val).tone(Tone::Ok)),
                    None => v.push(Kv::new(key, "missing").tone(Tone::Warn)),
                }
            }
        }
        let t = &self.tls;
        if let Some(p) = &t.protocol {
            let tone = if p == "TLSv1.3" || p == "TLSv1.2" { Tone::Ok } else { Tone::Bad };
            v.push(Kv::new("TLS", p.clone()).tone(tone));
        }
        if let Some(c) = &t.cipher {
            v.push(Kv::new("Cipher", c.clone()));
        }
        if let Some(g) = &t.group {
            v.push(Kv::new("Group", g.clone()));
        }
        if let Some(x) = &t.verification {
            v.push(Kv::new("Verify", x.clone()).tone(if x == "OK" { Tone::Ok } else { Tone::Bad }));
        }
        if let Some(s) = &t.subject {
            v.push(Kv::new("Subject", parse::common_name(s)));
        }
        if let Some(s) = &t.issuer {
            v.push(Kv::new("Issuer", parse::common_name(s)));
        }
        if let Some(na) = &t.not_after {
            let (text, tone) = match parse::days_left(na, self.now_unix) {
                Some(d) if d < 0 => (format!("EXPIRED {}d ago", -d), Tone::Bad),
                Some(d) if d < 14 => (format!("in {d} days"), Tone::Bad),
                Some(d) if d < 30 => (format!("in {d} days"), Tone::Warn),
                Some(d) => (format!("in {d} days"), Tone::Ok),
                None => (na.clone(), Tone::Fg),
            };
            v.push(Kv::new(
                "Expires",
                format!(
                    "{text}  {}",
                    na.split_whitespace().take(4).filter(|p| !p.contains(':')).collect::<Vec<_>>().join(" ")
                ),
            )
            .tone(tone));
        }
        for (i, s) in t.sans.iter().enumerate() {
            v.push(Kv::new(if i == 0 { format!("SAN ({})", t.sans.len()) } else { String::new() }, s.clone()));
        }
        v
    }

    fn chips(&self) -> Vec<Chip> {
        if self.passive {
            vec![Chip::new("[PASSIVE]", Tone::Warn)]
        } else if self.busy() {
            vec![Chip::new("[ACTIVE]", Tone::Warn)]
        } else {
            vec![Chip::new("[IDLE]", Tone::Ok)]
        }
    }

    const DNS_COLS: &'static [Col] =
        &[("Name", 6, 98, false), ("Type", 108, 38, false), ("Value", 150, 122, false), ("TTL", 276, 32, true)];
    const MTR_COLS: &'static [Col] = &[
        ("#", 6, 18, true),
        ("Host / IP", 28, 136, false),
        ("Loss", 168, 34, true),
        ("Avg", 206, 48, true),
        ("Avg|Wst", 262, 44, false),
    ];
    const PIVOT_COLS: &'static [Col] = &[("Token", 6, 236, false), ("Kind", 248, 56, false)];

    pub fn search_view(&self) -> bool {
        self.level() == Level::Picker
    }

    pub fn render(&self) -> Screen {
        let target = self.target.as_ref().map(|t| t.value.as_str()).unwrap_or("");
        let (title, body, progress) = match self.level() {
            Level::Picker => {
                let empty = if self.picker.filter.is_empty() {
                    "No targets yet"
                } else {
                    "No saved target matches"
                };
                let mut t = Table::windowed(TargetPicker::COLUMNS, &self.picker.nav, |_| Row::default())
                    .header(format!("Resolver: {}", self.resolver_label()))
                    .empty(empty);
                t.rows = self.picker.visible_rows();
                ("Pick target".to_string(), Body::Table(t), String::new())
            }
            Level::ItemDetail => {
                let d = Detail::windowed(&self.detail_heading, &self.detail_nav, &self.detail_items);
                (format!("{} Detail", self.view.name()), Body::Detail(d), String::new())
            }
            Level::Pivot => {
                let t = Table::windowed(Self::PIVOT_COLS, &self.pivot_nav, |i| {
                    let (k, v) = &self.pivot[i];
                    Row::new([fit_px(v, 236), k.as_str().to_string()])
                })
                .header("Names and addresses found here");
                ("Pivot".to_string(), Body::Table(t), String::new())
            }
            Level::Results => match self.view {
                View::Dns => (format!("< DNS > {target}"), Body::Table(self.dns_table(target)), String::new()),
                View::Mtr => {
                    let p = if self.mtr_running { format!("{}/5", self.mtr.cycles().min(5)) } else { String::new() };
                    (format!("< MTR > {target}"), Body::Table(self.mtr_table(target)), p)
                }
                View::Tls => {
                    let items = self.tls_items();
                    let heading = if self.http.is_empty() {
                        format!("{target}:443")
                    } else {
                        format!("{target}:443  {}", parse::status_chain(&self.http))
                    };
                    let empty = if self.tls_pending > 0 { format!("Connecting to {target}:443…") } else { "No TLS/HTTP data".into() };
                    let d = Detail::windowed(heading, &self.tls_nav, &items).empty(empty);
                    (format!("< TLS > {target}"), Body::Detail(d), String::new())
                }
            },
        };
        Screen {
            title,
            chips: self.chips(),
            softkeys: self.softkeys(),
            busy: self.busy(),
            search_view: self.search_view(),
            progress,
            toast: self.toast.clone(),
            body,
            popup: None,
            keep_awake: false,
        }
    }

    fn dns_table(&self, target: &str) -> Table {
        let res = self.resolver_label();
        let Some(d) = &self.dns else {
            let empty = if self.dns_busy {
                format!("Querying {target} @{res}…")
            } else if let Some(e) = &self.dns_err {
                e.clone()
            } else {
                "Not queried yet".into()
            };
            return Table::windowed(Self::DNS_COLS, &self.dns_nav, |_| Row::default()).empty(empty);
        };
        let server = d.server.clone().unwrap_or_else(|| res.to_string());
        let ms = d.latency_ms().map(|m| format!("{m}ms")).unwrap_or_default();
        let header = format!("@{server}  {ms}  {}  {} rr", d.status(), d.records.len());
        let empty = match (&d.error, d.status()) {
            (Some(e), _) => format!("dig: {e}"),
            (None, "NXDOMAIN") => format!("NXDOMAIN: {target}"),
            (None, s) if !s.is_empty() && s != "NOERROR" => format!("{s}: {target}"),
            _ => "No records".into(),
        };
        Table::windowed(Self::DNS_COLS, &self.dns_nav, |i| {
            let r = &d.records[i];
            let value = parse::value_cell(r);
            let row = Row::new([
                fit_px(&r.name, 98),
                fit_px(&parse::type_cell(r), 38),
                fit_px(&value, 122),
                fit_px(&r.ttl.to_string(), 32),
            ]);
            if self.busy() && self.dns_busy {
                row.tone(Tone::Dim)
            } else {
                row
            }
        })
        .header(header)
        .empty(empty)
    }

    fn mtr_table(&self, target: &str) -> Table {
        let hops = self.mtr.hops();
        let max = hops.iter().filter_map(Hop::worst_ms).fold(1.0f32, f32::max);
        let empty = match &self.mtr_err {
            Some(e) => e.clone(),
            None if self.mtr_running => format!("Tracing {target}…"),
            None => "No path yet".into(),
        };
        Table::windowed(Self::MTR_COLS, &self.mtr_nav, |i| {
            let h = &hops[i];
            let loss = h.loss_pct();
            let avg = h.avg_ms().map(|a| format!("{a:.1}ms")).unwrap_or_else(|| "--".into());
            let row = Row::new([
                (h.idx + 1).to_string(),
                fit_px(h.host(), 136),
                format!("{loss:.0}%"),
                fit_px(&avg, 48),
                String::new(),
            ])
            .bars(h.avg_ms().unwrap_or(0.0) / max, h.worst_ms().unwrap_or(0.0) / max);
            if h.ip.is_none() || loss >= 100.0 {
                row.tone(Tone::Bad)
            } else if loss > 0.0 {
                row.tone(Tone::Warn)
            } else {
                row
            }
        })
        .bar(264, 42)
        .empty(empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    fn fx(name: &str) -> String {
        read_fixture(&format!("lookglass/{name}")).unwrap()
    }

    fn model() -> Model {
        let mut m = Model::new(resolvers(Some("192.168.1.1".into())), false, 1_796_342_400);
        let mut f = HubFile::default();
        f.push_front([
            Target::new(Kind::Cidr, "10.0.20.0/24", "cz-jack", "VLAN 20"),
            Target::new(Kind::Fqdn, "kali.org", "cz-pktlens", "DNS"),
        ]);
        m.refresh_hub(&f);
        m
    }

    fn press(m: &mut Model, k: DeckKey) -> Vec<Effect> {
        let mut out = Vec::new();
        m.key(k, &mut out);
        out
    }

    #[test]
    fn lan_resolver_skips_stub() {
        assert_eq!(lan_resolver("nameserver 127.0.0.53\nnameserver 10.0.20.1\n").as_deref(), Some("10.0.20.1"));
        assert_eq!(lan_resolver("# x\n"), None);
        assert_eq!(resolvers(None).len(), 3);
    }

    #[test]
    fn picker_to_dns_detail_and_pivot() {
        let mut m = model();
        assert_eq!(m.level(), Level::Picker);
        // CIDRs are filtered out of lookglass's picker.
        assert_eq!(m.picker.shown().len(), 1);
        let fx_ = press(&mut m, DeckKey::Enter);
        let gen = match &fx_[..] {
            [Effect::Dig { gen, target, server: None }] if target == "kali.org" => *gen,
            other => panic!("{other:?}"),
        };
        assert!(m.render().busy);
        m.apply(Msg::Dns { gen, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        let s = m.render();
        assert_eq!(s.title, "< DNS > kali.org");
        let labels: Vec<&str> = s.softkeys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["Close", "Rslvr", "Pivot", "Export", "Query"]);
        let t = s.table().unwrap();
        assert!(t.header.starts_with("@1.1.1.1"), "{}", t.header);
        assert_eq!(t.rows.len(), 5);
        assert_eq!(t.total, 16);

        // Long TXT values are shown completely in the Enter detail drilldown.
        for _ in 0..14 {
            press(&mut m, DeckKey::Down);
        }
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert_eq!(m.level(), Level::ItemDetail);
        assert!(m.render().text().contains("v=spf1"), "{}", m.render().text());
        press(&mut m, DeckKey::Back);
        assert_eq!(m.level(), Level::Results);

        // Back to an A record, Pivot opens the pivot sheet directly.
        for _ in 0..20 {
            press(&mut m, DeckKey::Up);
        }
        assert!(press(&mut m, DeckKey::Soft(2)).is_empty());
        assert_eq!(m.level(), Level::Pivot);
        let s = m.render();
        assert!(s.text().contains("104.18."), "{}", s.text());
        // ToHub publishes the token.
        press(&mut m, DeckKey::Down);
        let out = press(&mut m, DeckKey::Soft(2));
        assert!(matches!(&out[..], [Effect::Publish(t)] if t[0].kind == Kind::Ip && t[0].source == APP));
        // Enter queries it.
        let out = press(&mut m, DeckKey::Enter);
        assert!(matches!(&out[..], [Effect::Dig { target, .. }] if target.starts_with("104.18.")));
        assert_eq!(m.stack, vec![Level::Results]);
    }

    #[test]
    fn arrows_step_through_the_views() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        let Effect::Dig { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Dns { gen, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        // From a record too: its detail closes.
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::ItemDetail);
        let out = press(&mut m, DeckKey::Right);
        assert_eq!(m.level(), Level::Results);
        let gen = match &out[..] {
            [Effect::Mtr { gen, .. }] => *gen,
            o => panic!("{o:?}"),
        };
        let lines: Vec<String> = fx("mtr_raw_kali.org.txt").lines().map(String::from).collect();
        m.apply(Msg::MtrLines { gen, lines });
        let s = m.render();
        assert_eq!(s.title, "< MTR > kali.org");
        assert_eq!(s.progress, "3/5");
        let t = s.table().unwrap();
        assert_eq!(t.rows.len(), 5, "MTR shows 5 hops per viewport");
        assert_eq!(t.total, 9);
        assert!(t.rows[0].cells[1].contains("_gateway"));
        assert!(t.rows.iter().all(|r| (0.0..=1.0).contains(&r.bar) && (0.0..=1.0).contains(&r.bar2)));
        m.apply(Msg::MtrDone { gen, error: None });
        assert!(m.render().progress.is_empty());

        let out = press(&mut m, DeckKey::Right);
        let gen = match &out[..] {
            [Effect::Tls { gen, target }] if target == "kali.org" => *gen,
            o => panic!("{o:?}"),
        };
        m.apply(Msg::Http { gen, chain: parse::parse_curl_head(&fx("curl_head_kali.org.txt")), error: None });
        m.apply(Msg::TlsSession { gen, text: fx("openssl_kali.org.txt") });
        m.apply(Msg::X509 { gen, text: fx("openssl_x509_kali.org.txt") });
        let s = m.render();
        let text = s.text();
        assert!(!s.busy);
        assert!(text.contains("Status: 301 → 200"), "{text}");
        assert!(text.contains("HSTS: max-age=2592000"), "{text}");
        assert!(text.contains("CSP: missing"), "{text}");
        for _ in 0..30 {
            press(&mut m, DeckKey::Down);
        }
        let text = m.render().text();
        assert!(text.contains("Expires: in 65 days  Feb 7 2027"), "{text}");
        assert!(text.contains("*.kali.org"), "{text}");

        // Cycling back to DNS does not re-query (already fetched).
        assert!(press(&mut m, DeckKey::Right).is_empty());
        assert_eq!(m.view, View::Dns);

        // Query is the main key, and Close takes its old place.
        assert!(press(&mut m, DeckKey::Soft(4)).is_empty());
        assert_eq!((m.level(), m.softkeys()[0].label.as_str()), (Level::Picker, "Back"));
        press(&mut m, DeckKey::Soft(0));
        assert_eq!(press(&mut m, DeckKey::Soft(0)), vec![Effect::Quit]);
    }

    #[test]
    fn resolver_cycle_requeries_dns() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(matches!(&out[..], [Effect::Dig { server: Some(s), .. }] if s == "192.168.1.1"));
        assert_eq!(m.render().toast, "Resolver LAN DHCP");
        let out = press(&mut m, DeckKey::Soft(1));
        assert!(matches!(&out[..], [Effect::Dig { server: Some(s), .. }] if s == "1.1.1.1"));
    }

    fn traced() -> Model {
        let mut m = model();
        let out = press(&mut m, DeckKey::Enter);
        let Effect::Dig { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Dns { gen, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        let out = press(&mut m, DeckKey::Right);
        let [Effect::Mtr { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let lines = fx("mtr_raw_kali.org.txt").lines().map(String::from).collect();
        m.apply(Msg::MtrLines { gen: *gen, lines });
        m
    }

    #[test]
    fn another_resolver_makes_the_old_answers_void() {
        let mut m = traced();
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty(), "nothing is asked on the MTR view");
        assert!(m.dns.is_none());
        let out = press(&mut m, DeckKey::Left);
        let [Effect::Dig { gen, server: Some(s), .. }] = &out[..] else { panic!("{out:?}") };
        assert_eq!(s, "192.168.1.1");

        // The answer of the resolver before comes too late.
        let late = *gen;
        press(&mut m, DeckKey::Right);
        press(&mut m, DeckKey::Soft(1));
        m.apply(Msg::Dns { gen: late, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        assert!(m.dns.is_none());

        // A change on the pivot sheet counts when the records show again.
        let out = press(&mut m, DeckKey::Left);
        let [Effect::Dig { gen, .. }] = &out[..] else { panic!("{out:?}") };
        m.apply(Msg::Dns { gen: *gen, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        press(&mut m, DeckKey::Soft(2));
        assert_eq!(m.level(), Level::Pivot);
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty());
        let out = press(&mut m, DeckKey::Back);
        assert!(matches!(&out[..], [Effect::Dig { server: Some(s), .. }] if s == "9.9.9.9"), "{out:?}");

        m.passive = true;
        let before = m.resolver;
        assert!(press(&mut m, DeckKey::Soft(1)).is_empty());
        assert_eq!((m.resolver, m.toast.as_str()), (before, "Passive: probes locked"));
        assert!(m.softkeys()[1].locked);
    }

    #[test]
    fn a_query_for_the_same_target_keeps_the_other_views() {
        let mut m = traced();
        press(&mut m, DeckKey::Left);
        let mut out = Vec::new();
        m.set_target(m.target.clone().unwrap(), &mut out);
        assert!(matches!(&out[..], [Effect::Dig { .. }]), "{out:?}");
        assert!(m.mtr_running && !m.mtr.hops().is_empty(), "the trace goes on");

        let mut m = traced();
        press(&mut m, DeckKey::Soft(4));
        assert_eq!(m.level(), Level::Picker);
        let out = press(&mut m, DeckKey::Enter);
        assert!(matches!(&out[..], [Effect::StopMtr, Effect::Mtr { target, .. }] if target == "kali.org"), "{out:?}");
        assert_eq!((m.level(), m.view), (Level::Results, View::Mtr));
        assert!(m.render().table().unwrap().rows.is_empty(), "this view starts again");
        assert!(press(&mut m, DeckKey::Left).is_empty(), "the DNS answers are still there");
        assert_eq!(m.render().table().unwrap().total, 16);

        // A failed refresh does not show the old answers as new ones.
        let mut out = Vec::new();
        m.set_target(m.target.clone().unwrap(), &mut out);
        let [Effect::Dig { gen, .. }] = &out[..] else { panic!("{out:?}") };
        assert_eq!(m.render().table().unwrap().total, 16);
        m.apply(Msg::DnsFailed { gen: *gen, error: "dig: timed out".into() });
        assert!(m.render().text().contains("timed out"), "{}", m.render().text());

        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "example.com", "x", ""), &mut out);
        assert!(!m.mtr_started && m.dns.is_none(), "another target has nothing yet");
    }

    #[test]
    fn an_open_hop_follows_the_trace() {
        let mut m = traced();
        press(&mut m, DeckKey::Down);
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.level(), Level::ItemDetail);
        let loss = |m: &Model| m.detail_items.iter().find(|kv| kv.key == "Loss").unwrap().value.clone();
        press(&mut m, DeckKey::End);
        let before = loss(&m);
        m.apply(Msg::MtrLines { gen: m.mtr_gen, lines: vec!["x 1 99".into(), "h 1 10.9.9.9".into(), "p 1 250000 99".into()] });
        assert_ne!(loss(&m), before);
        let text = m.render().text();
        assert!(text.contains("IP: 10.9.9.9") && text.contains("Last: 250.0 ms"), "{text}");
        assert_eq!(m.detail_nav.sel, 7, "the cursor stays");
        press(&mut m, DeckKey::Soft(2));
        assert!(m.render().text().contains("10.9.9.9"), "the pivot has the new address");
    }

    #[test]
    fn a_tls_line_opens_whole_and_keeps_its_pivot() {
        let mut m = model();
        m.view = View::Tls;
        let out = press(&mut m, DeckKey::Enter);
        let [Effect::Tls { gen, .. }] = &out[..] else { panic!("{out:?}") };
        let gen = *gen;
        m.apply(Msg::X509 { gen, text: fx("openssl_x509_kali.org.txt") });
        press(&mut m, DeckKey::Down);
        let at = |m: &Model| m.tls_nav.selected(&m.tls_items()).unwrap().clone();
        let issuer = at(&m);
        assert_eq!(issuer.key, "Issuer");

        // The headers come later, and go above it.
        let policy = "default-src 'self'; script-src 'self' https://cdn.example.com; ".repeat(6);
        let mut chain = parse::parse_curl_head(&fx("curl_head_kali.org.txt"));
        chain.last_mut().unwrap().headers.push(("content-security-policy".into(), policy.clone()));
        m.apply(Msg::Http { gen, chain, error: None });
        assert_eq!(at(&m), issuer);
        assert!(press(&mut m, DeckKey::Enter).is_empty());
        assert_eq!(m.level(), Level::ItemDetail);
        assert!(m.render().text().contains("O = ") || m.render().text().contains("O="), "the whole name: {}", m.render().text());
        press(&mut m, DeckKey::Back);

        while at(&m).key != "CSP" {
            assert!(m.tls_nav.sel > 0);
            press(&mut m, DeckKey::Up);
        }
        press(&mut m, DeckKey::Enter);
        assert_eq!(m.detail_heading, "CSP  kali.org");
        let value = m.detail_items.iter().filter(|kv| kv.key != "Pivot");
        assert_eq!(value.clone().map(|kv| kv.value.as_str()).collect::<String>().replace(' ', ""), policy.replace(' ', ""));
        assert!(value.count() > 5);
        assert!(m.detail_items.iter().all(|kv| cz_kit::row_px(&kv.value) <= 224));
        assert_eq!(m.softkeys()[2].label, "Pivot");
        press(&mut m, DeckKey::Soft(2));
        assert!(m.render().text().contains("cdn.example.com"), "{}", m.render().text());
    }

    #[test]
    fn enter_in_the_input_takes_the_highlighted_match() {
        let mut m = model();
        let mut f = HubFile::default();
        f.push_front([
            Target::new(Kind::Ip, "10.0.20.1", "cz-jack", "Default GW"),
            Target::new(Kind::Fqdn, "intranet.lan", "cz-pktlens", "DNS"),
        ]);
        m.refresh_hub(&f);
        for (part, whole) in [("intra", "intranet.lan"), ("10.0", "10.0.20.1")] {
            press(&mut m, DeckKey::Search);
            m.input_edited(part);
            let mut out = Vec::new();
            m.input_accepted(part, &mut out);
            assert!(matches!(&out[..], [Effect::Dig { target, .. }] if target == whole), "{part}: {out:?}");
            assert!(m.toast.is_empty() && m.picker.filter.is_empty());
        }
        // Up and Down choose a row, also with no text at all.
        press(&mut m, DeckKey::Search);
        press(&mut m, DeckKey::Up);
        let row = m.picker.selected().unwrap().value.clone();
        let mut out = Vec::new();
        m.input_accepted("", &mut out);
        assert_eq!(m.target.as_ref().unwrap().value, row);
        // The list moved before the field was open, so an empty field means nothing.
        press(&mut m, DeckKey::Soft(4));
        press(&mut m, DeckKey::Down);
        press(&mut m, DeckKey::Search);
        let mut out = Vec::new();
        m.input_accepted("", &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn stale_results_are_ignored() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        m.apply(Msg::Dns { gen: 999, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        assert!(m.render().table().unwrap().rows.is_empty());
    }

    #[test]
    fn nxdomain_is_shown() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "cz-deck.invalid", "x", ""), &mut out);
        let Effect::Dig { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Dns { gen, result: parse::parse_dig(&fx("dig_cz-deck.invalid.txt")) });
        let t = m.render();
        assert!(t.text().contains("NXDOMAIN: cz-deck.invalid"), "{}", t.text());
    }

    #[test]
    fn passive_locks_probes() {
        let mut m = Model::new(resolvers(None), true, 0);
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        assert!(out.is_empty(), "no packets under passive: {out:?}");
        let s = m.render();
        assert!(s.softkeys[4].locked);
        assert_eq!(s.chips[0].text, "[PASSIVE]");
        assert!(press(&mut m, DeckKey::Soft(4)).is_empty());
        assert_eq!(m.level(), Level::Results);
        assert_eq!(m.render().toast, "Passive: probes locked");
        assert!(press(&mut m, DeckKey::Right).is_empty());
    }

    #[test]
    fn passive_cancels_inflight_probes_and_discards_late_completions() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        let Effect::Dig { gen: dns_gen, .. } = out[0].clone() else { panic!("{out:?}") };
        let out = press(&mut m, DeckKey::Right);
        let Effect::Mtr { gen: mtr_gen, .. } = out[0].clone() else { panic!("{out:?}") };
        let out = press(&mut m, DeckKey::Right);
        let Effect::Tls { gen: tls_gen, .. } = out[0].clone() else { panic!("{out:?}") };
        assert!(m.busy());

        let mut stop_out = Vec::new();
        assert!(m.set_passive(true, &mut stop_out));
        assert_eq!(stop_out, vec![Effect::StopAll]);
        assert!(!m.busy());
        assert_eq!(m.toast, "Stopped by Passive");

        m.apply(Msg::Dns {
            gen: dns_gen,
            result: parse::parse_dig(&fx("dig_kali.org.txt")),
        });
        m.apply(Msg::MtrLines {
            gen: mtr_gen,
            lines: vec!["h 0 10.0.0.1".into(), "p 0 1200".into()],
        });
        m.apply(Msg::TlsSession {
            gen: tls_gen,
            text: "Protocol version: TLSv1.3\nCiphersuite: TLS_AES_256_GCM_SHA384\n".into(),
        });
        let mut resume_out = Vec::new();
        m.set_passive(false, &mut resume_out);
        m.apply(Msg::Dns {
            gen: dns_gen,
            result: parse::parse_dig(&fx("dig_kali.org.txt")),
        });
        assert!(m.dns.is_none());
        assert!(m.mtr.hops().is_empty());
        assert!(m.tls.protocol.is_none());
    }

    #[test]
    fn typed_input_and_exit() {
        let mut m = model();
        let out = press(&mut m, DeckKey::Search);
        assert!(matches!(&out[..], [Effect::FocusInput { .. }]));
        let out = press(&mut m, DeckKey::TypeChar('1'));
        assert!(matches!(&out[..], [Effect::FocusInput { initial, .. }] if initial == "1"));
        let mut out = Vec::new();
        m.input_accepted("example.com", &mut out);
        assert!(matches!(&out[0], Effect::Publish(t) if t[0].value == "example.com"));
        assert!(matches!(&out[1], Effect::Dig { target, .. } if target == "example.com"));
        let mut out = Vec::new();
        m.input_accepted("not a target!", &mut out);
        assert!(out.is_empty());
        // Results is root now: Backspace stays, Esc quits.
        assert!(press(&mut m, DeckKey::Back).is_empty());
        assert_eq!(press(&mut m, DeckKey::Esc), vec![Effect::Quit]);
    }

    #[test]
    fn save_report() {
        let mut m = model();
        let mut out = Vec::new();
        m.set_target(Target::new(Kind::Fqdn, "kali.org", "x", ""), &mut out);
        let Effect::Dig { gen, .. } = out[0].clone() else { panic!() };
        m.apply(Msg::Dns { gen, result: parse::parse_dig(&fx("dig_kali.org.txt")) });
        let out = press(&mut m, DeckKey::Soft(3));
        let [Effect::Save { name, json }] = &out[..] else { panic!("{out:?}") };
        assert!(name.starts_with("kali.org_20261204-") && name.ends_with(".json"), "{name}");
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(v["target"], "kali.org");
        assert_eq!(v["dns"]["records"].as_array().unwrap().len(), 16);
    }
}
