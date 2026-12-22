use std::collections::{HashMap, VecDeque};

use cz_cap::gpsd::{FixMode, GnssFix};
use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::PreflightCheck;
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

use crate::gpx::{self, TrackPoint};
use crate::parse::{RadioType, Sighting};
use crate::wigle;

pub const APP: &str = "cz-wardrive";
pub const TITLE: &str = "Wardrive";

pub const MAX_WIFI: usize = 512;
pub const MAX_BLE: usize = 256;
pub const MAX_LOG_LINES: usize = 200;
pub const MAX_TRACK_POINTS: usize = 4096;

const LIST_COLS: &[Col] = &[("Nearby", 6, 236, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    Ready,
    Survey,
    Targets,
    TargetDetail,
    Raw,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Passive,
    ExtMonitor,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    EnterDemo,
    ContinueNoGps,
    StartSurvey,
    StopSurvey,
    SaveCsv,
    SaveGpx,
    PushHub(Target),
    LaunchZmx,
}

#[derive(Clone, Debug)]
struct StoredEntry {
    sighting: Sighting,
    last_seq: u64,
}

pub fn plain_auth(s: &Sighting) -> &'static str {
    if s.radio == RadioType::Ble {
        return "BLE";
    }
    if s.auth_mode.contains("WPA3") && s.auth_mode.contains("WPA2") {
        "WPA2/3"
    } else if s.auth_mode.contains("WPA3") {
        "WPA3"
    } else if s.auth_mode.contains("EAP") {
        "Work"
    } else if s.auth_mode.contains("WPA2") || s.auth_mode.contains("WPA") {
        "WPA2"
    } else if s.auth_mode.contains("WEP") {
        "WEP"
    } else {
        "Open"
    }
}

pub fn plain_security_long(s: &Sighting) -> &'static str {
    if s.radio == RadioType::Ble {
        return "Bluetooth LE device";
    }
    if s.auth_mode.contains("WPA3") && s.auth_mode.contains("WPA2") {
        "WPA2 / WPA3 mixed"
    } else if s.auth_mode.contains("WPA3") {
        "WPA3 personal"
    } else if s.auth_mode.contains("EAP") {
        "Enterprise Wi-Fi (802.1X)"
    } else if s.auth_mode.contains("WPA2") {
        "WPA2 password"
    } else if s.auth_mode.contains("WPA") {
        "WPA password (legacy)"
    } else if s.auth_mode.contains("WEP") {
        "WEP (weak encryption)"
    } else {
        "Open network (no password)"
    }
}

pub fn signal_bars(rssi: i32) -> &'static str {
    if rssi >= -58 {
        "||||"
    } else if rssi >= -70 {
        "|||."
    } else if rssi >= -82 {
        "||.."
    } else {
        "|..."
    }
}

pub fn signal_word(rssi: i32) -> &'static str {
    if rssi >= -58 {
        "Strong"
    } else if rssi >= -70 {
        "Good"
    } else if rssi >= -82 {
        "Fair"
    } else {
        "Weak"
    }
}

pub struct Model {
    pub stack: ViewStack<View>,
    pub mode: CaptureMode,
    pub running: bool,
    pub demo: bool,
    pub no_gps: bool,
    pub preflight: PreflightCheck,
    pub fix: GnssFix,
    pub ext_ifaces: Vec<String>,
    pub loot: Option<LootDir>,
    pub watchlist: Vec<String>,
    pub selected_mac: Option<String>,
    pub toast: String,
    pub uart_live: bool,
    entries: HashMap<String, StoredEntry>,
    track: VecDeque<TrackPoint>,
    seq: u64,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub ready_nav: ListNav,
    pub survey_nav: ListNav,
    pub targets_nav: ListNav,
    pub detail_nav: ListNav,
    pub raw_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        demo: bool,
        preflight: PreflightCheck,
        ext_ifaces: Vec<String>,
        loot: Option<LootDir>,
        watchlist: Vec<String>,
    ) -> Self {
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(4);
        let mut ready_nav = ListNav::detail();
        ready_nav.set_len(4);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(5);
        let root = if preflight.ready {
            View::Ready
        } else {
            View::Preflight
        };
        Self {
            stack: ViewStack::new(root),
            mode: CaptureMode::Passive,
            running: false,
            demo,
            no_gps: false,
            preflight,
            fix: GnssFix::default(),
            ext_ifaces,
            loot,
            watchlist,
            selected_mac: None,
            toast: String::new(),
            uart_live: false,
            entries: HashMap::new(),
            track: VecDeque::new(),
            seq: 0,
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav,
            ready_nav,
            survey_nav: ListNav::table(),
            targets_nav: ListNav::table(),
            detail_nav: ListNav::detail(),
            raw_nav: ListNav::detail(),
            help_nav,
        }
    }

    pub fn view(&self) -> View {
        self.stack.current()
    }

    pub fn wifi_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.sighting.radio == RadioType::Wifi)
            .count()
    }

    pub fn ble_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.sighting.radio == RadioType::Ble)
            .count()
    }

    pub fn watch_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.sighting.watch_hit)
            .count()
    }

    pub fn vault_locked(&self) -> bool {
        self.loot
            .as_ref()
            .is_some_and(|l| l.mode == StorageMode::TmpfsFallback)
    }

    pub fn ext_iface(&self) -> Option<&str> {
        self.ext_ifaces.first().map(String::as_str)
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready {
            self.no_gps = false;
            if self.stack.root() == View::Preflight {
                self.stack.replace_in_place(View::Preflight, View::Ready);
            }
        } else if !self.demo && !self.no_gps && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    fn evict_if_full(&mut self, radio: RadioType) {
        let cap = match radio {
            RadioType::Wifi => MAX_WIFI,
            RadioType::Ble => MAX_BLE,
        };
        let count = self
            .entries
            .values()
            .filter(|e| e.sighting.radio == radio)
            .count();
        if count < cap {
            return;
        }
        if let Some(oldest_key) = self
            .entries
            .iter()
            .filter(|(_, e)| e.sighting.radio == radio)
            .min_by_key(|(_, e)| e.last_seq)
            .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }
    }

    pub fn record_sightings(&mut self, items: Vec<Sighting>) -> usize {
        let mut new_watch_hits = 0usize;
        let now_ts = self
            .fix
            .utc_time
            .clone()
            .unwrap_or_else(|| cz_kit::system::rfc3339(current_unix_secs()));
        for mut s in items {
            self.seq += 1;
            let key = s.mac.clone();
            let watch = wigle::matches_watchlist(&self.watchlist, &s.mac, &s.name);
            if let Some(existing) = self.entries.get_mut(&key) {
                existing.last_seq = self.seq;
                existing.sighting.hits += 1;
                existing.sighting.rssi = s.rssi;
                if !s.name.is_empty() {
                    existing.sighting.name = s.name;
                }
                if s.channel != 0 {
                    existing.sighting.channel = s.channel;
                    existing.sighting.freq_mhz = s.freq_mhz;
                }
                if !s.auth_mode.is_empty() {
                    existing.sighting.auth_mode = s.auth_mode;
                }
                existing.sighting.last_seen = now_ts.clone();
                if s.lat.is_some() {
                    existing.sighting.lat = s.lat;
                    existing.sighting.lon = s.lon;
                    existing.sighting.alt_m = s.alt_m;
                    existing.sighting.hdop = s.hdop;
                } else if self.fix.lat.is_some() && existing.sighting.lat.is_none() {
                    existing.sighting.lat = self.fix.lat;
                    existing.sighting.lon = self.fix.lon;
                    existing.sighting.alt_m = self.fix.alt_m;
                    existing.sighting.hdop = self.fix.hdop;
                }
                if watch && !existing.sighting.watch_hit {
                    existing.sighting.watch_hit = true;
                    new_watch_hits += 1;
                    wigle::append_alert_event(&existing.sighting);
                }
            } else {
                self.evict_if_full(s.radio);
                if s.first_seen.is_empty() {
                    s.first_seen = now_ts.clone();
                }
                s.last_seen = now_ts.clone();
                if s.lat.is_none() && self.fix.lat.is_some() {
                    s.lat = self.fix.lat;
                    s.lon = self.fix.lon;
                    s.alt_m = self.fix.alt_m;
                    s.hdop = self.fix.hdop;
                }
                s.watch_hit = watch;
                if watch {
                    new_watch_hits += 1;
                    wigle::append_alert_event(&s);
                }
                self.entries.insert(
                    key,
                    StoredEntry {
                        sighting: s,
                        last_seq: self.seq,
                    },
                );
            }
        }
        self.targets_nav.set_len(self.entries.len());
        self.survey_nav.set_len(self.entries.len().min(3));
        if self.selected_mac.is_none() {
            self.selected_mac = self.sorted_entries().first().map(|s| s.mac.clone());
        }
        new_watch_hits
    }

    pub fn sorted_entries(&self) -> Vec<Sighting> {
        let mut v: Vec<Sighting> = self.entries.values().map(|e| e.sighting.clone()).collect();
        v.sort_by(|a, b| {
            b.watch_hit
                .cmp(&a.watch_hit)
                .then_with(|| b.rssi.cmp(&a.rssi))
                .then_with(|| a.mac.cmp(&b.mac))
        });
        v
    }

    pub fn recent_entries(&self, limit: usize) -> Vec<Sighting> {
        let mut v: Vec<&StoredEntry> = self.entries.values().collect();
        v.sort_by(|a, b| {
            b.sighting
                .watch_hit
                .cmp(&a.sighting.watch_hit)
                .then_with(|| b.last_seq.cmp(&a.last_seq))
        });
        v.into_iter()
            .take(limit)
            .map(|e| e.sighting.clone())
            .collect()
    }

    pub fn all_entries(&self) -> Vec<Sighting> {
        self.sorted_entries()
    }

    pub fn record_fix(&mut self, fix: &GnssFix) {
        if fix.mode == FixMode::NoFix {
            return;
        }
        let (Some(lat), Some(lon)) = (fix.lat, fix.lon) else {
            return;
        };
        if !gpx::valid_coord(lat, lon) {
            return;
        }
        let time = fix
            .utc_time
            .as_deref()
            .and_then(gpx::normalize_gpx_time)
            .or_else(|| fix.epoch_secs.map(cz_cap::gpsd::format_utc_rfc3339));
        let ele = fix.alt_m.filter(|v| v.is_finite());
        if let Some(last) = self.track.back() {
            if (last.lat - lat).abs() < 1e-7
                && (last.lon - lon).abs() < 1e-7
                && last.time == time
            {
                return;
            }
        }
        if self.track.len() >= MAX_TRACK_POINTS {
            self.track.pop_front();
        }
        self.track.push_back(TrackPoint {
            lat,
            lon,
            ele,
            time,
            name: None,
        });
    }

    pub fn track_points(&self) -> Vec<TrackPoint> {
        if !self.track.is_empty() {
            return self.track.iter().cloned().collect();
        }
        let entries = self.all_entries();
        gpx::track_points_from_sightings(&entries)
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn open_detail(&mut self, mac: String) {
        self.selected_mac = Some(mac);
        self.detail_nav.set_len(6);
        self.detail_nav.select(0);
        self.stack.push(View::TargetDetail);
    }

    fn open_raw(&mut self) {
        let extra = self.logs.len().min(8);
        self.raw_nav.set_len(6 + extra);
        self.raw_nav.select(0);
        self.stack.push(View::Raw);
    }

    fn toggle_mode(&mut self) {
        if self.ext_ifaces.is_empty() {
            self.toast = "No USB Wi-Fi adapter".into();
        } else {
            self.mode = match self.mode {
                CaptureMode::Passive => CaptureMode::ExtMonitor,
                CaptureMode::ExtMonitor => CaptureMode::Passive,
            };
            self.toast = match self.mode {
                CaptureMode::Passive => "Passive Wi-Fi + BLE".into(),
                CaptureMode::ExtMonitor => "USB monitor mode".into(),
            };
        }
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            if leaving == View::Survey && self.running {
                self.running = false;
                self.push_log("survey paused");
                return vec![Effect::StopSurvey];
            }
            Vec::new()
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if matches!(key, DeckKey::Help | DeckKey::Soft(4)) {
            self.toggle_help();
            return Vec::new();
        }
        match key {
            DeckKey::Esc | DeckKey::Soft(0) => return self.step_back(true),
            DeckKey::Back => return self.step_back(false),
            _ => {}
        }
        match self.stack.current() {
            View::Preflight => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.no_gps = false;
                    self.preflight.ready = true;
                    self.stack.reset(View::Ready);
                    vec![Effect::EnterDemo]
                }
                DeckKey::Soft(3) if self.preflight.wifi_ready => {
                    self.no_gps = true;
                    self.demo = false;
                    self.fix = GnssFix::default();
                    self.stack.reset(View::Ready);
                    vec![Effect::ContinueNoGps]
                }
                DeckKey::Up => {
                    self.pre_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.pre_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Ready => match key {
                DeckKey::Enter | DeckKey::Soft(1) => {
                    self.running = true;
                    self.stack.push(View::Survey);
                    self.push_log("survey started");
                    vec![Effect::StartSurvey]
                }
                DeckKey::Soft(2) => {
                    if !self.ext_ifaces.is_empty() {
                        self.toggle_mode();
                    } else {
                        self.stack.push(View::Targets);
                    }
                    Vec::new()
                }
                DeckKey::Left | DeckKey::Right => {
                    if !self.ext_ifaces.is_empty() {
                        self.toggle_mode();
                    }
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                DeckKey::Up => {
                    self.ready_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.ready_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Survey => match key {
                DeckKey::Enter => {
                    let recent = self.recent_entries(3);
                    if let Some(s) = recent.get(self.survey_nav.sel) {
                        self.open_detail(s.mac.clone());
                    } else {
                        self.stack.push(View::Targets);
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => {
                    self.stack.push(View::Targets);
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveCsv],
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                DeckKey::Up => {
                    self.survey_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.survey_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Targets => match key {
                DeckKey::Up => {
                    self.targets_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.targets_nav.down();
                    Vec::new()
                }
                DeckKey::PageUp => {
                    self.targets_nav.page_up();
                    Vec::new()
                }
                DeckKey::PageDown => {
                    self.targets_nav.page_down();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(1) => {
                    let list = self.sorted_entries();
                    if let Some(s) = list.get(self.targets_nav.sel) {
                        self.open_detail(s.mac.clone());
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveCsv],
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::TargetDetail => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::SaveCsv],
                DeckKey::Soft(2) => {
                    if let Some(mac) = &self.selected_mac {
                        if let Some(e) = self.entries.get(mac) {
                            let kind = match e.sighting.radio {
                                RadioType::Wifi => Kind::Bssid,
                                RadioType::Ble => Kind::Mac,
                            };
                            let tgt =
                                Target::new(kind, &e.sighting.mac, APP, e.sighting.display_name());
                            self.toast = "Sent to Hub".into();
                            return vec![Effect::PushHub(tgt)];
                        }
                    }
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                DeckKey::Up => {
                    self.detail_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.detail_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Raw => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::SaveCsv],
                DeckKey::Soft(2) => vec![Effect::LaunchZmx],
                DeckKey::Soft(3) => vec![Effect::SaveGpx],
                DeckKey::Up => {
                    self.raw_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.raw_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Help => match key {
                DeckKey::Enter => {
                    self.stack.pop();
                    Vec::new()
                }
                DeckKey::Up => {
                    self.help_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.help_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
        }
    }

    fn chips(&self) -> Vec<Chip> {
        let mut out = Vec::new();
        if self.demo && self.stack.root() != View::Preflight {
            out.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.stack.root() != View::Preflight {
            let (fix_text, fix_tone) = if self.no_gps {
                ("NO-GPS".into(), Tone::Dim)
            } else {
                match self.fix.mode {
                    FixMode::Fix3D => (format!("3D {}s", self.fix.sats_used), Tone::Ok),
                    FixMode::Fix2D => (format!("2D {}s", self.fix.sats_used), Tone::Warn),
                    FixMode::NoFix => ("NO GPS".into(), Tone::Dim),
                }
            };
            out.push(Chip::new(fix_text, fix_tone));
        }
        if self.mode == CaptureMode::ExtMonitor {
            out.push(Chip::new("EXT", Tone::Accent));
        }
        out.push(if self.vault_locked() {
            Chip::new("TMP", Tone::Dim)
        } else {
            Chip::new("VAULT", Tone::Ok)
        });
        out
    }

    fn gps_ready_line(&self) -> String {
        if self.no_gps {
            return "Off (Wi-Fi + BLE only)".into();
        }
        match self.fix.mode {
            FixMode::Fix3D => format!("Ready · 3D Fix ({} sats)", self.fix.sats_used),
            FixMode::Fix2D => format!("Partial · 2D Fix ({} sats)", self.fix.sats_used),
            FixMode::NoFix if self.fix.sats_visible > 0 => {
                format!("Waiting for sky view ({} seen)", self.fix.sats_visible)
            }
            FixMode::NoFix => "Waiting for sky view...".into(),
        }
    }

    pub fn render(&self) -> Screen {
        let chips = self.chips();
        let close = Softkey::close(!self.stack.at_root());
        match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                    Kv::new(
                        "Options",
                        if self.preflight.wifi_ready {
                            "[6] Demo  ·  [7] Wi-Fi/BLE without GPS"
                        } else {
                            "Press [6] Demo to explore survey"
                        },
                    )
                    .tone(Tone::Ok),
                ];
                let no_gps_sk = if self.preflight.wifi_ready {
                    Softkey::new("No-GPS")
                } else {
                    Softkey::none()
                };
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Retry"),
                        Softkey::new("Demo"),
                        no_gps_sk,
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Hardware Check", &self.pre_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Ready => {
                let (hcx_dump, hcx_nmea) = cz_cap::hcxdumptool_bins();
                let hcx_ready = self.demo || (hcx_dump.is_some() && hcx_nmea.is_some());
                let scan_tier = if let Some(iface) = self.ext_iface() {
                    if !hcx_ready {
                        "Passive (apt install hcxdumptool)".into()
                    } else {
                        match self.mode {
                            CaptureMode::ExtMonitor => format!("USB Monitor Active ({iface})"),
                            CaptureMode::Passive => format!("Passive · USB Ready ({iface})"),
                        }
                    }
                } else {
                    "Passive Wi-Fi + BLE".into()
                };
                let items = vec![
                    Kv::new("GPS Fix", self.gps_ready_line()).tone(if self.no_gps {
                        Tone::Dim
                    } else {
                        match self.fix.mode {
                            FixMode::Fix3D => Tone::Ok,
                            FixMode::Fix2D => Tone::Warn,
                            FixMode::NoFix => Tone::Dim,
                        }
                    }),
                    Kv::new("Scan Tier", scan_tier).tone(if self.ext_iface().is_some() {
                        Tone::Accent
                    } else {
                        Tone::Fg
                    }),
                    Kv::new(
                        "Storage",
                        if self.vault_locked() {
                            "Temp RAM (vault locked)"
                        } else {
                            "Unlocked Vault"
                        },
                    )
                    .tone(if self.vault_locked() {
                        Tone::Dim
                    } else {
                        Tone::Ok
                    }),
                    Kv::new("Action", "Press Enter to start survey").tone(Tone::Accent),
                ];
                Screen {
                    title: "Ready".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Start"),
                        Softkey::new(if self.ext_ifaces.is_empty() {
                            "Targets"
                        } else {
                            "Mode"
                        }),
                        Softkey::new("Raw"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Wardrive", &self.ready_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Survey => {
                let recent = self.recent_entries(3);
                let mut nav = self.survey_nav;
                nav.set_len(recent.len());
                let gps_short = if self.no_gps {
                    "No-GPS".into()
                } else {
                    match self.fix.mode {
                        FixMode::Fix3D => format!("GPS 3D ({})", self.fix.sats_used),
                        FixMode::Fix2D => format!("GPS 2D ({})", self.fix.sats_used),
                        FixMode::NoFix => "No GPS yet".into(),
                    }
                };
                let header = if self.watch_count() > 0 {
                    format!(
                        "Wi-Fi: {}   BLE: {}   Alert: {}",
                        self.wifi_count(),
                        self.ble_count(),
                        self.watch_count()
                    )
                } else {
                    format!(
                        "Wi-Fi: {}   BLE: {}   {gps_short}",
                        self.wifi_count(),
                        self.ble_count()
                    )
                };
                let table = Table::windowed(LIST_COLS, &nav, |i| {
                    let s = &recent[i];
                    let badge = if s.watch_hit {
                        "ALERT"
                    } else if s.radio == RadioType::Wifi {
                        "Wi-Fi"
                    } else {
                        "BLE"
                    };
                    let tone = if s.watch_hit {
                        Tone::Warn
                    } else if s.radio == RadioType::Wifi {
                        Tone::Accent
                    } else {
                        Tone::Ok
                    };
                    let sub = format!(
                        "{}  {}  {}",
                        plain_auth(s),
                        signal_bars(s.rssi),
                        signal_word(s.rssi)
                    );
                    Row::new([fit_px(&s.display_name(), 228)])
                        .sub(sub)
                        .badge(badge, tone)
                })
                .header(header)
                .badge(252, 58)
                .empty("Scanning nearby Wi-Fi & Bluetooth...");
                Screen {
                    title: "Survey".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Targets"),
                        Softkey::new("Save"),
                        Softkey::new("Raw"),
                        Softkey::new("Help"),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Targets => {
                let list = self.sorted_entries();
                let mut nav = self.targets_nav;
                nav.set_len(list.len());
                let table = Table::windowed(LIST_COLS, &nav, |i| {
                    let s = &list[i];
                    let badge = if s.watch_hit {
                        "ALERT"
                    } else if s.radio == RadioType::Wifi {
                        "Wi-Fi"
                    } else {
                        "BLE"
                    };
                    let tone = if s.watch_hit {
                        Tone::Warn
                    } else if s.radio == RadioType::Wifi {
                        Tone::Accent
                    } else {
                        Tone::Ok
                    };
                    let sub = format!(
                        "{}  {}  {}",
                        plain_auth(s),
                        signal_bars(s.rssi),
                        signal_word(s.rssi)
                    );
                    Row::new([fit_px(&s.display_name(), 228)])
                        .sub(sub)
                        .badge(badge, tone)
                })
                .header(format!("Discovered ({})", list.len()))
                .badge(252, 58)
                .empty("No networks discovered yet");
                Screen {
                    title: "Targets".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Detail"),
                        Softkey::new("Save"),
                        Softkey::new("Raw"),
                        Softkey::new("Help"),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::TargetDetail => {
                let items = self
                    .selected_mac
                    .as_ref()
                    .and_then(|mac| self.entries.get(mac))
                    .map(|stored| {
                        let s = &stored.sighting;
                        let loc = if s.lat.is_some() && s.lon.is_some() {
                            "GPS tagged"
                        } else if self.no_gps {
                            "No GPS hardware"
                        } else {
                            "No GPS fix yet"
                        };
                        let status = if s.watch_hit {
                            "Watchlist match"
                        } else {
                            "Normal sighting"
                        };
                        vec![
                            Kv::new("Name", fit_px(&s.display_name(), 226)).tone(Tone::Accent),
                            Kv::new(
                                "Type",
                                if s.radio == RadioType::Wifi {
                                    "Wi-Fi network"
                                } else {
                                    "Bluetooth device"
                                },
                            ),
                            Kv::new("Security", plain_security_long(s)),
                            Kv::new(
                                "Signal",
                                format!("{} ({} dBm)", signal_word(s.rssi), s.rssi),
                            )
                            .tone(Tone::Ok),
                            Kv::new("Location", loc),
                            Kv::new("Status", format!("{status} ({}x)", s.hits))
                                .tone(if s.watch_hit { Tone::Warn } else { Tone::Dim }),
                        ]
                    })
                    .unwrap_or_else(|| vec![Kv::new("Status", "Select a network first")]);
                let mut nav = self.detail_nav;
                nav.set_len(items.len());
                Screen {
                    title: "Details".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Save"),
                        Softkey::new("->Hub"),
                        Softkey::new("Raw"),
                        Softkey::new("Help"),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Detail(Detail::windowed("Network Summary", &nav, &items).key_w(64)),
                    ..Default::default()
                }
            }
            View::Raw => {
                let mut items = Vec::new();
                if let Some(s) = self
                    .selected_mac
                    .as_ref()
                    .and_then(|mac| self.entries.get(mac))
                    .map(|e| &e.sighting)
                {
                    items.push(Kv::new("BSSID", &s.mac));
                    items.push(Kv::new("Auth", &s.auth_mode));
                    items.push(Kv::new(
                        "Channel",
                        format!("Ch {} ({} MHz)", s.channel, s.freq_mhz),
                    ));
                }
                let coords = match (self.fix.lat, self.fix.lon) {
                    (Some(la), Some(lo)) => format!("{la:.5}, {lo:.5}"),
                    _ => "no fix".into(),
                };
                items.push(Kv::new("Coords", coords));
                items.push(Kv::new(
                    "HDOP",
                    self.fix
                        .hdop
                        .map(|h| format!("{h:.2}"))
                        .unwrap_or_else(|| "-".into()),
                ));
                items.push(Kv::new(
                    "UART",
                    if self.demo {
                        "demo"
                    } else if self.uart_live {
                        "/dev/ttyS0 live"
                    } else {
                        "absent"
                    },
                ));
                for (i, line) in self.logs.iter().rev().take(8).enumerate() {
                    items.push(Kv::new(format!("Log {i}"), fit_px(line, 232)).tone(Tone::Dim));
                }
                let mut nav = self.raw_nav;
                nav.set_len(items.len());
                Screen {
                    title: "Raw".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Save"),
                        Softkey::new("zmx"),
                        Softkey::new("GPX"),
                        Softkey::new("Help"),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Advanced Survey Log", &nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Log nearby Wi-Fi & BLE with GPS tags"),
                    Kv::new("Hardware", "Built-in Wi-Fi/BLE + optional Cap GPS"),
                    Kv::new("Keys", "D-Pad Move · Enter Open · 4-8 Keys"),
                    Kv::new("Storage", "CSV in Vault/RAM, GPX in Vault"),
                    Kv::new("Tip", "Plug USB Wi-Fi for handshake mode"),
                ];
                Screen {
                    title: "Help".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Help").active(true),
                    ],
                    body: Body::Detail(
                        Detail::windowed("Wardrive Quick Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        }
    }
}

fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_wifi(i: usize, rssi: i32) -> Sighting {
        Sighting {
            mac: format!("00:11:22:33:{:02X}:{:02X}", (i >> 8) & 0xFF, i & 0xFF),
            name: format!("AP-{i}"),
            auth_mode: "[WPA2-PSK-CCMP][ESS]".into(),
            channel: 6,
            freq_mhz: 2437,
            rssi,
            radio: RadioType::Wifi,
            first_seen: "2026-12-21T10:15:00Z".into(),
            last_seen: "2026-12-21T10:15:00Z".into(),
            lat: None,
            lon: None,
            alt_m: None,
            hdop: None,
            hits: 1,
            watch_hit: false,
        }
    }

    #[test]
    fn enforces_lru_bound_and_progressive_views() {
        let mut m = Model::new(
            true,
            PreflightCheck::ok(cz_cap::ExpectedHardware::WifiBle),
            vec!["wlan1".into()],
            None,
            vec![],
        );
        let items: Vec<Sighting> = (0..(MAX_WIFI + 10)).map(|i| mk_wifi(i, -70)).collect();
        m.record_sightings(items);
        assert_eq!(m.wifi_count(), MAX_WIFI);

        assert_eq!(m.view(), View::Ready);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Help");

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::Survey);
        assert!(!m.render().text().contains("VAULT LOCKED"));
        assert!(!m.render().text().contains("HDOP"));

        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Targets);
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::TargetDetail);
        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Raw);
        assert!(m.render().text().contains("HDOP"));
        m.on_key(DeckKey::Help);
        assert_eq!(m.view(), View::Help);
    }
}
