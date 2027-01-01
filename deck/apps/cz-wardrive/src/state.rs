use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use cz_cap::gpsd::{fresh_time, FixMode, GnssFix, MAX_FIX_AGE};
use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::PreflightCheck;
use cz_hub::posture::Posture;
use cz_hub::{Kind, Target};
use cz_kit::geometry::{fit_px, human_bytes};
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

use crate::convert::{self, CaptureFile, ConvertReport};
use crate::gpx::{self, TrackPoint};
use crate::parse::{RadioType, Sighting};
use crate::wigle;

pub const APP: &str = "cz-wardrive";
pub const TITLE: &str = "Wardrive";

pub const MAX_WIFI: usize = 512;
pub const MAX_BLE: usize = 256;
pub const MAX_LOG_LINES: usize = 200;
pub const MAX_TRACK_POINTS: usize = 4096;

const SURVEY_ROWS: usize = cz_kit::geometry::TABLE_ROWS;
const LIST_COLS: &[Col] = &[("Nearby", 6, 236, false)];
const CHANNEL_COLS: &[Col] = &[("Channel", 6, 110, false)];
const CAPTURE_COLS: &[Col] = &[("Capture", 6, 236, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// Shown only without a Wi-Fi adapter.
    Preflight,
    Survey,
    Channels,
    Targets,
    TargetDetail,
    Captures,
    Raw,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    Passive,
    ExtMonitor,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Gps {
    Checking,
    On,
    /// The survey runs without positions.
    Off,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    EnterDemo,
    RetryGps,
    /// Starts the survey again, after a mode change or for a scan now.
    StartSurvey,
    StartRecording,
    StopRecording,
    SyncUtc(i64),
    SaveCsv,
    SaveGpx,
    PushHub(Target),
    PushHubMany(Vec<Target>),
    RefreshCaptures,
    ConvertCapture(std::path::PathBuf),
    LaunchZmx,
}

/// The access points on one frequency. 6 GHz repeats channel numbers of the lower bands, so the
/// frequency is the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub freq_mhz: u16,
    pub number: u16,
    pub aps: usize,
    pub best_dbm: Option<i32>,
    /// Count per kind of security, most common first.
    pub security: Vec<(&'static str, usize)>,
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
    /// Keeps the survey going in the background and writes it to a file.
    pub recording: bool,
    pub demo: bool,
    /// Passive: scans only listen, and a handshake capture is locked.
    pub passive: bool,
    /// The survey only listens. Stealth opens this way, and `Scan` ends it.
    pub listen_only: bool,
    pub bt: crate::bt::Bt,
    pub gps: Gps,
    pub gps_note: String,
    pub preflight: PreflightCheck,
    pub fix: GnssFix,
    fix_at: Option<Instant>,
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
    /// Limits the list to one frequency.
    channel: Option<u16>,
    pub captures: Vec<CaptureFile>,
    pub converting: bool,
    pub convert_status: Option<(String, Tone)>,
    zero_checked_stems: Vec<String>,
    pub pre_nav: ListNav,
    pub channels_nav: ListNav,
    pub survey_nav: ListNav,
    pub targets_nav: ListNav,
    pub captures_nav: ListNav,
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
        pre_nav.set_len(3);
        let mut channels_nav = ListNav::table();
        channels_nav.set_len(13);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(7);
        let root = if preflight.ready || preflight.wifi_ready {
            View::Survey
        } else {
            View::Preflight
        };
        Self {
            stack: ViewStack::new(root),
            mode: CaptureMode::Passive,
            running: false,
            recording: false,
            demo,
            passive: false,
            listen_only: false,
            bt: Default::default(),
            gps: Gps::Checking,
            gps_note: String::new(),
            preflight,
            fix: GnssFix::default(),
            fix_at: None,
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
            channel: None,
            captures: Vec::new(),
            converting: false,
            convert_status: None,
            zero_checked_stems: Vec::new(),
            pre_nav,
            channels_nav,
            survey_nav: ListNav::table(),
            targets_nav: ListNav::table(),
            captures_nav: ListNav::table(),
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

    fn ble_text(&self) -> String {
        let count = self.ble_count();
        match self.bt.note() {
            None => count.to_string(),
            Some(why) if count == 0 => why.into(),
            Some(why) => format!("{count} ({why})"),
        }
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
        let wifi = check.ready || check.wifi_ready;
        self.preflight = check;
        if wifi {
            self.stack.replace_in_place(View::Preflight, View::Survey);
        }
    }

    /// The answer of the GNSS check. The survey goes on either way.
    pub fn set_gps(&mut self, check: &PreflightCheck) {
        if check.ready {
            self.gps = Gps::On;
            self.gps_note.clear();
            self.push_log("GPS stream open");
        } else {
            self.gps = Gps::Off;
            self.gps_note = check.detected.clone();
            self.push_log(format!("no GPS: {}", check.detected));
            self.push_log(check.fix_hint.clone());
            self.clear_fix();
        }
    }

    pub fn set_fix(&mut self, fix: GnssFix) {
        // Satellite reports repeat the last time; only a new one is fresh.
        if self.fix_at.is_none() || fix.epoch_ms != self.fix.epoch_ms {
            self.fix_at = Some(Instant::now());
        }
        self.fix = fix;
    }

    pub fn clear_fix(&mut self) {
        self.fix = GnssFix::default();
        self.fix_at = None;
    }

    fn fix_age(&self) -> Duration {
        match self.fix_at {
            Some(at) if !self.demo => at.elapsed(),
            _ => Duration::ZERO,
        }
    }

    /// The fix, while it tells where the device is now.
    fn position(&self) -> Option<&GnssFix> {
        (self.fix.mode != FixMode::NoFix
            && self.fix.lat.is_some()
            && self.fix.lon.is_some()
            && self.fix_age() <= MAX_FIX_AGE)
            .then_some(&self.fix)
    }

    fn sync_epoch(&self) -> Option<i64> {
        fresh_time(&self.fix, self.fix_age())
    }

    /// The 2.4 GHz channels 1 to 13, and every other channel with an access point.
    pub fn channels(&self) -> Vec<Channel> {
        let mut by_freq: BTreeMap<u16, Channel> = (1..=13)
            .map(|n| {
                let freq_mhz = 2407 + 5 * n;
                let empty = Channel {
                    freq_mhz,
                    number: n,
                    aps: 0,
                    best_dbm: None,
                    security: Vec::new(),
                };
                (freq_mhz, empty)
            })
            .collect();
        for s in self.entries.values().map(|e| &e.sighting) {
            if s.radio != RadioType::Wifi || s.freq_mhz == 0 {
                continue;
            }
            let ch = by_freq.entry(s.freq_mhz).or_insert_with(|| Channel {
                freq_mhz: s.freq_mhz,
                number: s.channel,
                aps: 0,
                best_dbm: None,
                security: Vec::new(),
            });
            ch.aps += 1;
            ch.best_dbm = ch.best_dbm.max(Some(s.rssi));
            let auth = plain_auth(s);
            match ch.security.iter_mut().find(|(name, _)| *name == auth) {
                Some((_, n)) => *n += 1,
                None => ch.security.push((auth, 1)),
            }
        }
        let mut out: Vec<Channel> = by_freq.into_values().collect();
        for ch in &mut out {
            ch.security.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        }
        out
    }

    /// The list on screen: everything, or one channel.
    fn listed(&self) -> Vec<Sighting> {
        let mut list = self.sorted_entries();
        if let Some(freq) = self.channel {
            list.retain(|s| s.radio == RadioType::Wifi && s.freq_mhz == freq);
        }
        list
    }

    fn open_list(&mut self, channel: Option<u16>) {
        self.channel = channel;
        self.targets_nav.set_len(self.listed().len());
        self.targets_nav.select(0);
        self.stack.push(View::Targets);
    }

    /// What the cursors are on: a device of the survey and of the list, and a frequency. A cursor
    /// at the top is on nothing: there it follows the newest or the strongest.
    fn held(&self) -> (Option<String>, Option<String>, Option<u16>) {
        let at = |nav: &ListNav, list: Vec<Sighting>| {
            (nav.sel > 0)
                .then(|| list.into_iter().nth(nav.sel).map(|s| s.mac))
                .flatten()
        };
        (
            at(&self.survey_nav, self.recent_entries(SURVEY_ROWS)),
            at(&self.targets_nav, self.listed()),
            self.channels()
                .get(self.channels_nav.sel)
                .map(|c| c.freq_mhz),
        )
    }

    /// The lists changed: put each cursor back on what it was on.
    fn hold(&mut self, (recent, target, freq): (Option<String>, Option<String>, Option<u16>)) {
        fn put(nav: &mut ListNav, at: Option<usize>, len: usize) {
            match at {
                Some(at) => nav.moved(at, len),
                None => nav.set_len(len),
            }
        }
        let find = |list: &[Sighting], mac: Option<String>| {
            mac.and_then(|mac| list.iter().position(|s| s.mac == mac))
        };
        let list = self.recent_entries(SURVEY_ROWS);
        put(&mut self.survey_nav, find(&list, recent), list.len());
        let list = self.listed();
        put(&mut self.targets_nav, find(&list, target), list.len());
        let list = self.channels();
        let at = list.iter().position(|c| Some(c.freq_mhz) == freq);
        put(&mut self.channels_nav, at, list.len());
    }

    /// An adapter came or went. True when the running capture lost its own.
    pub fn set_ext_ifaces(&mut self, ifaces: Vec<String>) -> bool {
        if ifaces == self.ext_ifaces {
            return false;
        }
        let used = self.ext_ifaces.first().cloned();
        self.toast = match ifaces.iter().find(|i| !self.ext_ifaces.contains(i)) {
            Some(new) => format!("USB Wi-Fi: {new}"),
            None => "USB Wi-Fi removed".into(),
        };
        self.push_log(self.toast.clone());
        self.ext_ifaces = ifaces;
        let lost = self.mode == CaptureMode::ExtMonitor
            && !used.is_some_and(|i| self.ext_ifaces.contains(&i));
        if lost {
            self.mode = CaptureMode::Passive;
        }
        lost
    }

    fn save_csv(&mut self) -> Vec<Effect> {
        if self.entries.is_empty() {
            self.toast = "Nothing to save yet".into();
            return Vec::new();
        }
        vec![Effect::SaveCsv]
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
        let held = self.held();
        let here = self.position().cloned().unwrap_or_default();
        let now_ts = here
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
                } else if here.lat.is_some() && existing.sighting.lat.is_none() {
                    existing.sighting.lat = here.lat;
                    existing.sighting.lon = here.lon;
                    existing.sighting.alt_m = here.alt_m;
                    existing.sighting.hdop = here.hdop;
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
                if s.lat.is_none() && here.lat.is_some() {
                    s.lat = here.lat;
                    s.lon = here.lon;
                    s.alt_m = here.alt_m;
                    s.hdop = here.hdop;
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
        self.hold(held);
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
            if (last.lat - lat).abs() < 1e-7 && (last.lon - lon).abs() < 1e-7 && last.time == time {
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
        self.raw_nav.set_len(7 + extra);
        self.raw_nav.select(0);
        self.stack.push(View::Raw);
    }

    pub fn set_captures(&mut self, mut list: Vec<CaptureFile>) {
        let held = self
            .captures
            .get(self.captures_nav.sel)
            .map(|c| c.file_name.clone());
        for c in &mut list {
            if c.existing_hc22000.is_none() && self.zero_checked_stems.contains(&c.stem) {
                c.checked_zero = true;
            }
        }
        let pos = held.and_then(|name| list.iter().position(|c| c.file_name == name));
        self.captures = list;
        match pos {
            Some(at) => self.captures_nav.moved(at, self.captures.len()),
            None => self.captures_nav.set_len(self.captures.len()),
        }
    }

    fn open_captures(&mut self) -> Vec<Effect> {
        self.convert_status = None;
        if self.stack.current() != View::Captures {
            self.captures_nav.select(0);
            self.stack.push(View::Captures);
        }
        vec![Effect::RefreshCaptures]
    }

    fn start_convert_selected(&mut self) -> Vec<Effect> {
        if self.converting {
            return Vec::new();
        }
        let Some(cap) = self.captures.get(self.captures_nav.sel) else {
            self.toast = "No .pcapng captures".into();
            return Vec::new();
        };
        self.converting = true;
        self.convert_status = Some((format!("Converting {}...", cap.file_name), Tone::Accent));
        vec![Effect::ConvertCapture(cap.path.clone())]
    }

    fn push_selected_capture_to_hub(&mut self) -> Vec<Effect> {
        let Some(cap) = self.captures.get(self.captures_nav.sel) else {
            return Vec::new();
        };
        let Some(ex) = &cap.existing_hc22000 else {
            self.toast = "Convert capture first".into();
            return Vec::new();
        };
        let targets =
            convert::hub_targets_for_hashes(&ex.path, ex.pmkid_count, ex.eapol_count, &ex.targets);
        if targets.is_empty() {
            return Vec::new();
        }
        self.toast = "Sent to Hub".into();
        vec![Effect::PushHubMany(targets)]
    }

    pub fn apply_convert_result(
        &mut self,
        result: Result<ConvertReport, String>,
        list: Vec<CaptureFile>,
    ) -> Vec<Effect> {
        self.converting = false;
        match result {
            Ok(rep) if rep.total_hashes == 0 => {
                if !self.zero_checked_stems.contains(&rep.stem) {
                    self.zero_checked_stems.push(rep.stem.clone());
                }
                self.set_captures(list);
                self.toast = fit_px(&rep.status, 176);
                self.convert_status = Some((rep.status.clone(), Tone::Warn));
                self.push_log(rep.status);
                Vec::new()
            }
            Ok(rep) => {
                self.zero_checked_stems.retain(|s| s != &rep.stem);
                self.set_captures(list);
                let suffix = if rep.storage == "tmpfs" { " [TMP]" } else { "" };
                self.toast = format!(
                    "{} PMKID, {} EAPOL{suffix}",
                    rep.pmkid_count, rep.eapol_count
                );
                self.convert_status = Some((rep.status.clone(), Tone::Ok));
                self.push_log(format!("hcx: {}", rep.status));
                if let Some(p) = &rep.hc22000_path {
                    let targets = convert::hub_targets_for_hashes(
                        p,
                        rep.pmkid_count,
                        rep.eapol_count,
                        &rep.targets,
                    );
                    if !targets.is_empty() {
                        return vec![Effect::PushHubMany(targets)];
                    }
                }
                Vec::new()
            }
            Err(err) => {
                self.set_captures(list);
                self.toast = fit_px(&format!("Convert: {err}"), 176);
                self.convert_status = Some((format!("Error: {err}"), Tone::Bad));
                self.push_log(format!("hcx err: {err}"));
                Vec::new()
            }
        }
    }

    /// Follow `cz-stealth`. True when the running scan has to change.
    pub fn set_posture(&mut self, posture: Posture) -> bool {
        let before = (self.passive, self.listen_only, self.mode);
        self.passive = posture.passive();
        self.listen_only = posture.stealth();
        if self.passive && self.mode == CaptureMode::ExtMonitor {
            self.mode = CaptureMode::Passive;
            self.toast = "Passive: capture stopped".into();
        }
        before != (self.passive, self.listen_only, self.mode)
    }

    /// True, with a notice, when Passive locks a scan that transmits.
    fn locked(&mut self) -> bool {
        if self.passive {
            self.toast = "Locked by Passive".into();
        }
        self.passive
    }

    fn toggle_mode(&mut self) -> Vec<Effect> {
        if self.locked() {
            return Vec::new();
        }
        if self.ext_ifaces.is_empty() {
            self.toast = "No USB Wi-Fi adapter".into();
            return Vec::new();
        }
        self.mode = match self.mode {
            CaptureMode::Passive => CaptureMode::ExtMonitor,
            CaptureMode::ExtMonitor => CaptureMode::Passive,
        };
        self.toast = match self.mode {
            CaptureMode::Passive => "Built-in Wi-Fi + BLE".into(),
            CaptureMode::ExtMonitor => "USB monitor mode".into(),
        };
        vec![Effect::StartSurvey]
    }

    fn sync_utc(&mut self) -> Vec<Effect> {
        match self.sync_epoch() {
            Some(epoch) => vec![Effect::SyncUtc(epoch)],
            None => {
                self.toast = "Need a 3D fix".into();
                Vec::new()
            }
        }
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        if self.stack.pop() || !quit_at_root {
            Vec::new()
        } else {
            vec![Effect::Quit]
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if key == DeckKey::Help {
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
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.gps = Gps::On;
                    self.stack.reset(View::Survey);
                    vec![Effect::EnterDemo]
                }
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Survey => match key {
                DeckKey::Enter => {
                    let recent = self.recent_entries(SURVEY_ROWS);
                    if let Some(s) = recent.get(self.survey_nav.sel) {
                        self.open_detail(s.mac.clone());
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => {
                    self.open_list(None);
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    self.channels_nav.set_len(self.channels().len());
                    self.stack.push(View::Channels);
                    Vec::new()
                }
                DeckKey::Soft(3) => self.sync_utc(),
                DeckKey::Soft(4) if self.recording => {
                    self.recording = false;
                    vec![Effect::StopRecording]
                }
                DeckKey::Soft(4) => {
                    self.recording = true;
                    self.push_log("recording started");
                    vec![Effect::StartRecording]
                }
                k if self.survey_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Channels => match key {
                k if self.channels_nav.key(k) => Vec::new(),
                DeckKey::Enter => {
                    let freq = self
                        .channels()
                        .get(self.channels_nav.sel)
                        .map(|c| c.freq_mhz);
                    if freq.is_some() {
                        self.open_list(freq);
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => self.open_captures(),
                DeckKey::Soft(2) if !self.ext_ifaces.is_empty() => self.toggle_mode(),
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    if self.locked() {
                        return Vec::new();
                    }
                    self.listen_only = false;
                    vec![Effect::StartSurvey]
                }
                _ => Vec::new(),
            },
            View::Targets => match key {
                k if self.targets_nav.key(k) => Vec::new(),
                DeckKey::Enter => {
                    let list = self.listed();
                    if let Some(s) = list.get(self.targets_nav.sel) {
                        self.open_detail(s.mac.clone());
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => self.open_captures(),
                DeckKey::Soft(4) => self.save_csv(),
                DeckKey::Soft(3) => {
                    if let Some(s) = self.listed().get(self.targets_nav.sel) {
                        self.selected_mac = Some(s.mac.clone());
                    }
                    self.open_raw();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Captures => match key {
                k if self.captures_nav.key(k) => Vec::new(),
                DeckKey::Soft(1) if !self.converting => vec![Effect::RefreshCaptures],
                DeckKey::Soft(2) if !self.converting => self.push_selected_capture_to_hub(),
                DeckKey::Soft(3) => {
                    self.open_raw();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(4) => self.start_convert_selected(),
                _ => Vec::new(),
            },
            View::TargetDetail => match key {
                DeckKey::Soft(4) => self.save_csv(),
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
                k if self.detail_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Raw => match key {
                DeckKey::Soft(4) => self.save_csv(),
                DeckKey::Soft(1) if self.gps == Gps::Off => vec![Effect::RetryGps],
                DeckKey::Soft(2) if self.gps == Gps::On => vec![Effect::LaunchZmx],
                DeckKey::Soft(3) => vec![Effect::SaveGpx],
                k if self.raw_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Help => match key {
                DeckKey::Enter => {
                    self.stack.pop();
                    Vec::new()
                }
                k if self.help_nav.key(k) => Vec::new(),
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
            let (text, tone) = match (self.gps, self.fix.mode) {
                (Gps::Checking, _) => ("GPS..".into(), Tone::Dim),
                (Gps::Off, _) => ("NO GPS".into(), Tone::Dim),
                (Gps::On, FixMode::Fix3D) => (format!("3D {}s", self.fix.sats_used), Tone::Ok),
                (Gps::On, FixMode::Fix2D) => (format!("2D {}s", self.fix.sats_used), Tone::Warn),
                (Gps::On, FixMode::NoFix) => ("NO FIX".into(), Tone::Dim),
            };
            out.push(Chip::new(text, tone));
        }
        if self.mode == CaptureMode::ExtMonitor {
            out.push(Chip::new("EXT", Tone::Accent));
        }
        if self.recording {
            out.push(Chip::new("REC", Tone::Bad));
        } else {
            out.push(match self.loot.as_ref().map(|l| l.mode) {
                Some(StorageMode::Vault) => Chip::new(StorageMode::Vault.label(), Tone::Ok),
                Some(mode) => Chip::new(mode.label(), Tone::Dim),
                None => Chip::new("NO SAVE", Tone::Warn),
            });
        }
        out
    }

    pub fn render(&self) -> Screen {
        let chips = self.chips();
        let close = Softkey::close(!self.stack.at_root());
        let save = Softkey::new("Save").enabled(!self.entries.is_empty());
        let screen = match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                ];
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("Demo"),
                        Softkey::none(),
                        Softkey::new("Retry"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Hardware Check", &self.pre_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Survey => {
                let recent = self.recent_entries(SURVEY_ROWS);
                let mut nav = self.survey_nav;
                nav.set_len(recent.len());
                let mut header = format!("Wi-Fi: {}   BLE: {}", self.wifi_count(), self.ble_text());
                if self.watch_count() > 0 {
                    header.push_str(&format!("   Alert: {}", self.watch_count()));
                }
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
                        Softkey::new("List"),
                        Softkey::new("Chan"),
                        Softkey::new("Sync").enabled(self.sync_epoch().is_some()),
                        Softkey::new(if self.recording { "Stop" } else { "Record" })
                            .active(self.recording),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Channels => {
                let channels = self.channels();
                let mut nav = self.channels_nav;
                nav.set_len(channels.len());
                let most = channels.iter().map(|c| c.aps).max().unwrap_or(0).max(1);
                let in_band = |lo: u16, hi: u16| -> usize {
                    channels
                        .iter()
                        .filter(|c| (lo..hi).contains(&c.freq_mhz))
                        .map(|c| c.aps)
                        .sum()
                };
                let header = format!(
                    "2.4 GHz: {}   5 GHz: {}",
                    in_band(2400, 2500),
                    in_band(5000, 5950)
                );
                let table = Table::windowed(CHANNEL_COLS, &nav, |i| {
                    let c = &channels[i];
                    let band = match c.freq_mhz {
                        0..=2999 => "2.4G",
                        3000..=5949 => "5G",
                        _ => "6G",
                    };
                    let mut sub = match c.best_dbm {
                        Some(dbm) => format!("Best {dbm} dBm"),
                        None => "Free".into(),
                    };
                    for (name, n) in &c.security {
                        sub.push_str(&format!("  {name} {n}"));
                    }
                    let tone = if c.aps == 0 { Tone::Dim } else { Tone::Accent };
                    Row::new([format!("{band} Ch {}", c.number)])
                        .sub(sub)
                        .badge(format!("{} AP", c.aps), tone)
                        .bars(c.aps as f32 / most as f32, 0.0)
                })
                .header(header)
                .bar(130, 114)
                .badge(252, 58);
                Screen {
                    title: "Channels".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Convert"),
                        if self.ext_ifaces.is_empty() {
                            Softkey::none()
                        } else {
                            Softkey::probe("Mode", self.passive)
                                .active(self.mode == CaptureMode::ExtMonitor)
                        },
                        Softkey::new("Raw"),
                        Softkey::probe("Scan", self.passive),
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Targets => {
                let list = self.listed();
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
                .header(match self.channel {
                    Some(freq) => format!(
                        "Channel {} ({})",
                        crate::parse::freq_to_channel(freq),
                        list.len()
                    ),
                    None => format!("Discovered ({})", list.len()),
                })
                .badge(252, 58)
                .empty("No networks discovered yet");
                Screen {
                    title: "Targets".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Convert"),
                        Softkey::none(),
                        Softkey::new("Raw"),
                        save,
                    ],
                    busy: self.running,
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Captures => {
                let mut nav = self.captures_nav;
                nav.set_len(self.captures.len());
                let (header, header_tone) = match &self.convert_status {
                    Some((msg, tone)) => (fit_px(msg, 300), Some(*tone)),
                    None => (
                        format!("Saved .pcapng ({})   Enter/8 Convert", self.captures.len()),
                        None,
                    ),
                };
                let mut table = Table::windowed(CAPTURE_COLS, &nav, |i| {
                    let cap = &self.captures[i];
                    let (badge, tone, sub) = if let Some(ex) = &cap.existing_hc22000 {
                        let qr = if ex.qr_ferry_ready() { " [QR]" } else { "" };
                        (
                            "HC22K",
                            Tone::Ok,
                            format!(
                                "{} PMKID, {} EAPOL  {}{qr}",
                                ex.pmkid_count,
                                ex.eapol_count,
                                human_bytes(ex.size_bytes)
                            ),
                        )
                    } else if cap.checked_zero {
                        (
                            "0 HS",
                            Tone::Warn,
                            format!("0 handshakes  {}", human_bytes(cap.size_bytes)),
                        )
                    } else {
                        (
                            "PCAP",
                            Tone::Accent,
                            format!("{}  Ready to convert", human_bytes(cap.size_bytes)),
                        )
                    };
                    Row::new([fit_px(&cap.file_name, 228)])
                        .sub(fit_px(&sub, 240))
                        .badge(badge, tone)
                })
                .header(header)
                .badge(252, 58)
                .empty("No .pcapng captures in storage yet");
                if let Some(t) = header_tone {
                    table = table.header_tone(t);
                }
                let can_hub = !self.converting
                    && self
                        .captures
                        .get(nav.sel)
                        .and_then(|c| c.existing_hc22000.as_ref())
                        .is_some();
                Screen {
                    title: "Captures".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Refresh").enabled(!self.converting),
                        Softkey::new("ToHub").enabled(can_hub),
                        Softkey::new("Raw"),
                        Softkey::new("Convert")
                            .enabled(!self.captures.is_empty() && !self.converting),
                    ],
                    busy: self.converting || self.running,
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
                        } else if self.gps == Gps::Off {
                            "No GPS"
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
                        Softkey::none(),
                        Softkey::new("ToHub"),
                        Softkey::new("Raw"),
                        save,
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
                let coords = match (self.position(), self.gps) {
                    (
                        Some(GnssFix {
                            lat: Some(la),
                            lon: Some(lo),
                            ..
                        }),
                        _,
                    ) => {
                        format!("{la:.5}, {lo:.5}")
                    }
                    (_, Gps::Off) => self.gps_note.clone(),
                    _ => "no fix".into(),
                };
                items.push(Kv::new(
                    "Scan",
                    match (self.passive, self.listen_only) {
                        (true, _) => "Only listens (Passive)",
                        (false, true) => "Only listens (Stealth)",
                        (false, false) => "Active",
                    },
                ));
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
                        if self.gps == Gps::Off {
                            Softkey::new("GPS")
                        } else {
                            Softkey::none()
                        },
                        Softkey::new("zmx").enabled(self.gps == Gps::On),
                        Softkey::new("GPX"),
                        save,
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
                    Kv::new("Record", "Goes on in the background, saves on Stop"),
                    Kv::new("Sync", "Sets the UTC clock from a 3D fix"),
                    Kv::new("Storage", "Session or captures, RAM if vault locked"),
                    Kv::new("Convert", "Extracts .hc22000 hashes from .pcapng"),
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
                        Softkey::none(),
                    ],
                    body: Body::Detail(
                        Detail::windowed("Wardrive Quick Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        };
        screen.keep_awake(self.running)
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

        assert_eq!(m.view(), View::Survey);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Record");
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

    fn passive_model() -> Model {
        let check = PreflightCheck {
            wifi_ready: true,
            detected: "No GPS Cap detected".into(),
            ..PreflightCheck::default()
        };
        let mut m = Model::new(false, check.clone(), vec![], None, vec![]);
        m.set_gps(&check);
        m
    }

    fn fix_3d() -> GnssFix {
        let mut fix = GnssFix::default();
        for line in crate::MOCK_GPSD.lines() {
            cz_cap::gpsd::parse_gpsd_line(line, &mut fix);
        }
        fix
    }

    #[test]
    fn a_running_survey_keeps_the_panel_lit() {
        let mut m = passive_model();
        assert!(!m.render().keep_awake);
        m.running = true;
        assert!(m.render().keep_awake);
        m.on_key(DeckKey::Soft(1));
        assert!(m.render().keep_awake, "in every view");
        m.running = false;
        assert!(!m.render().keep_awake);
    }

    #[test]
    fn channels_count_access_points_per_frequency() {
        let mut m = passive_model();
        let mut five = mk_wifi(3, -40);
        (five.channel, five.freq_mhz) = (1, 5955);
        let mut open = mk_wifi(4, -60);
        open.auth_mode = "[ESS]".into();
        m.record_sightings(vec![mk_wifi(1, -70), mk_wifi(2, -50), five, open]);

        let ch = m.channels();
        assert_eq!(ch.len(), 14);
        assert_eq!((ch[5].number, ch[5].aps, ch[5].best_dbm), (6, 3, Some(-50)));
        assert_eq!(ch[5].security, vec![("WPA2", 2), ("Open", 1)]);
        // Channel 1 of the 6 GHz band is not channel 1 of the 2.4 GHz band.
        assert_eq!((ch[0].aps, ch[13].aps), (0, 1));

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Channels);
        for _ in 0..5 {
            m.on_key(DeckKey::Down);
        }
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::Targets);
        assert!(m.render().text().contains("Channel 6 (3)"));
    }

    #[test]
    fn the_survey_says_why_bluetooth_finds_nothing() {
        use crate::bt::Bt;
        let mut m = Model::new(
            false,
            PreflightCheck::ok(cz_cap::ExpectedHardware::WifiBle),
            Vec::new(),
            None,
            Vec::new(),
        );
        assert_eq!(m.ble_text(), "0");
        m.bt = Bt::Off;
        assert_eq!(m.ble_text(), "off");
        let json = cz_runner::fixture::read_fixture(crate::bt::FIXTURE).unwrap();
        m.record_sightings(crate::bt::parse_objects(&json).1);
        m.bt = Bt::Locked;
        assert_eq!(m.ble_text(), "4 (locked)");
        m.bt = Bt::On;
        assert_eq!(m.ble_text(), "4");
    }

    #[test]
    fn stealth_only_listens_until_you_scan_and_passive_locks_it() {
        let mut m = passive_model();
        m.ext_ifaces = vec!["wlan1".into()];
        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Channels);

        assert!(m.set_posture(Posture::Stealth));
        assert!(m.listen_only && m.render().softkeys[4].usable());
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartSurvey]);
        assert!(!m.listen_only, "you asked for this scan");
        assert!(m.render().softkeys[2].usable());
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::StartSurvey]);
        assert_eq!(m.mode, CaptureMode::ExtMonitor);

        assert!(m.set_posture(Posture::Passive));
        assert_eq!(
            m.mode,
            CaptureMode::Passive,
            "the capture transmits, so it ends"
        );
        let sk = m.render().softkeys;
        assert!(sk[2].locked && sk[4].locked);
        for key in [DeckKey::Soft(2), DeckKey::Soft(4)] {
            assert!(m.on_key(key).is_empty());
            assert_eq!(m.toast, "Locked by Passive");
        }
        assert_eq!(m.mode, CaptureMode::Passive);
        assert!(!m.set_posture(Posture::Passive), "nothing new");

        assert!(m.set_posture(Posture::Off));
        assert!(!m.listen_only && m.render().softkeys[4].usable());
    }

    #[test]
    fn survey_runs_without_gps_and_takes_a_fix_later() {
        let mut m = passive_model();
        assert_eq!(m.view(), View::Survey);
        assert!(m.on_key(DeckKey::Soft(3)).is_empty());
        m.record_sightings(vec![mk_wifi(1, -70)]);
        assert_eq!(m.all_entries()[0].lat, None);

        m.set_gps(&PreflightCheck::ok(cz_cap::ExpectedHardware::WardriveGnss));
        m.set_fix(fix_3d());
        m.record_sightings(vec![mk_wifi(1, -70)]);
        assert!(m.all_entries()[0].lat.is_some());
        assert!(m.render().softkeys[3].usable());
        assert!(matches!(
            m.on_key(DeckKey::Soft(3))[..],
            [Effect::SyncUtc(1_797_848_100)]
        ));

        // The stream stopped a minute ago: no position for new entries, and no time.
        m.fix_at = Instant::now().checked_sub(Duration::from_secs(60));
        m.record_sightings(vec![mk_wifi(2, -70)]);
        assert!(m.all_entries().iter().any(|s| s.lat.is_none()));
        assert!(m.on_key(DeckKey::Soft(3)).is_empty());
    }

    #[test]
    fn a_new_scan_leaves_the_cursors_on_their_items() {
        let mut m = passive_model();
        m.record_sightings((0..12).map(|i| mk_wifi(i, -60 - i as i32)).collect());
        m.on_key(DeckKey::Soft(1));
        for _ in 0..6 {
            m.on_key(DeckKey::Down);
        }
        let held = mk_wifi(6, 0).mac;
        let line = m.targets_nav.sel_in_window();

        // The order turns around, and a new one comes first.
        let mut next: Vec<_> = (0..12).map(|i| mk_wifi(i, -90 + i as i32)).collect();
        next.push(mk_wifi(50, -30));
        m.record_sightings(next);
        assert_eq!(m.listed()[m.targets_nav.sel].mac, held);
        assert_eq!(m.targets_nav.sel_in_window(), line);

        // Raw shows the device under the cursor, not the last one that was open.
        m.on_key(DeckKey::Soft(3));
        assert!(m.render().text().contains(&held));
        assert!(
            m.on_key(DeckKey::Enter).is_empty(),
            "Enter saves nothing by accident"
        );
        m.on_key(DeckKey::Back);
        m.on_key(DeckKey::Home);
        m.record_sightings(vec![mk_wifi(51, -20)]);
        assert_eq!(m.targets_nav.sel, 0, "at the top it follows the strongest");

        // A channel that appears above the cursor moves it down with its frequency.
        m.on_key(DeckKey::Back);
        m.on_key(DeckKey::Soft(2));
        let five = |i, freq_mhz| Sighting {
            freq_mhz,
            ..mk_wifi(i, -50)
        };
        m.record_sightings(vec![five(60, 5500)]);
        m.on_key(DeckKey::End);
        m.record_sightings(vec![five(61, 5180)]);
        assert_eq!(m.channels()[m.channels_nav.sel].freq_mhz, 5500);
    }

    #[test]
    fn the_survey_fills_its_four_rows_and_saves_only_what_it_found() {
        let mut m = passive_model();
        m.on_key(DeckKey::Soft(1));
        assert!(!m.render().softkeys[4].usable());
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.toast, "Nothing to save yet");
        m.on_key(DeckKey::Back);

        m.record_sightings((0..6).map(|i| mk_wifi(i, -60)).collect());
        let Body::Table(t) = m.render().body else {
            panic!("a table")
        };
        assert_eq!((t.rows.len(), m.survey_nav.len), (4, 4));
        for _ in 0..3 {
            m.on_key(DeckKey::Down);
        }
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::TargetDetail);
        assert!(m.on_key(DeckKey::Enter).is_empty());
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::SaveCsv]);
    }

    #[test]
    fn a_usb_adapter_can_come_and_go() {
        let mut m = passive_model();
        assert!(!m.set_ext_ifaces(vec!["wlan1".into()]));
        assert_eq!(m.toast, "USB Wi-Fi: wlan1");
        m.toast.clear();
        assert!(!m.set_ext_ifaces(vec!["wlan1".into()]) && m.toast.is_empty());

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::StartSurvey]);
        assert!(!m.set_ext_ifaces(vec!["wlan1".into(), "wlan2".into()]));
        assert_eq!(m.mode, CaptureMode::ExtMonitor);
        assert!(
            m.set_ext_ifaces(vec!["wlan2".into()]),
            "its own adapter is gone"
        );
        assert_eq!(
            (m.mode, m.toast.as_str()),
            (CaptureMode::Passive, "USB Wi-Fi removed")
        );
    }

    #[test]
    fn captures_view_drives_on_demand_convert_and_hub_handoff() {
        let mut m = passive_model();
        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Channels);
        assert_eq!(m.on_key(DeckKey::Soft(1)), vec![Effect::RefreshCaptures]);
        assert_eq!(m.view(), View::Captures);

        let pcap1 = std::path::PathBuf::from("/tmp/hs_20261221-101500.pcapng");
        let pcap2 = std::path::PathBuf::from("/tmp/hs_20261221-101400.pcapng");
        m.set_captures(vec![
            CaptureFile {
                file_name: "hs_20261221-101500.pcapng".into(),
                stem: "hs_20261221-101500".into(),
                path: pcap1.clone(),
                size_bytes: 2048,
                modified_secs: 20,
                existing_hc22000: None,
                checked_zero: false,
            },
            CaptureFile {
                file_name: "hs_20261221-101400.pcapng".into(),
                stem: "hs_20261221-101400".into(),
                path: pcap2.clone(),
                size_bytes: 512,
                modified_secs: 10,
                existing_hc22000: None,
                checked_zero: false,
            },
        ]);
        assert_eq!(
            m.on_key(DeckKey::Soft(4)),
            vec![Effect::ConvertCapture(pcap1.clone())]
        );
        assert!(m.converting);

        let hc_path = std::path::PathBuf::from("/tmp/hs_20261221-101500.hc22000");
        let updated = vec![
            CaptureFile {
                file_name: "hs_20261221-101500.pcapng".into(),
                stem: "hs_20261221-101500".into(),
                path: pcap1,
                size_bytes: 2048,
                modified_secs: 20,
                existing_hc22000: Some(convert::ExistingHashes {
                    path: hc_path.clone(),
                    size_bytes: 296,
                    pmkid_count: 1,
                    eapol_count: 1,
                    targets: vec![("AA:BB:CC:11:22:33".into(), "KaliDeckLab".into())],
                }),
                checked_zero: false,
            },
            CaptureFile {
                file_name: "hs_20261221-101400.pcapng".into(),
                stem: "hs_20261221-101400".into(),
                path: pcap2.clone(),
                size_bytes: 512,
                modified_secs: 10,
                existing_hc22000: None,
                checked_zero: false,
            },
        ];
        let eff = m.apply_convert_result(
            Ok(ConvertReport {
                ok: true,
                input_name: "hs_20261221-101500.pcapng".into(),
                stem: "hs_20261221-101500".into(),
                storage: "tmpfs".into(),
                pmkid_count: 1,
                eapol_count: 1,
                total_hashes: 2,
                hc22000_path: Some(hc_path),
                hc22000_bytes: 296,
                qr_ferry_ready: true,
                gpx_path: None,
                gpx_points: 0,
                wigle_path: None,
                wigle_aps: 0,
                targets: vec![("AA:BB:CC:11:22:33".into(), "KaliDeckLab".into())],
                status: "1 PMKID, 1 EAPOL -> hs_20261221-101500.hc22000".into(),
            }),
            updated.clone(),
        );
        assert!(!m.converting);
        assert_eq!(m.toast, "1 PMKID, 1 EAPOL [TMP]");
        assert!(matches!(&eff[..], [Effect::PushHubMany(ts)] if ts.len() == 2));
        assert!(m.render().text().contains("[QR]"));

        let hub_eff = m.on_key(DeckKey::Soft(2));
        assert!(matches!(&hub_eff[..], [Effect::PushHubMany(ts)] if ts.len() == 2));

        m.on_key(DeckKey::Down);
        assert_eq!(
            m.on_key(DeckKey::Enter),
            vec![Effect::ConvertCapture(pcap2)]
        );
        let eff0 = m.apply_convert_result(
            Ok(ConvertReport {
                ok: true,
                input_name: "hs_20261221-101400.pcapng".into(),
                stem: "hs_20261221-101400".into(),
                storage: "tmpfs".into(),
                pmkid_count: 0,
                eapol_count: 0,
                total_hashes: 0,
                hc22000_path: None,
                hc22000_bytes: 0,
                qr_ferry_ready: false,
                gpx_path: None,
                gpx_points: 0,
                wigle_path: None,
                wigle_aps: 0,
                targets: Vec::new(),
                status: "0 handshakes in hs_20261221-101400.pcapng".into(),
            }),
            updated,
        );
        assert!(eff0.is_empty());
        assert!(m.captures[1].checked_zero);
        assert!(m.render().text().contains("0 HS"));
    }
}
