use std::time::{Duration, Instant};

use cz_cap::gpsd::{
    format_drift, format_utc_hms, format_utc_rfc3339, fresh_time, system_epoch_ms, FixMode,
    GnssFix, MAX_FIX_AGE, MAX_TIMESYNC_HDOP,
};
use cz_cap::PreflightCheck;
use cz_kit::geometry::{fit_px, wrap_px};
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

pub const APP: &str = "cz-timesync";
pub const TITLE: &str = "GNSS & Time";

/// How many characters of a line of the receiver are kept, more than two lines of the panel show.
pub const SAMPLE_CHARS: usize = 160;
/// A line of the panel, next to its key.
const SAMPLE_PX: u32 = 230;

const SKY_COLS: &[Col] = &[("Constellation", 6, 178, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    Clock,
    Signals,
    Advanced,
    Help,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    EnterDemo,
    StartPoll,
    SyncClock(i64),
}

#[derive(Clone, Debug)]
pub struct ClockViewData {
    pub fix_headline: String,
    pub fix_tone: i32,
    pub gps_clock: String,
    pub sys_clock: String,
    pub drift_text: String,
    pub drift_tone: i32,
    pub position: String,
    pub altitude: String,
    pub sats: String,
    pub hdop: String,
    pub note: String,
}

pub struct Model {
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub stealth: bool,
    pub preflight: PreflightCheck,
    pub fix: GnssFix,
    pub fix_at: Option<Instant>,
    pub sys_epoch_ms: i64,
    pub last_sync_msg: String,
    pub synced_ok: bool,
    /// The clock is being set. One time at a time.
    pub syncing: bool,
    pub last_sample: String,
    pub toast: String,
    pub pre_nav: ListNav,
    pub sky_nav: ListNav,
    pub adv_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(demo: bool, stealth: bool, preflight: PreflightCheck) -> Self {
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(3);
        let mut sky_nav = ListNav::table();
        sky_nav.set_len(4);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(5);
        let root = if preflight.ready {
            View::Clock
        } else {
            View::Preflight
        };
        Self {
            stack: ViewStack::new(root),
            demo,
            stealth,
            preflight,
            fix: GnssFix::default(),
            fix_at: None,
            sys_epoch_ms: system_epoch_ms(),
            last_sync_msg: String::new(),
            synced_ok: false,
            syncing: false,
            last_sample: String::new(),
            toast: String::new(),
            pre_nav,
            sky_nav,
            adv_nav,
            help_nav,
        }
    }

    pub fn view(&self) -> View {
        self.stack.current()
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack.replace_in_place(View::Preflight, View::Clock);
        } else if !self.preflight.ready && !self.demo && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    pub fn apply_fix(&mut self, fix: GnssFix, sample: Option<String>) {
        // Satellite reports repeat the last time; only a new one is fresh.
        if self.fix_at.is_none() || fix.epoch_ms != self.fix.epoch_ms {
            self.fix_at = Some(Instant::now());
        }
        self.fix = fix;
        if !self.demo {
            self.sys_epoch_ms = system_epoch_ms();
        }
        if let Some(s) = sample {
            self.last_sample = s;
        }
    }

    /// The stream stopped: what it said last is no longer the position or the time.
    pub fn clear_fix(&mut self) {
        self.fix = GnssFix::default();
        self.fix_at = None;
    }

    /// Back to the real receiver. Nothing of the demo stays on the screen.
    pub fn leave_demo(&mut self) {
        self.demo = false;
        self.clear_fix();
        self.sys_epoch_ms = system_epoch_ms();
        self.synced_ok = false;
        self.last_sync_msg.clear();
        self.last_sample.clear();
    }

    /// The demo fix never gets old.
    fn fix_age(&self) -> Duration {
        match self.fix_at {
            Some(at) if !self.demo => at.elapsed(),
            _ => Duration::ZERO,
        }
    }

    fn sync_epoch(&self) -> Option<i64> {
        fresh_time(&self.fix, self.fix_age())
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn try_sync(&mut self) -> Vec<Effect> {
        if self.syncing {
            return Vec::new();
        }
        if self.demo {
            if let Some(gps_ms) = self.fix.epoch_ms {
                self.sys_epoch_ms = gps_ms;
                self.synced_ok = true;
                self.toast = "Demo clock synced".into();
                self.last_sync_msg = "Clock matched (demo)".into();
            }
            return Vec::new();
        }
        if let Some(epoch) = self.sync_epoch() {
            self.syncing = true;
            vec![Effect::SyncClock(epoch)]
        } else {
            self.toast = "Need a 3D fix".into();
            Vec::new()
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if key == DeckKey::Help {
            self.toggle_help();
            return Vec::new();
        }
        match key {
            DeckKey::Esc | DeckKey::Soft(0) => {
                if self.stack.pop() {
                    return Vec::new();
                }
                return vec![Effect::Quit];
            }
            DeckKey::Back => {
                self.stack.pop();
                return Vec::new();
            }
            _ => {}
        }
        match self.stack.current() {
            View::Preflight => match key {
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Clock);
                    vec![Effect::EnterDemo]
                }
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Clock => match key {
                DeckKey::Enter | DeckKey::Soft(4) => self.try_sync(),
                DeckKey::Left | DeckKey::Right | DeckKey::Soft(2) => {
                    self.stack.replace_top(View::Signals);
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Signals => match key {
                DeckKey::Enter | DeckKey::Soft(4) => self.try_sync(),
                DeckKey::Left | DeckKey::Right | DeckKey::Soft(2) => {
                    self.stack.replace_top(View::Clock);
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                k if self.sky_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::StartPoll],
                k if self.adv_nav.key(k) => Vec::new(),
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

    /// The fix, and why the clock cannot be set from it.
    fn headline(&self) -> (String, Tone) {
        let kind = match self.fix.mode {
            FixMode::Fix3D => "3D Fix",
            FixMode::Fix2D => "2D Fix",
            FixMode::NoFix => return ("Searching Sky".into(), Tone::Warn),
        };
        let why = if self.fix_age() > MAX_FIX_AGE {
            "stale"
        } else if self.fix.hdop.is_some_and(|h| h > MAX_TIMESYNC_HDOP) {
            "high HDOP"
        } else if self.fix.mode == FixMode::Fix2D {
            return (kind.into(), Tone::Warn);
        } else if self.sync_epoch().is_none() {
            "no time"
        } else {
            return (kind.into(), Tone::Ok);
        };
        (format!("{kind} ({why})"), Tone::Warn)
    }

    pub fn clock_view(&self) -> ClockViewData {
        let fix = &self.fix;
        let (fix_headline, tone) = self.headline();
        let has_fix = fix.mode != FixMode::NoFix;
        let position = match (fix.lat, fix.lon) {
            (Some(lat), Some(lon)) if has_fix => format!("{lat:.5}, {lon:.5}"),
            _ => "-".into(),
        };
        let altitude = match fix.alt_m {
            Some(alt) if has_fix => format!("{alt:.0} m"),
            _ => "-".into(),
        };
        let gps_ms = fix
            .epoch_ms
            .map(|ms| ms + self.fix_age().as_millis() as i64);
        let (drift_text, drift_tone) = match gps_ms {
            Some(gps_ms) => {
                let (msg, in_sync) = format_drift(gps_ms, self.sys_epoch_ms);
                (msg, if in_sync { Tone::Ok } else { Tone::Warn })
            }
            None => ("-".into(), Tone::Dim),
        };
        ClockViewData {
            fix_headline,
            fix_tone: tone as i32,
            gps_clock: gps_ms
                .map(|ms| format_utc_hms(ms.div_euclid(1000)))
                .unwrap_or_else(|| "-".into()),
            sys_clock: format_utc_hms(self.sys_epoch_ms.div_euclid(1000)),
            drift_text,
            drift_tone: drift_tone as i32,
            position,
            altitude,
            sats: format!("{} of {}", fix.sats_used, fix.sats_visible),
            hdop: fix
                .hdop
                .map(|h| format!("{h:.1}"))
                .unwrap_or_else(|| "-".into()),
            note: self.last_sync_msg.clone(),
        }
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.stealth {
            chips.push(Chip::new("OFFLINE", Tone::Accent));
        }

        let close = Softkey::close(!self.stack.at_root());
        let sync = Softkey::new("Sync").enabled(self.sync_epoch().is_some() && !self.syncing);

        let mut screen = match self.stack.current() {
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
            View::Clock => Screen {
                title: "Fix & Time".into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::none(),
                    Softkey::new("Sky"),
                    Softkey::new("Adv"),
                    sync,
                ],
                toast: self.toast.clone(),
                body: Body::Detail(Detail::windowed("Clock", &self.adv_nav, &[])),
                ..Default::default()
            },
            View::Signals => {
                let c = &self.fix.constellations;
                let data = [
                    ("GPS", c.gps),
                    ("BeiDou", c.beidou),
                    ("Galileo", c.galileo),
                    ("GLONASS", c.glonass),
                ];
                let header = format!(
                    "{} used of {} in view",
                    self.fix.sats_used, self.fix.sats_visible
                );
                let table = Table::windowed(SKY_COLS, &self.sky_nav, |i| {
                    let (name, st) = data[i];
                    let pct = (st.avg_snr as f32 / 45.0).clamp(0.0, 1.0);
                    let sub = format!("{} used / {} seen · {} dB", st.used, st.visible, st.avg_snr);
                    Row::new([name.to_string()]).sub(sub).bars(pct, pct)
                })
                .header(header)
                .bar(210, 96);
                Screen {
                    title: "Sky".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("Fix"),
                        Softkey::new("Adv"),
                        sync,
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Advanced => {
                let first = wrap_px(&self.last_sample, SAMPLE_PX)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "-".into());
                let rest = self.last_sample.strip_prefix(&first).unwrap_or_default();
                let items = vec![
                    Kv::new(
                        "HDOP",
                        self.fix
                            .hdop
                            .map(|h| format!("{h:.2}"))
                            .unwrap_or_else(|| "-".into()),
                    ),
                    Kv::new(
                        "Epoch",
                        self.fix
                            .epoch_secs
                            .map(|e| format!("{e} ({})", format_utc_rfc3339(e)))
                            .unwrap_or_else(|| "-".into()),
                    ),
                    Kv::new("Serial", "/dev/ttyS0 @ 115200 8N1"),
                    Kv::new("Service", "gpsd (127.0.0.1:2947)"),
                    Kv::new("Raw Line", first),
                    Kv::new("", fit_px(rest.trim_start(), SAMPLE_PX)),
                ];
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Restart"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("GNSS Diagnostics", &self.adv_nav, &items).key_w(64),
                    ),
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Position, sky and UTC time from GNSS"),
                    Kv::new("Hardware", "Cap LoRa-1262 (built-in GNSS module)"),
                    Kv::new("Setup", "Enable 14P Cap UART & reboot if needed"),
                    Kv::new("Keys", "Left/Right switches Fix and Sky"),
                    Kv::new("Tip", "Best lock outdoors or near a window"),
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
                        Detail::windowed("GNSS & Time Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        };
        screen.busy = self.syncing;
        screen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::ExpectedHardware;

    #[test]
    fn shows_position_and_syncs_demo_drift() {
        let mut m = Model::new(true, true, PreflightCheck::ok(ExpectedHardware::GnssUart));
        let mut fix = crate::mock_fix();
        fix.epoch_ms = Some(1_797_848_100_000);
        fix.epoch_secs = Some(1_797_848_100);
        m.sys_epoch_ms = 1_797_848_095_800;
        m.apply_fix(fix, None);

        let cv = m.clock_view();
        assert!(cv.drift_text.contains("4.2s behind"), "{}", cv.drift_text);
        assert_eq!(cv.position, "37.77490, -122.41940");
        assert_eq!((cv.altitude.as_str(), cv.hdop.as_str()), ("18 m", "0.9"));
        assert_eq!(cv.sats, "9 of 14");
        let sk = m.render().softkeys;
        assert_eq!(sk[0].label, "Close");
        assert_eq!(sk[4].label, "Sync");
        assert!(sk[4].usable());

        m.on_key(DeckKey::Enter);
        assert!(m.synced_ok);
        assert!(m.clock_view().drift_text.contains("In Sync"));
        m.on_key(DeckKey::Right);
        assert_eq!(m.view(), View::Signals);
        assert_eq!(m.render().softkeys[0].label, "Close", "a tab, not a level");
        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::Signals);
        m.on_key(DeckKey::Left);
        assert_eq!(m.view(), View::Clock);
        m.on_key(DeckKey::Help);
        assert_eq!(m.view(), View::Help);
    }

    #[test]
    fn an_old_or_lost_fix_cannot_set_the_clock() {
        let mut m = Model::new(false, false, PreflightCheck::ok(ExpectedHardware::GnssUart));
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        m.apply_fix(crate::mock_fix(), None);
        let badge = |m: &Model| {
            let v = m.clock_view();
            (v.fix_headline, v.fix_tone == Tone::Ok as i32)
        };
        assert_eq!(badge(&m), ("3D Fix".into(), true));
        assert!(matches!(
            m.on_key(DeckKey::Soft(4))[..],
            [Effect::SyncClock(_)]
        ));
        assert!(m.render().busy && !m.render().softkeys[4].usable());
        assert!(m.on_key(DeckKey::Soft(4)).is_empty(), "one time at a time");
        m.syncing = false;

        // The badge says the same as the key.
        m.fix_at = Instant::now().checked_sub(Duration::from_secs(60));
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert!(!m.render().softkeys[4].usable());
        assert_eq!(badge(&m), ("3D Fix (stale)".into(), false));
        let mut poor = crate::mock_fix();
        poor.hdop = Some(9.9);
        m.fix_at = None;
        m.apply_fix(poor, None);
        assert!(!m.render().softkeys[4].usable());
        assert_eq!(badge(&m), ("3D Fix (high HDOP)".into(), false));

        m.apply_fix(crate::mock_fix(), None);
        m.clear_fix();
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        assert_eq!(m.clock_view().position, "-");
    }

    #[test]
    fn a_long_raw_line_takes_two_rows_and_the_demo_leaves_nothing() {
        let mut m = Model::new(true, false, PreflightCheck::ok(ExpectedHardware::GnssUart));
        let line = r#"{"class":"TPV","device":"/dev/ttyS0","mode":3,"time":"2026-12-21T10:15:00.000Z","leapseconds":18}"#;
        m.apply_fix(crate::mock_fix(), Some(line.chars().take(SAMPLE_CHARS).collect()));
        m.on_key(DeckKey::Soft(3));
        let Body::Detail(d) = m.render().body else {
            panic!("a detail")
        };
        let raw: String = d.items[4..].iter().map(|kv| kv.value.as_str()).collect();
        let shown = raw.strip_suffix('…').expect("the line goes on");
        assert!(d.items.len() == 6 && shown.len() > 80 && line.starts_with(shown), "{raw}");
        assert!(d.items.iter().all(|kv| cz_kit::geometry::row_px(&kv.value) <= SAMPLE_PX));

        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartPoll]);
        m.leave_demo();
        assert_eq!((m.demo, m.fix.mode), (false, FixMode::NoFix));
        assert!(!m.render().text().contains("TPV"));
    }
}
