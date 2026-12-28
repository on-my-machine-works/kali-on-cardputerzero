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

const PKT_COLS: &[Col] = &[("Captured Frame", 6, 246, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    BandActivity,
    Packets,
    PacketDetail,
    Qr,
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
    SaveSinglePacket(FifoPacket),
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

pub struct Model {
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub preflight: PreflightCheck,
    /// A `Retry` is in flight. More presses do nothing until its answer is here.
    pub probing: bool,
    pub running: bool,
    pub passive: bool,
    pub band: BandPreset,
    pub preset: FifoPreset,
    pub squelch_dbm: i16,
    pub live_dbm: Vec<i16>,
    pub peak_dbm: Vec<i16>,
    pub peak_freq_hz: u32,
    pub peak_hold_dbm: i16,
    pub packets: Vec<FifoPacket>,
    pub selected_packet: Option<FifoPacket>,
    pub qr_frame_idx: usize,
    pub interlock: TxInterlock,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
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
        passive: bool,
        loot: Option<LootDir>,
    ) -> Self {
        let band = BandPreset::default();
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let mut tx_nav = ListNav::detail();
        tx_nav.set_len(4);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(5);
        let root = if preflight.ready {
            View::BandActivity
        } else {
            View::Preflight
        };
        let mut model = Self {
            stack: ViewStack::new(root),
            demo,
            preflight,
            probing: false,
            running: false,
            passive,
            band,
            preset: FifoPreset::default(),
            squelch_dbm: -85,
            live_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_freq_hz: band.center_hz(),
            peak_hold_dbm: RSSI_MIN_DBM,
            packets: Vec::new(),
            selected_packet: None,
            qr_frame_idx: 0,
            interlock: TxInterlock::new(),
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav: ListNav::detail(),
            pkt_nav: ListNav::table(),
            detail_nav: ListNav::detail(),
            adv_nav,
            tx_nav,
            help_nav,
        };
        model.pre_nav.set_len(model.setup_items().1.len());
        model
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
        match self.loot.as_ref().map(|l| l.mode) {
            Some(StorageMode::Vault) => Chip::new(StorageMode::Vault.label(), Tone::Ok),
            Some(mode) => Chip::new(mode.label(), Tone::Dim),
            None => Chip::new("NO SAVE", Tone::Warn),
        }
    }

    pub fn tx_armed_for_band(&self) -> bool {
        !self.passive && self.interlock.is_armed_for(self.band.antenna_label())
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        self.probing = false;
        self.pre_nav.set_len(self.setup_items().1.len());
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack
                .replace_in_place(View::Preflight, View::BandActivity);
        } else if !self.preflight.ready && !self.demo && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    fn setup_items(&self) -> (&'static str, Vec<Kv>) {
        let detected = |text: String, tone| {
            if self.probing {
                Kv::new("Detected", "Probing...").tone(Tone::Accent)
            } else {
                Kv::new("Detected", text).tone(tone)
            }
        };
        let check = &self.preflight;
        match check.bus_fault {
            None => (
                "Hardware Check",
                vec![
                    Kv::new("Required", check.expected.clone()).tone(Tone::Accent),
                    detected(check.detected.clone(), Tone::Warn),
                    Kv::new("Next Step", check.fix_hint.clone()),
                ],
            ),
            Some(fault) => (
                "Keyboard Bus Conflict",
                vec![
                    detected(fault.to_string(), Tone::Bad),
                    Kv::new("Warning", "Do not pull the Cap live").tone(Tone::Warn),
                    Kv::new("First", "Power off with the switch"),
                    Kv::new("Then", "Check Cap Grove port and seating"),
                    Kv::new("No Keys?", "Web KVM or SSH can close the app").tone(Tone::Dim),
                ],
            ),
        }
    }

    pub fn apply_sweep(&mut self, sample: SweepSample) {
        if sample.band != self.band {
            return;
        }
        for (i, &val) in sample.bins_dbm.iter().take(SWEEP_BINS).enumerate() {
            self.live_dbm[i] = val;
            if val > self.peak_dbm[i] {
                self.peak_dbm[i] = val;
            }
            if val >= self.peak_hold_dbm {
                self.peak_hold_dbm = val;
                self.peak_freq_hz = self.band.bin_freq_hz(i);
            }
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
            if leaving == View::Packets {
                self.running = true;
                return vec![Effect::StartWorker];
            }
            Vec::new()
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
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
                DeckKey::Enter | DeckKey::Soft(4) if self.probing => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.probing = true;
                    vec![Effect::RetryPreflight]
                }
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.probing = false;
                    self.preflight.ready = true;
                    self.stack.reset(View::BandActivity);
                    vec![Effect::EnterDemo]
                }
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::BandActivity => match key {
                DeckKey::Soft(4) => {
                    self.running = !self.running;
                    vec![if self.running {
                        Effect::StartWorker
                    } else {
                        Effect::StopWorker
                    }]
                }
                DeckKey::Enter | DeckKey::Soft(1) => {
                    self.stack.push(View::Packets);
                    self.running = true;
                    vec![Effect::StartWorker]
                }
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                DeckKey::Left => self.set_band(self.band.prev()),
                DeckKey::Right | DeckKey::Soft(2) => self.set_band(self.band.next()),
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
                k if self.pkt_nav.key(k) => Vec::new(),
                DeckKey::Enter => {
                    if let Some(p) = self.packets.get(self.pkt_nav.sel).cloned() {
                        self.selected_packet = Some(p);
                        self.detail_nav.set_len(5);
                        self.detail_nav.select(0);
                        self.stack.push(View::PacketDetail);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => self.set_band(self.band.next()),
                DeckKey::Soft(4) => vec![Effect::SaveSnapshot],
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::PacketDetail => match key {
                DeckKey::Enter | DeckKey::Soft(4) => vec![Effect::SaveSnapshot],
                DeckKey::Soft(1) => {
                    if self.selected_packet.is_some() {
                        self.qr_frame_idx = 0;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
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
                k if self.detail_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Qr => match key {
                DeckKey::Left => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_sub(1);
                    Vec::new()
                }
                DeckKey::Right => {
                    self.qr_frame_idx = self.qr_frame_idx.wrapping_add(1);
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(pkt) = self.selected_packet.clone() {
                        vec![Effect::SaveSinglePacket(pkt)]
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.preset = self.preset.next();
                    self.toast = self.preset.label().into();
                    vec![Effect::PresetChanged(self.preset)]
                }
                DeckKey::Soft(2) => {
                    if self.passive {
                        self.toast = "Locked by Passive".into();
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
                k if self.adv_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::TxConfirm => match key {
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.passive {
                        self.toast = "Locked by Passive".into();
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
                k if self.tx_nav.key(k) => Vec::new(),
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
        if self.passive {
            chips.push(Chip::new("PASSIVE", Tone::Bad));
        }
        chips.push(self.storage_chip());

        let close = Softkey::close(!self.stack.at_root());

        match self.stack.current() {
            View::Preflight => {
                let (heading, items) = self.setup_items();
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("Demo"),
                        Softkey::none(),
                        if self.probing {
                            Softkey::disabled("Retry")
                        } else {
                            Softkey::new("Retry")
                        },
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(Detail::windowed(heading, &self.pre_nav, &items).key_w(68)),
                    ..Default::default()
                }
            }
            View::BandActivity => Screen {
                title: self.band.title_label().into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::new("Packets"),
                    Softkey::new("Band"),
                    Softkey::new("Adv"),
                    Softkey::new(if self.running { "Pause" } else { "Live" }),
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
                        Softkey::none(),
                        Softkey::new("Band"),
                        Softkey::new("Adv"),
                        Softkey::new("Save"),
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
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Frame".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(self.selected_packet.is_some()),
                        Softkey::new("ToHub"),
                        Softkey::new("Adv"),
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Packet Summary", &self.detail_nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Qr => {
                let body = self
                    .selected_packet
                    .as_ref()
                    .and_then(|p| {
                        let json = serde_json::to_vec(p).ok()?;
                        let preview = format!("{}M {}dBm {}", format_mhz(p.freq_hz), p.rssi_dbm, p.hex_preview());
                        cz_kit::qr::build_qr_view(
                            "Sub-GHz Packet QR",
                            p.preset.label(),
                            "subghz_pkt.json",
                            &json,
                            self.qr_frame_idx,
                            &preview,
                        )
                        .ok()
                        .map(|(qv, _)| Body::Qr(qv))
                    })
                    .unwrap_or_else(|| Body::Detail(Detail::windowed("No Packet", &self.detail_nav, &[])));
                Screen {
                    title: "QR Share".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::none(),
                        Softkey::new("Save"),
                    ],
                    toast: self.toast.clone(),
                    body,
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
                        Softkey::none(),
                        Softkey::probe("TX Gate", self.passive),
                        Softkey::new("Clear"),
                        Softkey::new("Preset"),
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
                        "Passive",
                        if self.passive {
                            "ACTIVE (Locked)"
                        } else {
                            "OFF"
                        },
                    )
                    .tone(if self.passive { Tone::Bad } else { Tone::Ok }),
                    Kv::new("TX State", if armed { "ARMED" } else { "SAFE RX ONLY" })
                        .tone(if armed { Tone::Warn } else { Tone::Ok }),
                    Kv::new("Warning", "Never TX without a matched RP-SMA load"),
                ];
                let arm = if self.passive {
                    Softkey::probe("Confirm", true)
                } else if armed {
                    Softkey::new("Disarm").active(true)
                } else {
                    Softkey::new("Confirm")
                };
                let ping = if self.passive {
                    Softkey::probe("Beacon", true)
                } else if armed {
                    Softkey::new("Beacon")
                } else {
                    Softkey::disabled("Beacon")
                };
                Screen {
                    title: "TX Safety".into(),
                    chips,
                    softkeys: vec![close, Softkey::none(), ping, Softkey::none(), arm],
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
                    Kv::new("Keys", "Left/Right band, Up/Down squelch"),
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
                        Softkey::none(),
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
    use cz_cap::{BusFault, ExpectedHardware};

    #[test]
    fn lands_on_activity_and_a_new_band_disarms_tx() {
        let mut m = Model::new(
            true,
            PreflightCheck::ok(ExpectedHardware::Cc1101Nfc),
            false,
            None,
        );
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Live");
        assert_eq!(m.view(), View::BandActivity);
        assert!(m.spectrum_view().callout.contains("433"));
        assert!(!m.spectrum_view().axis_mid.contains("SW("));

        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Advanced);
        m.on_key(DeckKey::Soft(2)); // TX Gate
        assert_eq!(m.view(), View::TxConfirm);
        m.on_key(DeckKey::Soft(4)); // Confirm 433 MHz
        assert!(m.tx_armed_for_band());
        m.on_key(DeckKey::Soft(0)); // Advanced
        m.on_key(DeckKey::Soft(0)); // BandActivity
        m.on_key(DeckKey::Soft(2)); // Switch band -> auto-disarm
        assert!(!m.tx_armed_for_band());
    }

    #[test]
    fn retry_is_single_flight() {
        let missing = || cz_cap::PreflightCheck {
            detected: "No Cap detected".into(),
            fix_hint: "Power off before attaching a Cap".into(),
            ..Default::default()
        };
        let mut m = Model::new(false, missing(), false, None);
        assert_eq!(m.view(), View::Preflight);
        assert!(m.render().text().contains("Power off before"));

        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::RetryPreflight]);
        assert!(m.render().text().contains("Probing..."));
        for _ in 0..10 {
            assert!(m.on_key(DeckKey::Soft(4)).is_empty());
            assert!(m.on_key(DeckKey::Enter).is_empty());
        }
        assert_eq!(m.on_key(DeckKey::Soft(0)), vec![Effect::Quit]);

        // The answer makes room for the next try.
        m.set_preflight(missing());
        assert!(!m.render().text().contains("Probing..."));
        assert_eq!(m.on_key(DeckKey::Enter), vec![Effect::RetryPreflight]);
    }

    #[test]
    fn a_bus_conflict_says_which_line_and_what_not_to_do() {
        let ready = PreflightCheck::ok(ExpectedHardware::Cc1101Subghz);
        let mut m = Model::new(false, ready, false, None);
        for (fault, line) in [
            (BusFault::SclStuckOrTimeout, "SCL"),
            (BusFault::SdaStuckLow, "SDA"),
        ] {
            m.set_preflight(PreflightCheck::bus_conflict(fault));
            assert_eq!(m.view(), View::Preflight);
            let text = m.render().text();
            assert!(text.contains(line), "{text}");
            assert!(text.contains("Do not pull the Cap live"), "{text}");
        }
    }

    #[test]
    fn worker_follows_the_view() {
        let mut m = Model::new(
            false,
            PreflightCheck::ok(ExpectedHardware::Cc1101Nfc),
            false,
            None,
        );
        assert_eq!(m.view(), View::BandActivity);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartWorker]);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StopWorker]);

        // The packet list needs the FIFO receiver, and the way back needs the sweep again.
        let eff = m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Packets);
        assert_eq!(eff, vec![Effect::StartWorker]);
        let eff = m.on_key(DeckKey::Soft(0));
        assert_eq!(m.view(), View::BandActivity);
        assert_eq!(eff, vec![Effect::StartWorker]);
        assert_eq!(m.on_key(DeckKey::Soft(0)), vec![Effect::Quit]);
    }
}
