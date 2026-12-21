use cz_cap::gpsd::{
    format_drift, format_utc_hms, format_utc_rfc3339, high_confidence_time, system_epoch_ms,
    FixMode, GnssFix,
};
use cz_cap::PreflightCheck;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

pub const APP: &str = "cz-timesync";
pub const TITLE: &str = "GPS Time Sync";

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
    pub context_note: String,
    pub action_hint: String,
}

pub struct Model {
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub stealth: bool,
    pub preflight: PreflightCheck,
    pub fix: GnssFix,
    pub sys_epoch_ms: i64,
    pub last_sync_msg: String,
    pub synced_ok: bool,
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
        pre_nav.set_len(4);
        let mut sky_nav = ListNav::table();
        sky_nav.set_len(4);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(5);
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
            sys_epoch_ms: system_epoch_ms(),
            last_sync_msg: String::new(),
            synced_ok: false,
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
        self.fix = fix;
        if !self.demo {
            self.sys_epoch_ms = system_epoch_ms();
        }
        if let Some(s) = sample {
            self.last_sample = s;
        }
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn try_sync(&mut self) -> Vec<Effect> {
        if self.demo {
            if let Some(gps_ms) = self.fix.epoch_ms {
                self.sys_epoch_ms = gps_ms;
                self.synced_ok = true;
                self.toast = "Demo clock synced".into();
                self.last_sync_msg = "Clock matched (demo)".into();
            }
            return Vec::new();
        }
        if let Some(epoch) = high_confidence_time(&self.fix) {
            vec![Effect::SyncClock(epoch)]
        } else {
            self.toast = "Need 3D GPS lock".into();
            Vec::new()
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if matches!(key, DeckKey::Help | DeckKey::Soft(4)) {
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
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::RetryPreflight],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Clock);
                    vec![Effect::EnterDemo]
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
            View::Clock => match key {
                DeckKey::Enter | DeckKey::Soft(1) => self.try_sync(),
                DeckKey::Left | DeckKey::Right | DeckKey::Soft(2) => {
                    self.stack.push(View::Signals);
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Signals => match key {
                DeckKey::Enter | DeckKey::Soft(1) => self.try_sync(),
                DeckKey::Left | DeckKey::Right | DeckKey::Soft(2) => {
                    self.stack.pop();
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.stack.push(View::Advanced);
                    Vec::new()
                }
                DeckKey::Up => {
                    self.sky_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.sky_nav.down();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::StartPoll],
                DeckKey::Up => {
                    self.adv_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.adv_nav.down();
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

    pub fn clock_view(&self) -> ClockViewData {
        let (fix_headline, fix_tone) = match self.fix.mode {
            FixMode::Fix3D => (
                format!("3D GPS Lock ({} satellites)", self.fix.sats_used),
                Tone::Ok as i32,
            ),
            FixMode::Fix2D => (
                format!("2D GPS Fix ({} satellites)", self.fix.sats_used),
                Tone::Warn as i32,
            ),
            FixMode::NoFix => (
                format!("Searching Sky ({} visible)...", self.fix.sats_visible),
                Tone::Warn as i32,
            ),
        };
        let gps_clock = self
            .fix
            .epoch_secs
            .map(format_utc_hms)
            .unwrap_or_else(|| "Waiting for sky...".into());
        let sys_clock = format_utc_hms(self.sys_epoch_ms.div_euclid(1000));
        let (drift_text, drift_tone) = if let Some(gps_ms) = self.fix.epoch_ms {
            let (msg, in_sync) = format_drift(gps_ms, self.sys_epoch_ms);
            (
                msg,
                if in_sync {
                    Tone::Ok as i32
                } else {
                    Tone::Warn as i32
                },
            )
        } else {
            ("Waiting for GPS time...".into(), Tone::Dim as i32)
        };
        let context_note = if !self.last_sync_msg.is_empty() {
            self.last_sync_msg.clone()
        } else if self.stealth {
            "Stealth / Offline: NTP disabled".into()
        } else {
            "Offline satellite time reference".into()
        };
        let action_hint = if self.synced_ok {
            "Clock synced from GPS".into()
        } else if self.fix.mode == FixMode::Fix3D {
            "[Enter] Sync System Clock".into()
        } else {
            "Move near a window or outdoors".into()
        };
        ClockViewData {
            fix_headline,
            fix_tone,
            gps_clock,
            sys_clock,
            drift_text,
            drift_tone,
            context_note,
            action_hint,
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

        match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                    Kv::new("Demo", "Press [6] Demo to preview clock sync").tone(Tone::Ok),
                ];
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Retry"),
                        Softkey::new("Demo"),
                        Softkey::none(),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Hardware Check", &self.pre_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Clock => Screen {
                title: "Clock".into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::new("Sync"),
                    Softkey::new("Signals"),
                    Softkey::new("Adv"),
                    Softkey::new("Help"),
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
                let header = match (self.fix.lat, self.fix.lon) {
                    (Some(lat), Some(lon)) => format!("Position: {lat:.4}, {lon:.4}"),
                    _ => "Waiting for satellite coordinates".into(),
                };
                let table = Table::windowed(SKY_COLS, &self.sky_nav, |i| {
                    let (name, st) = data[i];
                    let pct = (st.avg_snr as f32 / 45.0).clamp(0.0, 1.0);
                    let sub = format!("{} used / {} seen · {} dB", st.used, st.visible, st.avg_snr);
                    Row::new([name.to_string()]).sub(sub).bars(pct, pct)
                })
                .header(header)
                .bar(210, 96);
                Screen {
                    title: "Signals".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Sync"),
                        Softkey::new("Clock"),
                        Softkey::new("Adv"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Advanced => {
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
                    Kv::new(
                        "Raw Line",
                        if self.last_sample.is_empty() {
                            "-".into()
                        } else {
                            self.last_sample.clone()
                        },
                    ),
                ];
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Refresh"),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Help"),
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
                    Kv::new("What", "Set system UTC time offline from GPS"),
                    Kv::new("Hardware", "Cap LoRa-1262 (built-in GNSS module)"),
                    Kv::new("Setup", "Enable 14P Cap UART & reboot if needed"),
                    Kv::new("Keys", "Enter Sync · L/R Signals · 4-8 Keys"),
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
                        Softkey::new("Help").active(true),
                    ],
                    body: Body::Detail(
                        Detail::windowed("GPS Time Sync Help", &self.help_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_cap::ExpectedHardware;

    #[test]
    fn hides_coordinates_on_clock_home_and_syncs_demo_drift() {
        let mut m = Model::new(true, true, PreflightCheck::ok(ExpectedHardware::GnssUart));
        let mut fix = crate::mock_fix();
        fix.epoch_ms = Some(1_797_848_100_000);
        fix.epoch_secs = Some(1_797_848_100);
        m.sys_epoch_ms = 1_797_848_095_800;
        m.apply_fix(fix, None);

        let cv = m.clock_view();
        assert!(cv.drift_text.contains("4.2s behind"), "{}", cv.drift_text);
        assert!(!cv.context_note.contains("37.77"));
        let sk = m.render().softkeys;
        assert_eq!(sk[0].label, "Close");
        assert_eq!(sk[4].label, "Help");

        m.on_key(DeckKey::Enter);
        assert!(m.synced_ok);
        assert!(m.clock_view().drift_text.contains("In Sync"));
        m.on_key(DeckKey::Right);
        assert_eq!(m.view(), View::Signals);
        m.on_key(DeckKey::Back);
        assert_eq!(m.view(), View::Clock);
    }
}
