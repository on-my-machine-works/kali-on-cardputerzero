use std::collections::VecDeque;

use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::{PreflightCheck, TxInterlock, TxState};
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

use crate::bands::{format_mhz, BandPreset, FifoPacket, FifoPreset, SweepSample, SWEEP_BINS};

pub const APP: &str = "cz-subghz";
pub const TITLE: &str = "Sub-GHz Scout";
pub const MAX_PACKETS: usize = 128;
pub const MAX_LOG_LINES: usize = 200;
pub const RSSI_MIN_DBM: i16 = -115;
pub const RSSI_MAX_DBM: i16 = -30;

const BAND_COLS: &[Col] = &[("Band", 6, 232, false)];
const PKT_COLS: &[Col] = &[("Captured Frame", 6, 246, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    BandPicker,
    BandActivity,
    Packets,
    PacketDetail,
    Advanced,
    TxConfirm,
    Help,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    EnterDemo,
    StartWorker,
    StopWorker,
    BandChanged(BandPreset),
    PresetChanged(FifoPreset),
    SendTxBeacon(BandPreset, FifoPreset),
    SaveSnapshot,
    PushHub(Target),
}

#[derive(Clone, Debug)]
pub struct SpectrumViewData {
    pub callout: String,
    pub callout_tone: i32,
    pub status_tag: String,
    pub status_tone: i32,
    pub live_pct: Vec<f32>,
    pub peak_pct: Vec<f32>,
    pub above_sql: Vec<bool>,
    pub sql_pct: f32,
    pub axis_start: String,
    pub axis_mid: String,
    pub axis_stop: String,
}

pub fn signal_word(dbm: i16) -> &'static str {
    if dbm >= -60 {
        "Strong"
    } else if dbm >= -80 {
        "Active"
    } else if dbm >= -92 {
        "Weak"
    } else {
        "Quiet"
    }
}

pub fn band_hint(band: BandPreset) -> &'static str {
    match band {
        BandPreset::Mhz315 => "Remotes & key fobs · Whip: 315 MHz",
        BandPreset::Mhz433 => "Sensors & relays · Whip: 433 MHz",
        BandPreset::Mhz868 => "EU IoT & meters · Whip: 868/915 MHz",
        BandPreset::Mhz915 => "US ISM & LoRa · Whip: 868/915 MHz",
    }
}

pub struct Model {
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub preflight: PreflightCheck,
    pub running: bool,
    pub stealth: bool,
    pub band: BandPreset,
    pub preset: FifoPreset,
    pub squelch_dbm: i16,
    pub live_dbm: Vec<i16>,
    pub peak_dbm: Vec<i16>,
    pub peak_freq_hz: u32,
    pub peak_hold_dbm: i16,
    pub band_activity: [bool; 4],
    pub packets: Vec<FifoPacket>,
    pub selected_packet: Option<FifoPacket>,
    pub interlock: TxInterlock,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub band_nav: ListNav,
    pub pkt_nav: ListNav,
    pub detail_nav: ListNav,
    pub adv_nav: ListNav,
    pub tx_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        demo: bool,
        preflight: PreflightCheck,
        stealth: bool,
        loot: Option<LootDir>,
    ) -> Self {
        let band = BandPreset::default();
        let mut band_nav = ListNav::table();
        band_nav.set_len(BandPreset::ALL.len());
        band_nav.select(1); // 433 MHz default
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(4);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let mut tx_nav = ListNav::detail();
        tx_nav.set_len(5);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(5);
        let root = if preflight.ready {
            View::BandPicker
        } else {
            View::Preflight
        };
        Self {
            stack: ViewStack::new(root),
            demo,
            preflight,
            running: false,
            stealth,
            band,
            preset: FifoPreset::default(),
            squelch_dbm: -85,
            live_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_freq_hz: band.center_hz(),
            peak_hold_dbm: RSSI_MIN_DBM,
            band_activity: [false, demo, false, demo],
            packets: Vec::new(),
            selected_packet: None,
            interlock: TxInterlock::new(),
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav,
            band_nav,
            pkt_nav: ListNav::table(),
            detail_nav: ListNav::detail(),
            adv_nav,
            tx_nav,
            help_nav,
        }
    }

    pub fn view(&self) -> View {
        self.stack.current()
    }

    pub fn vault_locked(&self) -> bool {
        self.loot
            .as_ref()
            .is_some_and(|l| l.mode == StorageMode::TmpfsFallback)
    }

    fn storage_chip(&self) -> Chip {
        if self.vault_locked() {
            Chip::new("TMP", Tone::Dim)
        } else {
            Chip::new("VAULT", Tone::Ok)
        }
    }

    pub fn tx_armed_for_band(&self) -> bool {
        !self.stealth && self.interlock.is_armed_for(self.band.antenna_label())
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack
                .replace_in_place(View::Preflight, View::BandPicker);
        } else if !self.preflight.ready && !self.demo && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    pub fn apply_sweep(&mut self, sample: SweepSample) {
        if sample.band != self.band {
            return;
        }
        let mut active = false;
        for (i, &val) in sample.bins_dbm.iter().take(SWEEP_BINS).enumerate() {
            self.live_dbm[i] = val;
            if val >= self.squelch_dbm {
                active = true;
            }
            if val > self.peak_dbm[i] {
                self.peak_dbm[i] = val;
            }
            if val >= self.peak_hold_dbm {
                self.peak_hold_dbm = val;
                self.peak_freq_hz = self.band.bin_freq_hz(i);
            }
        }
        if let Some(idx) = BandPreset::ALL.iter().position(|b| *b == sample.band) {
            self.band_activity[idx] = active;
        }
    }

    pub fn reset_peaks(&mut self) {
        self.peak_dbm.fill(RSSI_MIN_DBM);
        self.peak_hold_dbm = RSSI_MIN_DBM;
        self.peak_freq_hz = self.band.center_hz();
    }

    pub fn record_packet(&mut self, pkt: FifoPacket) {
        self.push_log(format!(
            "{} {}dBm {}",
            pkt.preset.label(),
            pkt.rssi_dbm,
            pkt.hex_preview()
        ));
        self.packets.insert(0, pkt);
        if self.packets.len() > MAX_PACKETS {
            self.packets.pop();
        }
        self.pkt_nav.set_len(self.packets.len());
    }

    pub fn set_band(&mut self, band: BandPreset) -> Vec<Effect> {
        if self.band == band {
            return Vec::new();
        }
        let was_armed = matches!(self.interlock.state(), TxState::Armed { .. });
        self.band = band;
        self.interlock.select_band(band.antenna_label());
        if was_armed && !matches!(self.interlock.state(), TxState::Armed { .. }) {
            self.toast = format!("Match whip: {}", band.antenna_label());
        }
        self.live_dbm.fill(RSSI_MIN_DBM);
        self.reset_peaks();
        vec![Effect::BandChanged(band)]
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn open_advanced(&mut self) {
        let len = 5 + self.logs.len().min(4);
        self.adv_nav.set_len(len);
        self.adv_nav.select(0);
        self.stack.push(View::Advanced);
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            match leaving {
                View::BandActivity if self.running => {
                    self.running = false;
                    return vec![Effect::StopWorker];
                }
                View::Packets => {
                    if self.stack.current() == View::BandActivity {
                        self.running = true;
                        return vec![Effect::StartWorker];
                    }
                    if self.running {
                        self.running = false;
                        return vec![Effect::StopWorker];
                    }
                }
                _ => {}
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
                    self.preflight.ready = true;
                    self.band_activity = [false, true, false, true];
                    self.stack.reset(View::BandPicker);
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
            View::BandPicker => match key {
                DeckKey::Up => {
                    self.band_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.band_nav.down();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(1) => {
                    let chosen = BandPreset::ALL[self.band_nav.sel];
                    let mut eff = self.set_band(chosen);
                    self.stack.push(View::BandActivity);
                    self.running = true;
                    eff.push(Effect::StartWorker);
                    eff
                }
                DeckKey::Soft(2) => {
                    let chosen = BandPreset::ALL[self.band_nav.sel];
                    let mut eff = self.set_band(chosen);
                    self.stack.push(View::Packets);
                    self.running = true;
                    eff.push(Effect::StartWorker);
                    eff
                }
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::BandActivity => match key {
                DeckKey::Soft(1) => {
                    self.running = !self.running;
                    vec![if self.running {
                        Effect::StartWorker
                    } else {
                        Effect::StopWorker
                    }]
                }
                DeckKey::Enter | DeckKey::Soft(2) => {
                    self.stack.push(View::Packets);
                    self.running = true;
                    vec![Effect::StartWorker]
                }
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                DeckKey::Left => self.set_band(self.band.prev()),
                DeckKey::Right => self.set_band(self.band.next()),
                DeckKey::Up => {
                    self.squelch_dbm = (self.squelch_dbm + 5).min(-40);
                    Vec::new()
                }
                DeckKey::Down => {
                    self.squelch_dbm = (self.squelch_dbm - 5).max(-110);
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Packets => match key {
                DeckKey::Up => {
                    self.pkt_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.pkt_nav.down();
                    Vec::new()
                }
                DeckKey::PageUp => {
                    self.pkt_nav.page_up();
                    Vec::new()
                }
                DeckKey::PageDown => {
                    self.pkt_nav.page_down();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(1) => {
                    if let Some(p) = self.packets.get(self.pkt_nav.sel).cloned() {
                        self.selected_packet = Some(p);
                        self.detail_nav.set_len(6);
                        self.detail_nav.select(0);
                        self.stack.push(View::PacketDetail);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveSnapshot],
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::PacketDetail => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::SaveSnapshot],
                DeckKey::Soft(2) => {
                    if let Some(pkt) = &self.selected_packet {
                        vec![Effect::PushHub(Target::new(
                            Kind::Serial,
                            format!(
                                "{} {}dBm {}",
                                format_mhz(pkt.freq_hz),
                                pkt.rssi_dbm,
                                pkt.hex_preview()
                            ),
                            APP,
                            pkt.ascii_preview(),
                        ))]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    self.open_advanced();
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
            View::Advanced => match key {
                DeckKey::Enter | DeckKey::Soft(1) => {
                    self.preset = self.preset.next();
                    self.toast = self.preset.label().into();
                    vec![Effect::PresetChanged(self.preset)]
                }
                DeckKey::Soft(2) => {
                    if self.stealth {
                        self.toast = "Stealth active".into();
                    } else {
                        self.stack.push(View::TxConfirm);
                    }
                    Vec::new()
                }
                DeckKey::Soft(3) => {
                    self.reset_peaks();
                    self.toast = "Peaks cleared".into();
                    Vec::new()
                }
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
            View::TxConfirm => match key {
                DeckKey::Enter | DeckKey::Soft(1) => {
                    if self.stealth {
                        self.toast = "Stealth active".into();
                        return Vec::new();
                    }
                    if self.tx_armed_for_band() {
                        self.interlock.disarm();
                    } else {
                        self.interlock.confirm_antenna(self.band.antenna_label());
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if self.tx_armed_for_band() {
                        vec![Effect::SendTxBeacon(self.band, self.preset)]
                    } else {
                        self.toast = "Confirm whip first".into();
                        Vec::new()
                    }
                }
                DeckKey::Up => {
                    self.tx_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.tx_nav.down();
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

    pub fn spectrum_view(&self) -> SpectrumViewData {
        let range = (RSSI_MAX_DBM - RSSI_MIN_DBM) as f32;
        let norm = |dbm: i16| ((dbm - RSSI_MIN_DBM) as f32 / range).clamp(0.0, 1.0);
        let (start, stop) = self.band.span_hz();
        let word = signal_word(self.peak_hold_dbm);
        let callout = if self.peak_hold_dbm >= self.squelch_dbm {
            format!(
                "Peak: {} MHz · {} dBm · {word}",
                format_mhz(self.peak_freq_hz),
                self.peak_hold_dbm
            )
        } else {
            format!("{} Band · Quiet", self.band.antenna_label())
        };
        let callout_tone = if self.peak_hold_dbm >= self.squelch_dbm {
            Tone::Ok as i32
        } else {
            Tone::Dim as i32
        };
        let status_tag = if self.running { "LIVE" } else { "HOLD" };
        SpectrumViewData {
            callout,
            callout_tone,
            status_tag: status_tag.into(),
            status_tone: if self.running {
                Tone::Ok as i32
            } else {
                Tone::Warn as i32
            },
            live_pct: self.live_dbm.iter().map(|&v| norm(v)).collect(),
            peak_pct: self.peak_dbm.iter().map(|&v| norm(v)).collect(),
            above_sql: self
                .live_dbm
                .iter()
                .map(|&v| v >= self.squelch_dbm)
                .collect(),
            sql_pct: norm(self.squelch_dbm),
            axis_start: format!("{}M", format_mhz(start)),
            axis_mid: format!("Whip: {}", self.band.antenna_label()),
            axis_stop: format!("{}M", format_mhz(stop)),
        }
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.stealth {
            chips.push(Chip::new("STEALTH", Tone::Bad));
        }
        chips.push(self.storage_chip());

        let close = Softkey::close(!self.stack.at_root());

        match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                    Kv::new("Demo", "Press [6] Demo to explore sweeps").tone(Tone::Ok),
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
            View::BandPicker => {
                let table = Table::windowed(BAND_COLS, &self.band_nav, |i| {
                    let b = BandPreset::ALL[i];
                    let active = self.band_activity[i];
                    Row::new([format!("{} Band", b.title_label())])
                        .sub(band_hint(b))
                        .badge(
                            if active { "[ACTIVE]" } else { "[QUIET]" },
                            if active { Tone::Ok } else { Tone::Dim },
                        )
                })
                .header("Pick a band matching your whip antenna")
                .badge(250, 60);
                Screen {
                    title: "Bands".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Sweep"),
                        Softkey::new("Packets"),
                        Softkey::new("Adv"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::BandActivity => Screen {
                title: self.band.title_label().into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::new(if self.running { "Pause" } else { "Live" }).active(self.running),
                    Softkey::new("Packets"),
                    Softkey::new("Adv"),
                    Softkey::new("Help"),
                ],
                busy: self.running,
                toast: self.toast.clone(),
                body: Body::Detail(Detail::windowed("Spectrum", &self.detail_nav, &[])),
                ..Default::default()
            },
            View::Packets => {
                let table = Table::windowed(PKT_COLS, &self.pkt_nav, |i| {
                    let p = &self.packets[i];
                    let word = signal_word(p.rssi_dbm);
                    let title = if p.ascii_preview().contains("SENS:") {
                        "Sensor Telemetry"
                    } else {
                        "Radio Frame"
                    };
                    let sub = format!(
                        "{word} ({} dBm) · {}",
                        p.rssi_dbm,
                        fit_px(&p.ascii_preview(), 150)
                    );
                    Row::new([title.to_string()]).sub(sub).badge(
                        if p.crc_ok { "[OK]" } else { "[BAD]" },
                        if p.crc_ok { Tone::Ok } else { Tone::Warn },
                    )
                })
                .header(format!(
                    "{} Packets ({})",
                    self.band.antenna_label(),
                    self.packets.len()
                ))
                .badge(270, 40)
                .empty("No packets heard yet");
                Screen {
                    title: "Packets".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Detail"),
                        Softkey::new("Save"),
                        Softkey::new("Adv"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::PacketDetail => {
                let items = self
                    .selected_packet
                    .as_ref()
                    .map(|p| {
                        vec![
                            Kv::new("Band", p.band.antenna_label()).tone(Tone::Accent),
                            Kv::new("Freq", format!("{} MHz", format_mhz(p.freq_hz))),
                            Kv::new(
                                "Signal",
                                format!("{} ({} dBm)", signal_word(p.rssi_dbm), p.rssi_dbm),
                            ),
                            Kv::new("Preview", p.ascii_preview()).tone(Tone::Ok),
                            Kv::new(
                                "Check",
                                if p.crc_ok {
                                    "Valid frame"
                                } else {
                                    "Check failed"
                                },
                            ),
                            Kv::new("Raw", "Press [7] Adv for hex & radio regs").tone(Tone::Dim),
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Frame".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Save"),
                        Softkey::new("->Hub"),
                        Softkey::new("Adv"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Packet Summary", &self.detail_nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Advanced => {
                let sw = self.band.switch_path();
                let mut items = vec![
                    Kv::new("Preset", self.preset.label()).tone(Tone::Accent),
                    Kv::new(
                        "Squelch",
                        format!("{} dBm (Up/Down on graph)", self.squelch_dbm),
                    ),
                    Kv::new(
                        "RF Path",
                        format!(
                            "SW0={} SW1={} (0x{:02X})",
                            u8::from(sw.rf_sw0_gpio14),
                            u8::from(sw.rf_sw1),
                            sw.iocfg2_gdo2
                        ),
                    ),
                    Kv::new(
                        "TX State",
                        if self.tx_armed_for_band() {
                            "ARMED"
                        } else {
                            "SAFE RX ONLY"
                        },
                    )
                    .tone(if self.tx_armed_for_band() {
                        Tone::Warn
                    } else {
                        Tone::Ok
                    }),
                    Kv::new(
                        "Last Hex",
                        self.selected_packet
                            .as_ref()
                            .or_else(|| self.packets.first())
                            .map(|p| p.hex_preview())
                            .unwrap_or_else(|| "-".into()),
                    ),
                ];
                for (i, l) in self.logs.iter().rev().take(4).enumerate() {
                    items.push(Kv::new(format!("Log {i}"), l.clone()).tone(Tone::Dim));
                }
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Preset"),
                        Softkey::probe("TX Gate", self.stealth),
                        Softkey::new("Clear"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("CC1101 Radio & Raw", &self.adv_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::TxConfirm => {
                let armed = self.tx_armed_for_band();
                let items = vec![
                    Kv::new(
                        "Whip",
                        format!("Attach {} antenna", self.band.antenna_label()),
                    )
                    .tone(Tone::Warn),
                    Kv::new(
                        "Stealth",
                        if self.stealth {
                            "ACTIVE (Locked)"
                        } else {
                            "OFF"
                        },
                    )
                    .tone(if self.stealth { Tone::Bad } else { Tone::Ok }),
                    Kv::new("TX State", if armed { "ARMED" } else { "SAFE RX ONLY" })
                        .tone(if armed { Tone::Warn } else { Tone::Ok }),
                    Kv::new("Warning", "Never TX without a matched RP-SMA load"),
                ];
                let arm = if self.stealth {
                    Softkey::probe("Confirm", true)
                } else if armed {
                    Softkey::new("Disarm").active(true)
                } else {
                    Softkey::new("Confirm")
                };
                let ping = if self.stealth {
                    Softkey::probe("Beacon", true)
                } else if armed {
                    Softkey::new("Beacon")
                } else {
                    Softkey::disabled("Beacon")
                };
                Screen {
                    title: "TX Safety".into(),
                    chips,
                    softkeys: vec![close, arm, ping, Softkey::none(), Softkey::new("Help")],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed(
                            format!("Match Whip: {}", self.band.antenna_label()),
                            &self.tx_nav,
                            &items,
                        )
                        .key_w(60),
                    ),
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Scan Sub-GHz bands & inspect frames"),
                    Kv::new("Hardware", "Cap CC1101 + NFC with matching whip"),
                    Kv::new("Antennas", "315 / 433 / 868-915 MHz RP-SMA whips"),
                    Kv::new("Keys", "D-Pad Tune · Enter Select · 4-8 Keys"),
                    Kv::new("Safety", "RX-only until you confirm antenna"),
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
                        Detail::windowed("Sub-GHz Scout Help", &self.help_nav, &items).key_w(68),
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
    fn progressive_band_picker_activity_and_tx_disarm() {
        let mut m = Model::new(
            true,
            PreflightCheck::ok(ExpectedHardware::Cc1101Nfc),
            false,
            None,
        );
        assert_eq!(m.view(), View::BandPicker);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Help");

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::BandActivity);
        assert!(m.spectrum_view().callout.contains("433"));
        assert!(!m.spectrum_view().axis_mid.contains("SW("));

        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Advanced);
        m.on_key(DeckKey::Soft(2)); // TX Gate
        assert_eq!(m.view(), View::TxConfirm);
        m.on_key(DeckKey::Soft(1)); // Confirm 433 MHz
        assert!(m.tx_armed_for_band());
        m.on_key(DeckKey::Soft(0)); // Advanced
        m.on_key(DeckKey::Soft(0)); // BandActivity
        m.on_key(DeckKey::Right); // Switch band -> auto-disarm
        assert!(!m.tx_armed_for_band());
    }

    #[test]
    fn packets_restarts_worker_from_activity_and_stops_on_back_to_picker() {
        let mut m = Model::new(
            false,
            PreflightCheck::ok(ExpectedHardware::Cc1101Nfc),
            false,
            None,
        );
        // BandPicker -> Packets directly -> Back stops FIFO worker.
        let eff = m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Packets);
        assert!(eff.contains(&Effect::StartWorker));
        let eff = m.on_key(DeckKey::Soft(0));
        assert_eq!(m.view(), View::BandPicker);
        assert_eq!(eff, vec![Effect::StopWorker]);

        // BandPicker -> BandActivity -> Packets restarts worker in FIFO mode -> Back resumes sweep.
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::BandActivity);
        let eff = m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::Packets);
        assert_eq!(eff, vec![Effect::StartWorker]);
        let eff = m.on_key(DeckKey::Soft(0));
        assert_eq!(m.view(), View::BandActivity);
        assert_eq!(eff, vec![Effect::StartWorker]);
        let eff = m.on_key(DeckKey::Soft(0));
        assert_eq!(m.view(), View::BandPicker);
        assert_eq!(eff, vec![Effect::StopWorker]);
    }
}
