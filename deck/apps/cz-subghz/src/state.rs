use std::collections::VecDeque;
use std::path::PathBuf;

use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::{PreflightCheck, TxInterlock, TxState};
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, InspectPopup, Screen, Table, TOAST_PX};

use crate::bands::{
    format_mhz, BandPreset, FifoPacket, FifoPreset, SweepSample, DEFAULT_SQUELCH_DBM, SWEEP_BINS,
};
use crate::ook::{
    build_wave_bars, FixedCode24, OokBadge, OokBurst, Rtl433Decode, WaveBar, MAX_BURST_PULSES,
    MAX_OOK_BURSTS,
};
use crate::replay::Capture;
use crate::saved::SavedFile;

pub const APP: &str = "cz-subghz";
pub const TITLE: &str = "Sub-GHz Scout";
pub const MAX_PACKETS: usize = 128;
pub const MAX_LOG_LINES: usize = 200;
pub const RSSI_MIN_DBM: i16 = -115;
pub const RSSI_MAX_DBM: i16 = -30;

/// The rows of the Advanced view above its log. The last one is the last capture.
const ADV_ROWS: usize = 6;

const PKT_COLS: &[Col] = &[("Captured Frame", 6, 246, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    BandActivity,
    Packets,
    PacketDetail,
    OokDetail,
    Saved,
    /// The captures of one file that holds many.
    SavedItems,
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
    SendTestPing(BandPreset, FifoPreset),
    Replay(Capture),
    ListSaved,
    LoadSaved(PathBuf),
    SaveSnapshot,
    SaveSinglePacket(FifoPacket),
    SaveOokBurst(Box<OokBurst>),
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

fn packet_row(p: &FifoPacket) -> Row {
    let word = signal_word(p.rssi_dbm);
    let title = if p.ascii_preview().contains("SENS:") {
        "Sensor Telemetry"
    } else {
        "Radio Frame"
    };
    let sub = format!("{word} ({} dBm) · {}", p.rssi_dbm, fit_px(&p.ascii_preview(), 150));
    let (badge, tone) = if p.crc_ok { ("[OK]", Tone::Ok) } else { ("[BAD]", Tone::Warn) };
    Row::new([title.to_string()]).sub(sub).badge(badge, tone)
}

fn burst_row(b: &OokBurst) -> Row {
    let (badge, tone) = match b.badge() {
        OokBadge::Rtl433 => ("[RTL]", Tone::Ok),
        OokBadge::Decoding => ("[..]", Tone::Dim),
        OokBadge::FixedPwm => ("[PWM]", Tone::Accent),
        OokBadge::Raw => ("[OOK]", Tone::Dim),
    };
    Row::new([b.row_title()]).sub(fit_px(&b.row_subtitle(), 252)).badge(badge, tone)
}

fn inspect_packet(p: &FifoPacket) -> InspectPopup {
    let text = format!(
        "{:.3} MHz, {}\nSignal: {} dBm, LQI {}\nCheck: {}\nTime: {}\nPayload: {} bytes",
        f64::from(p.freq_hz) / 1e6,
        p.preset.label(),
        p.rssi_dbm,
        p.lqi,
        if p.crc_ok { "ok" } else { "failed" },
        p.ts,
        p.payload.len(),
    );
    InspectPopup::text("Frame", &text).and_bytes(&p.payload, &[])
}

/// The event of `rtl_433` with all its fields, and the time of every pulse.
fn inspect_burst(b: &OokBurst) -> InspectPopup {
    let mut text = format!(
        "{:.3} MHz, {}\n{}, Te {} us, {:.1} ms\n",
        f64::from(b.freq_hz) / 1e6,
        b.rssi_label(),
        b.profile.encoding.label(),
        b.profile.te_us,
        b.profile.duration_ms,
    );
    if let Some(code) = b.profile.fixed_code {
        text.push_str(&format!("Fixed24: {}, {} frames\n", code.hex(), code.repeats));
    }
    if let Some(d) = &b.rtl433 {
        text.push_str(&format!("{}\n{}\n", d.header_summary(), d.telemetry_summary()));
        text.push_str(&format!("rtl_433: {}\n", d.json));
    }
    text.push_str(&format!("{} pulses, carrier + and silence - in us:\n", b.pulses.len()));
    let shown = b.pulses.iter().take(MAX_BURST_PULSES);
    let times: Vec<_> = shown.map(|p| format!("+{} -{}", p.mark_us, p.gap_us)).collect();
    text.push_str(&times.join(" "));
    if b.pulses.len() > MAX_BURST_PULSES {
        text.push_str(" and more");
    }
    InspectPopup::text("OOK Frame", &text)
}

fn size_label(bytes: u64) -> String {
    if bytes < 1_024 {
        format!("{bytes} B")
    } else {
        format!("{:.1} KB", bytes as f64 / 1_024.0)
    }
}

pub struct Model {
    pub popup: Option<InspectPopup>,
    pub stack: ViewStack<View>,
    pub demo: bool,
    pub preflight: PreflightCheck,
    /// A `Retry` is in flight. More presses do nothing until its answer is here.
    pub probing: bool,
    pub running: bool,
    /// Whether the spectrum was live before the packet list took over the radio.
    sweep_was_live: bool,
    pub passive: bool,
    pub band: BandPreset,
    pub preset: FifoPreset,
    pub last_fsk_preset: FifoPreset,
    pub squelch_dbm: i16,
    pub live_dbm: Vec<i16>,
    pub peak_dbm: Vec<i16>,
    pub peak_freq_hz: u32,
    pub peak_hold_dbm: i16,
    pub packets: Vec<FifoPacket>,
    pub selected_packet: Option<FifoPacket>,
    pub ook_bursts: Vec<OokBurst>,
    pub selected_ook: Option<OokBurst>,
    /// Lists every burst, also those that look like receiver noise.
    pub ook_raw_all: bool,
    pub ook_noise_count: u32,
    pub qr_from_ook: bool,
    pub qr_frame_idx: usize,
    pub interlock: TxInterlock,
    /// It is sent as soon as its antenna is confirmed.
    pub pending_replay: Option<Capture>,
    pub transmitting: bool,
    pub saved_files: Vec<SavedFile>,
    pub saved_items: Vec<Capture>,
    pub saved_nav: ListNav,
    pub items_nav: ListNav,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub pkt_nav: ListNav,
    pub ook_nav: ListNav,
    pub detail_nav: ListNav,
    pub ook_detail_nav: ListNav,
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
        adv_nav.set_len(ADV_ROWS);
        let mut tx_nav = ListNav::detail();
        tx_nav.set_len(4);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(8);
        let root = if preflight.ready {
            View::BandActivity
        } else {
            View::Preflight
        };
        let mut model = Self {
            popup: None,
            stack: ViewStack::new(root),
            demo,
            preflight,
            probing: false,
            running: false,
            sweep_was_live: false,
            passive,
            band,
            preset: FifoPreset::default(),
            last_fsk_preset: FifoPreset::default(),
            squelch_dbm: DEFAULT_SQUELCH_DBM,
            live_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_dbm: vec![RSSI_MIN_DBM; SWEEP_BINS],
            peak_freq_hz: band.center_hz(),
            peak_hold_dbm: RSSI_MIN_DBM,
            packets: Vec::new(),
            selected_packet: None,
            ook_bursts: Vec::new(),
            selected_ook: None,
            ook_raw_all: false,
            ook_noise_count: 0,
            qr_from_ook: false,
            qr_frame_idx: 0,
            interlock: TxInterlock::new(),
            pending_replay: None,
            transmitting: false,
            saved_files: Vec::new(),
            saved_items: Vec::new(),
            saved_nav: ListNav::table(),
            items_nav: ListNav::table(),
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav: ListNav::detail(),
            pkt_nav: ListNav::table(),
            ook_nav: ListNav::table(),
            detail_nav: ListNav::detail(),
            ook_detail_nav: ListNav::detail(),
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
            self.pending_replay = None;
            self.popup = None;
        }
    }

    pub fn show_saved(&mut self, files: Vec<SavedFile>) {
        self.saved_nav.set_len(files.len());
        self.saved_nav.select(0);
        self.saved_files = files;
        self.stack.push(View::Saved);
    }

    pub fn show_loaded(&mut self, found: Result<Vec<Capture>, String>) {
        match found {
            Ok(mut items) if items.len() == 1 => self.open_capture(items.remove(0)),
            Ok(items) => {
                self.items_nav.set_len(items.len());
                self.items_nav.select(0);
                self.saved_items = items;
                self.stack.push(View::SavedItems);
            }
            Err(why) => {
                self.toast = fit_px(&why, TOAST_PX);
                self.push_log(why);
            }
        }
    }

    fn open_capture(&mut self, capture: Capture) {
        match capture {
            Capture::Frame(p) => {
                self.selected_packet = Some(p);
                self.detail_nav.set_len(5);
                self.detail_nav.select(0);
                self.stack.push(View::PacketDetail);
            }
            Capture::Burst(b) => {
                self.selected_ook = Some(*b);
                self.ook_detail_nav.set_len(6);
                self.ook_detail_nav.select(0);
                self.stack.push(View::OokDetail);
            }
        }
    }

    fn open_one(&self) -> Option<Capture> {
        match self.stack.current() {
            View::PacketDetail => self.selected_packet.clone().map(Capture::Frame),
            View::OokDetail => self.selected_ook.clone().map(|b| Capture::Burst(Box::new(b))),
            _ => None,
        }
    }

    fn already_saved(&mut self) -> bool {
        let from_file = self.stack.contains(View::Saved);
        if from_file {
            self.toast = "It is a saved file".into();
        }
        from_file
    }

    /// Sends the open capture once, or asks for its antenna first.
    fn request_replay(&mut self) -> Vec<Effect> {
        let Some(capture) = self.open_one() else {
            return Vec::new();
        };
        if self.passive {
            self.toast = "Locked by Passive".into();
        } else if let Err(why) = capture.sendable() {
            self.toast = why.into();
        } else if !self.transmitting {
            if self.interlock.is_armed_for(capture.antenna()) {
                return vec![Effect::Replay(capture)];
            }
            self.pending_replay = Some(capture);
            self.tx_nav.select(0);
            self.stack.push(View::TxConfirm);
        }
        Vec::new()
    }

    fn replay_key(&self) -> Softkey {
        if self.passive {
            Softkey::probe("Replay", true)
        } else {
            let ready = self.open_one().is_some_and(|c| c.sendable().is_ok());
            Softkey::new("Replay").enabled(ready && !self.transmitting)
        }
    }

    /// The antenna that the TX view asks for.
    fn wanted_antenna(&self) -> &'static str {
        self.pending_replay
            .as_ref()
            .map_or_else(|| self.band.antenna_label(), Capture::antenna)
    }

    fn hub_target(&self) -> Option<Target> {
        let (value, label) = if self.qr_from_ook {
            let b = self.selected_ook.as_ref()?;
            let label = b.rtl433.as_ref().map_or_else(
                || {
                    format!(
                        "{} Te {}us {}p",
                        b.profile.encoding.label(),
                        b.profile.te_us,
                        b.profile.pulse_count
                    )
                },
                Rtl433Decode::telemetry_summary,
            );
            let value =
                format!("{} {} {}", format_mhz(b.freq_hz), b.rssi_label(), b.row_title());
            (value, label)
        } else {
            let p = self.selected_packet.as_ref()?;
            let value =
                format!("{} {}dBm {}", format_mhz(p.freq_hz), p.rssi_dbm, p.hex_preview());
            (value, p.ascii_preview())
        };
        Some(Target::new(Kind::Serial, value, APP, label))
    }

    fn inspect_advanced(&self) -> Option<InspectPopup> {
        if self.adv_nav.sel + 1 != ADV_ROWS {
            return InspectPopup::row(&self.adv_nav, &self.advanced_items());
        }
        if self.preset.is_ook() {
            self.last_burst().map(inspect_burst)
        } else {
            self.last_packet().map(inspect_packet)
        }
    }

    fn last_burst(&self) -> Option<&OokBurst> {
        self.selected_ook.as_ref().or_else(|| self.ook_bursts.first())
    }

    fn last_packet(&self) -> Option<&FifoPacket> {
        self.selected_packet.as_ref().or_else(|| self.packets.first())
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
        self.pkt_nav.pushed_front(self.packets.len());
    }

    /// Whether the burst belongs in the list. Counts those that do not.
    pub fn admits_ook(&mut self, burst: &OokBurst) -> bool {
        let coherent = burst.is_coherent();
        if !coherent {
            self.ook_noise_count = self.ook_noise_count.saturating_add(1);
        }
        coherent || self.ook_raw_all
    }

    fn nothing_to_save(&self) -> bool {
        if self.preset.is_ook() {
            self.ook_bursts.is_empty()
        } else {
            self.packets.is_empty()
        }
    }

    pub fn record_ook_burst(&mut self, burst: OokBurst) {
        self.push_log(format!(
            "OOK {}dBm Te={}us {}p {}",
            burst.peak_rssi_dbm,
            burst.profile.te_us,
            burst.profile.pulse_count,
            burst.profile.encoding.label()
        ));
        self.ook_bursts.insert(0, burst);
        if self.ook_bursts.len() > MAX_OOK_BURSTS {
            self.ook_bursts.pop();
        }
        self.ook_nav.pushed_front(self.ook_bursts.len());
    }

    pub fn apply_ook_decode(&mut self, burst_id: u64, decoded: Option<Rtl433Decode>) {
        if let Some(d) = &decoded {
            self.push_log(format!("rtl_433: {}", d.header_summary()));
        }
        let from_files = self.saved_items.iter_mut().filter_map(|c| match c {
            Capture::Burst(b) => Some(&mut **b),
            Capture::Frame(_) => None,
        });
        for b in self.ook_bursts.iter_mut().chain(from_files).chain(&mut self.selected_ook) {
            if b.id == burst_id {
                b.decode_pending = false;
                b.rtl433.clone_from(&decoded);
            }
        }
    }

    pub fn ook_wave_view(&self) -> (String, Vec<WaveBar>) {
        let Some(b) = &self.selected_ook else {
            return (String::new(), Vec::new());
        };
        let bars = if b.profile.wave_bars.is_empty() {
            build_wave_bars(&b.pulses, b.profile.te_us)
        } else {
            b.profile.wave_bars.clone()
        };
        let caption = format!(
            "Logic Strip · {} · Te {} us",
            b.profile.encoding.label(),
            b.profile.te_us
        );
        (caption, bars)
    }

    fn ook_gate_label(&self) -> &'static str {
        if self.ook_raw_all {
            "Raw All"
        } else {
            "Filtered"
        }
    }

    fn toggle_ook_mode(&mut self) -> Vec<Effect> {
        if self.preset.is_ook() {
            self.preset = self.last_fsk_preset;
        } else {
            self.last_fsk_preset = self.preset;
            self.preset = FifoPreset::OokAsync;
        }
        self.toast = self.preset.label().into();
        vec![Effect::PresetChanged(self.preset)]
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
        let len = ADV_ROWS + self.logs.len().min(4);
        self.adv_nav.set_len(len);
        self.adv_nav.select(0);
        self.stack.push(View::Advanced);
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            if leaving == View::TxConfirm {
                self.pending_replay = None;
            }
            if leaving == View::Packets {
                self.running = self.sweep_was_live;
                return vec![if self.running {
                    Effect::StartWorker
                } else {
                    Effect::StopWorker
                }];
            }
            Vec::new()
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
        }
    }

    pub fn on_key(&mut self, key: DeckKey) -> Vec<Effect> {
        if InspectPopup::take_key(&mut self.popup, key) {
            return Vec::new();
        }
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
                    self.sweep_was_live = self.running;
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
                DeckKey::Soft(1) => self.toggle_ook_mode(),
                k if self.preset.is_ook() && self.ook_nav.key(k) => Vec::new(),
                k if !self.preset.is_ook() && self.pkt_nav.key(k) => Vec::new(),
                DeckKey::Enter => {
                    if self.preset.is_ook() {
                        if let Some(b) = self.ook_bursts.get(self.ook_nav.sel).cloned() {
                            self.open_capture(Capture::Burst(Box::new(b)));
                        }
                    } else if let Some(p) = self.packets.get(self.pkt_nav.sel).cloned() {
                        self.open_capture(Capture::Frame(p));
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::ListSaved],
                DeckKey::Left => self.set_band(self.band.prev()),
                DeckKey::Right => self.set_band(self.band.next()),
                DeckKey::Soft(4) if self.nothing_to_save() => {
                    self.toast = "Nothing to save yet".into();
                    Vec::new()
                }
                DeckKey::Soft(4) => {
                    if self.preset.is_ook() {
                        if let Some(b) = self.ook_bursts.get(self.ook_nav.sel).cloned() {
                            return vec![Effect::SaveOokBurst(Box::new(b))];
                        }
                    }
                    vec![Effect::SaveSnapshot]
                }
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Saved => match key {
                k if self.saved_nav.key(k) => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => self
                    .saved_files
                    .get(self.saved_nav.sel)
                    .map(|f| Effect::LoadSaved(f.path.clone()))
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
            View::SavedItems => match key {
                k if self.items_nav.key(k) => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if let Some(c) = self.saved_items.get(self.items_nav.sel).cloned() {
                        self.open_capture(c);
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::PacketDetail => match key {
                DeckKey::Enter => {
                    self.popup = self.selected_packet.as_ref().map(inspect_packet);
                    Vec::new()
                }
                DeckKey::Soft(4) if self.already_saved() => Vec::new(),
                DeckKey::Soft(4) => vec![Effect::SaveSnapshot],
                DeckKey::Soft(1) => {
                    if self.selected_packet.is_some() {
                        self.qr_frame_idx = 0;
                        self.qr_from_ook = false;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => self.request_replay(),
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                k if self.detail_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::OokDetail => match key {
                DeckKey::Enter => {
                    self.popup = self.selected_ook.as_ref().map(inspect_burst);
                    Vec::new()
                }
                DeckKey::Soft(4) if self.already_saved() => Vec::new(),
                DeckKey::Soft(4) => {
                    if let Some(b) = self.selected_ook.clone() {
                        vec![Effect::SaveOokBurst(Box::new(b))]
                    } else {
                        Vec::new()
                    }
                }
                DeckKey::Soft(1) => {
                    if self.selected_ook.is_some() {
                        self.qr_frame_idx = 0;
                        self.qr_from_ook = true;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => self.request_replay(),
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                k if self.ook_detail_nav.key(k) => Vec::new(),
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
                DeckKey::Soft(2) => {
                    self.hub_target().map(Effect::PushHub).into_iter().collect()
                }
                DeckKey::Enter | DeckKey::Soft(4) if self.already_saved() => Vec::new(),
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.qr_from_ook {
                        if let Some(b) = self.selected_ook.clone() {
                            return vec![Effect::SaveOokBurst(Box::new(b))];
                        }
                    } else if let Some(pkt) = self.selected_packet.clone() {
                        return vec![Effect::SaveSinglePacket(pkt)];
                    }
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Enter if self.adv_nav.sel > 0 => {
                    self.popup = self.inspect_advanced();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(4) => {
                    self.preset = self.preset.next();
                    if !self.preset.is_ook() {
                        self.last_fsk_preset = self.preset;
                    }
                    self.toast = self.preset.label().into();
                    vec![Effect::PresetChanged(self.preset)]
                }
                DeckKey::Soft(1) => {
                    self.ook_raw_all = !self.ook_raw_all;
                    self.toast = format!("OOK Gate: {}", self.ook_gate_label());
                    Vec::new()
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
                    if let Some(capture) = self.pending_replay.take() {
                        self.interlock.confirm_antenna(capture.antenna());
                        self.stack.pop();
                        return vec![Effect::Replay(capture)];
                    }
                    if self.tx_armed_for_band() {
                        self.interlock.disarm();
                    } else {
                        self.interlock.confirm_antenna(self.band.antenna_label());
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) if self.pending_replay.is_none() => {
                    if self.transmitting {
                        Vec::new()
                    } else if self.tx_armed_for_band() {
                        vec![Effect::SendTestPing(self.band, self.preset)]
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

    /// A replay can arm another band than the one of the receiver.
    fn tx_state_row(&self) -> Kv {
        match self.interlock.state() {
            TxState::Armed { band } => Kv::new("TX State", format!("ARMED {band}")).tone(Tone::Warn),
            TxState::SafeRxOnly => Kv::new("TX State", "SAFE RX ONLY").tone(Tone::Ok),
        }
    }

    fn advanced_items(&self) -> Vec<Kv> {
        let sw = self.band.switch_path();
        let mut items = vec![
            Kv::new("Preset", self.preset.label()).tone(Tone::Accent),
            Kv::new(
                "Squelch",
                format!("{} dBm (Up/Down on graph)", self.squelch_dbm),
            ),
            Kv::new(
                "OOK Gate",
                format!("{} ({} noise)", self.ook_gate_label(), self.ook_noise_count),
            )
            .tone(if self.ook_raw_all {
                Tone::Warn
            } else {
                Tone::Ok
            }),
            Kv::new(
                "RF Path",
                format!(
                    "SW0={} SW1={} (0x{:02X})",
                    u8::from(sw.rf_sw0_gpio14),
                    u8::from(sw.rf_sw1),
                    sw.iocfg2_gdo2
                ),
            ),
            self.tx_state_row(),
            if self.preset.is_ook() {
                let last = self.last_burst().map(OokBurst::row_title);
                Kv::new("Last OOK", last.unwrap_or_else(|| "-".into()))
            } else {
                let last = self.last_packet().map(FifoPacket::hex_preview);
                Kv::new("Last Hex", last.unwrap_or_else(|| "-".into()))
            },
        ];
        for (i, l) in self.logs.iter().rev().take(4).enumerate() {
            items.push(Kv::new(format!("Log {i}"), l.clone()).tone(Tone::Dim));
        }
        items
    }

    fn list_screen(&self, title: &str, chips: Vec<Chip>, table: Table) -> Screen {
        let mut softkeys = vec![Softkey::close(true)];
        softkeys.resize_with(4, Softkey::none);
        softkeys.push(Softkey::new("Open").enabled(!table.rows.is_empty()));
        Screen {
            title: title.into(),
            chips,
            softkeys,
            toast: self.toast.clone(),
            body: Body::Table(table),
            ..Default::default()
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

        let screen = match self.stack.current() {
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
                let is_ook = self.preset.is_ook();
                let mode_key = Softkey::new(if is_ook { "FSK" } else { "OOK" }).active(is_ook);
                let table = if is_ook {
                    Table::windowed(PKT_COLS, &self.ook_nav, |i| burst_row(&self.ook_bursts[i]))
                    .header(format!(
                        "{} OOK Bursts ({})",
                        self.band.antenna_label(),
                        self.ook_bursts.len()
                    ))
                    .badge(266, 44)
                    .empty("Listening for OOK pulses above squelch")
                } else {
                    Table::windowed(PKT_COLS, &self.pkt_nav, |i| packet_row(&self.packets[i]))
                    .header(format!(
                        "{} Packets ({})",
                        self.band.antenna_label(),
                        self.packets.len()
                    ))
                    .badge(270, 40)
                    .empty("No packets heard yet")
                };
                Screen {
                    title: if is_ook { "OOK Pulse" } else { "Packets" }.into(),
                    chips,
                    softkeys: vec![
                        close,
                        mode_key,
                        Softkey::new("Saved"),
                        Softkey::new("Adv"),
                        Softkey::new("Save").enabled(!self.nothing_to_save()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Saved => {
                let place = self.loot.as_ref().map_or("", |l| l.mode.describe());
                let table = Table::windowed(PKT_COLS, &self.saved_nav, |i| {
                    let f = &self.saved_files[i];
                    let sub = format!("{} · {}", f.format.label(), size_label(f.bytes));
                    Row::new([fit_px(&f.name(), 296)]).sub(sub)
                })
                .header(format!("{place} ({})", self.saved_files.len()))
                .empty("No saved captures here");
                self.list_screen("Saved", chips, table)
            }
            View::SavedItems => {
                let table = Table::windowed(PKT_COLS, &self.items_nav, |i| {
                    match &self.saved_items[i] {
                        Capture::Frame(p) => packet_row(p),
                        Capture::Burst(b) => burst_row(b),
                    }
                })
                .header(format!("Captures in this file ({})", self.saved_items.len()))
                .badge(266, 44);
                self.list_screen("Saved", chips, table)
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
                        self.replay_key(),
                        Softkey::new("Adv"),
                        Softkey::new("Save").enabled(!self.stack.contains(View::Saved)),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Packet Summary", &self.detail_nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::OokDetail => {
                let items = self
                    .selected_ook
                    .as_ref()
                    .map(|b| {
                        let proto = if let Some(d) = &b.rtl433 {
                            Kv::new("Protocol", d.header_summary()).tone(Tone::Ok)
                        } else if b.decode_pending {
                            Kv::new("Protocol", "Decoding via rtl_433...").tone(Tone::Accent)
                        } else {
                            Kv::new("Protocol", "Native Pulse Profile").tone(Tone::Dim)
                        };
                        let decoded = if let Some(d) = &b.rtl433 {
                            Kv::new("Decoded", d.telemetry_summary()).tone(Tone::Ok)
                        } else if let Some(fc) = b.profile.fixed_code {
                            Kv::new(
                                "Decoded",
                                format!("{} (x{} repeats)", FixedCode24::hex(fc), fc.repeats),
                            )
                            .tone(Tone::Accent)
                        } else {
                            Kv::new("Decoded", "No rtl_433 match").tone(Tone::Dim)
                        };
                        let fixed = if let Some(fc) = b.profile.fixed_code {
                            Kv::new(
                                "Fixed24",
                                format!("{} · x{} frames", FixedCode24::hex(fc), fc.repeats),
                            )
                            .tone(Tone::Ok)
                        } else {
                            Kv::new("Fixed24", "-").tone(Tone::Dim)
                        };
                        vec![
                            proto,
                            decoded,
                            Kv::new(
                                "Timing",
                                format!(
                                    "Te {} us · {}p · {:.1} ms",
                                    b.profile.te_us, b.profile.pulse_count, b.profile.duration_ms
                                ),
                            ),
                            Kv::new(
                                "Encoding",
                                format!(
                                    "{} (~{} Bd)",
                                    b.profile.encoding.label(),
                                    b.profile.baud_est
                                ),
                            )
                            .tone(Tone::Accent),
                            fixed,
                            Kv::new(
                                "RF",
                                match b.rssi_dbm() {
                                    Some(dbm) => format!(
                                        "{} MHz · {dbm} dBm ({})",
                                        format_mhz(b.freq_hz),
                                        signal_word(dbm)
                                    ),
                                    None => format!("{} MHz", format_mhz(b.freq_hz)),
                                },
                            ),
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "OOK Frame".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(self.selected_ook.is_some()),
                        self.replay_key(),
                        Softkey::new("Adv"),
                        Softkey::new("Save").enabled(!self.stack.contains(View::Saved)),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("OOK Pulse Profile", &self.ook_detail_nav, &items)
                            .key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Qr => {
                let body = if self.qr_from_ook {
                    self.selected_ook
                        .as_ref()
                        .and_then(|b| {
                            let json = b.qr_summary_json();
                            let tag = b
                                .rtl433
                                .as_ref()
                                .map_or_else(|| b.profile.encoding.label(), |d| d.model.as_str());
                            let preview = b.row_title();
                            cz_kit::qr::build_qr_view(
                                "Sub-GHz OOK QR",
                                tag,
                                "subghz_ook.json",
                                &json,
                                self.qr_frame_idx,
                                &preview,
                            )
                            .ok()
                            .map(|(qv, _)| Body::Qr(qv))
                        })
                        .unwrap_or_else(|| {
                            Body::Detail(Detail::windowed(
                                "No OOK Burst",
                                &self.ook_detail_nav,
                                &[],
                            ))
                        })
                } else {
                    self.selected_packet
                        .as_ref()
                        .and_then(|p| {
                            let json = serde_json::to_vec(p).ok()?;
                            let preview = format!(
                                "{}M {}dBm {}",
                                format_mhz(p.freq_hz),
                                p.rssi_dbm,
                                p.hex_preview()
                            );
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
                        .unwrap_or_else(|| {
                            Body::Detail(Detail::windowed("No Packet", &self.detail_nav, &[]))
                        })
                };
                Screen {
                    title: "QR Share".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::none(),
                        Softkey::new("ToHub"),
                        Softkey::none(),
                        Softkey::new("Save").enabled(!self.stack.contains(View::Saved)),
                    ],
                    toast: self.toast.clone(),
                    body,
                    ..Default::default()
                }
            }
            View::Advanced => {
                let items = self.advanced_items();
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("OOK Gate").active(self.ook_raw_all),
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
                let armed = self.pending_replay.is_none() && self.tx_armed_for_band();
                let antenna = self.wanted_antenna();
                let items = vec![
                    Kv::new("Whip", format!("Attach {antenna} antenna")).tone(Tone::Warn),
                    Kv::new(
                        "Passive",
                        if self.passive {
                            "ACTIVE (Locked)"
                        } else {
                            "OFF"
                        },
                    )
                    .tone(if self.passive { Tone::Bad } else { Tone::Ok }),
                    match &self.pending_replay {
                        Some(c) => Kv::new("Replay", format!("Once: {}", c.summary()))
                            .tone(Tone::Accent),
                        None => self.tx_state_row(),
                    },
                    Kv::new("Warning", "Never TX without a matched RP-SMA load"),
                ];
                let arm = if self.passive {
                    Softkey::probe("Confirm", true)
                } else if armed {
                    Softkey::new("Disarm").active(true)
                } else {
                    Softkey::new("Confirm")
                };
                let ping = if self.pending_replay.is_some() {
                    Softkey::none()
                } else if self.passive {
                    Softkey::probe("Test Ping", true)
                } else {
                    Softkey::new("Test Ping").enabled(armed && !self.transmitting)
                };
                Screen {
                    title: "TX Safety".into(),
                    chips,
                    softkeys: vec![close, Softkey::none(), ping, Softkey::none(), arm],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed(
                            format!("Match Whip: {antenna}"),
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
                    Kv::new("Enter", "Shows an open frame or a log line in full"),
                    Kv::new("Saved", "[6] in Packets opens your files"),
                    Kv::new("Replay", "[6] on a frame sends it once"),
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
        };
        let listens = self.running && matches!(self.view(), View::BandActivity | View::Packets);
        screen.with_popup(&self.popup).keep_awake(listens)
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
        assert_eq!(eff, vec![Effect::StopWorker], "it was paused before");
        assert!(!m.running);

        m.on_key(DeckKey::Soft(4));
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.on_key(DeckKey::Soft(0)), vec![Effect::StartWorker]);
        assert!(m.running);
        assert_eq!(m.on_key(DeckKey::Soft(0)), vec![Effect::Quit]);
    }

    #[test]
    fn an_empty_list_has_nothing_to_save_and_new_items_keep_the_cursor() {
        let ready = PreflightCheck::ok(ExpectedHardware::Cc1101Subghz);
        let mut m = Model::new(false, ready, false, None);
        m.on_key(DeckKey::Soft(1));
        for _ in 0..2 {
            assert!(!m.render().softkeys[4].enabled);
            assert!(m.on_key(DeckKey::Soft(4)).is_empty());
            assert_eq!(m.toast, "Nothing to save yet");
            m.on_key(DeckKey::Soft(1));
        }
        for p in crate::mock_packets(m.band, m.preset) {
            m.record_packet(p);
        }
        assert!(m.render().softkeys[4].enabled);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::SaveSnapshot]);

        m.on_key(DeckKey::Down);
        let held = m.packets[m.pkt_nav.sel].payload_hex.clone();
        let more = crate::mock_packets(m.band, m.preset).remove(1);
        m.record_packet(more.clone());
        assert_eq!(m.packets[m.pkt_nav.sel].payload_hex, held);
        m.pkt_nav.select(0);
        m.record_packet(more);
        assert_eq!(m.pkt_nav.sel, 0);
    }

    #[test]
    fn noise_bursts_are_listed_only_on_request() {
        let ready = PreflightCheck::ok(ExpectedHardware::Cc1101Subghz);
        let mut m = Model::new(false, ready, false, None);
        let noise = OokBurst::from_pulses(
            m.band,
            m.band.center_hz(),
            -70,
            [(61, 900), (2_300, 75), (140, 410), (55, 3_100)]
                .map(|(mark_us, gap_us)| crate::PulsePair { mark_us, gap_us })
                .repeat(2),
            String::new(),
        );
        let remote = crate::ook::demo_ook_bursts(m.band).remove(0);
        assert!(m.admits_ook(&remote));
        assert!(!m.admits_ook(&noise));

        m.on_key(DeckKey::Soft(3));
        assert!(m.render().text().contains("Filtered (1 noise)"));
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.toast, "OOK Gate: Raw All");
        assert!(m.admits_ook(&noise));
    }

    fn listening() -> Model {
        let ready = PreflightCheck::ok(ExpectedHardware::Cc1101Subghz);
        let mut m = Model::new(false, ready, false, None);
        for p in crate::mock_packets(m.band, m.preset) {
            m.record_packet(p);
        }
        for b in crate::ook::demo_ook_bursts(m.band) {
            m.record_ook_burst(b);
        }
        m.on_key(DeckKey::Soft(1));
        m
    }

    fn popup_text(m: &Model) -> String {
        let popup = m.popup.as_ref().unwrap();
        assert!(m.render().text().contains(&format!("[{} 1-", popup.title)));
        popup.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn only_a_live_view_keeps_the_panel_lit() {
        let mut m = listening();
        assert!(m.view() == View::Packets && m.render().keep_awake);
        m.on_key(DeckKey::Enter);
        assert!(!m.render().keep_awake, "{:?} stands still", m.view());
        m.on_key(DeckKey::Back);
        m.on_key(DeckKey::Back);
        assert!(m.view() == View::BandActivity && !m.render().keep_awake, "a paused sweep");
        m.on_key(DeckKey::Soft(4));
        assert!(m.running && m.render().keep_awake);
    }

    #[test]
    fn a_replay_asks_for_the_antenna_and_is_then_sent_once() {
        let mut m = listening();
        m.on_key(DeckKey::Enter);
        let frame = Capture::Frame(m.packets[0].clone());
        assert!(m.render().softkeys[2].label == "Replay" && m.render().softkeys[2].usable());
        assert!(m.on_key(DeckKey::Soft(2)).is_empty());
        let ask = m.render();
        assert!(ask.text().contains("Replay: Once: 8 bytes at 433.92 MHz"), "{}", ask.text());
        assert_eq!((m.view(), ask.softkeys[2].label.as_str()), (View::TxConfirm, ""));

        // The way back drops it, and arming later sends nothing.
        m.on_key(DeckKey::Back);
        assert!(m.view() == View::PacketDetail && m.pending_replay.is_none());
        m.on_key(DeckKey::Soft(3));
        m.on_key(DeckKey::Soft(2));
        assert!(m.render().softkeys[2].label == "Test Ping" && !m.render().softkeys[2].usable());
        assert!(m.on_key(DeckKey::Soft(4)).is_empty() && m.tx_armed_for_band());
        assert!(m.on_key(DeckKey::Soft(4)).is_empty() && !m.tx_armed_for_band());
        m.on_key(DeckKey::Back);
        m.on_key(DeckKey::Back);

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::Replay(frame.clone())]);
        assert!(m.view() == View::PacketDetail && m.pending_replay.is_none());
        m.transmitting = true;
        assert!(!m.render().softkeys[2].usable() && m.on_key(DeckKey::Soft(2)).is_empty());
        assert_eq!(m.view(), View::PacketDetail);
        m.transmitting = false;
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::Replay(frame)], "it is armed now");

        m.passive = true;
        assert!(m.render().softkeys[2].locked && m.on_key(DeckKey::Soft(2)).is_empty());
        assert_eq!(m.toast, "Locked by Passive");
    }

    #[test]
    fn a_capture_of_another_band_needs_the_antenna_of_that_band() {
        let mut m = listening();
        m.interlock.confirm_antenna(m.band.antenna_label());
        let mut burst = crate::ook::demo_ook_bursts(BandPreset::Mhz315).remove(1);
        m.show_loaded(Ok(vec![Capture::Burst(Box::new(burst.clone()))]));
        assert_eq!(m.view(), View::OokDetail);
        assert!(m.on_key(DeckKey::Soft(2)).is_empty());
        assert!(m.render().text().contains("Attach 315 MHz antenna"));

        // Passive can come on while the question is open.
        m.passive = true;
        assert!(m.on_key(DeckKey::Enter).is_empty() && m.pending_replay.is_some());
        m.passive = false;
        assert!(matches!(m.on_key(DeckKey::Enter)[..], [Effect::Replay(Capture::Burst(_))]));
        assert!(m.interlock.is_armed_for("315 MHz") && !m.tx_armed_for_band());
        assert_eq!(m.band, BandPreset::Mhz433, "the receiver stays where it was");
        m.on_key(DeckKey::Soft(3));
        assert!(m.render().text().contains("ARMED 315 MHz"));
        m.on_key(DeckKey::Back);

        burst.freq_hz = 370_000_000;
        m.show_loaded(Ok(vec![Capture::Burst(Box::new(burst))]));
        assert!(!m.render().softkeys[2].usable() && m.on_key(DeckKey::Soft(2)).is_empty());
        assert_eq!(m.toast, "Outside the CC1101 bands");
        let fits = |toast: &str| cz_kit::geometry::fit_title_px(toast, TOAST_PX) == toast;
        assert!(fits(&m.toast) && fits("Replayed 2048 pulses") && fits("Stopped by Passive"));
    }

    #[test]
    fn a_lost_radio_drops_a_waiting_replay() {
        let mut m = listening();
        m.on_key(DeckKey::Enter);
        m.on_key(DeckKey::Soft(2));
        assert!(m.pending_replay.is_some());
        m.set_preflight(PreflightCheck::default());
        assert!(m.view() == View::Preflight && m.pending_replay.is_none());
    }

    #[test]
    fn saved_files_open_as_one_capture_or_as_a_list() {
        let mut m = listening();
        assert_eq!(m.on_key(DeckKey::Right), vec![Effect::BandChanged(BandPreset::Mhz868)]);
        assert_eq!(m.on_key(DeckKey::Left), vec![Effect::BandChanged(BandPreset::Mhz433)]);
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::ListSaved]);
        m.show_saved(Vec::new());
        assert!(m.render().text().contains("No saved captures here"));
        assert!(!m.render().softkeys[4].usable() && m.on_key(DeckKey::Enter).is_empty());

        m.show_loaded(Err("Only RAW .sub files work".into()));
        assert_eq!((m.view(), m.toast.as_str()), (View::Saved, "Only RAW .sub files work"));

        let all: Vec<_> = crate::mock_packets(BandPreset::Mhz915, FifoPreset::Fsk2_100k)
            .into_iter()
            .map(Capture::Frame)
            .chain(m.ook_bursts.iter().cloned().map(|b| Capture::Burst(Box::new(b))))
            .collect();
        m.show_loaded(Ok(all.clone()));
        assert_eq!((m.view(), m.items_nav.len), (View::SavedItems, all.len()));
        for (i, capture) in all.iter().enumerate() {
            m.items_nav.select(i);
            m.on_key(DeckKey::Enter);
            assert_eq!(m.open_one().as_ref(), Some(capture));
            assert!(!m.render().softkeys[4].usable() && m.on_key(DeckKey::Soft(4)).is_empty());
            assert_eq!(m.toast, "It is a saved file");
            m.on_key(DeckKey::Back);
        }

        // A decode that comes late is in the list and in the open view.
        m.on_key(DeckKey::Enter);
        let Some(Capture::Burst(b)) = m.open_one() else { panic!() };
        let decode = Rtl433Decode { model: "Nexus-TH".into(), ..Default::default() };
        m.apply_ook_decode(b.id, Some(decode));
        assert!(m.render().text().contains("Nexus-TH"));
        m.on_key(DeckKey::Back);
        assert!(m.render().text().contains("Nexus-TH"));
    }

    #[test]
    fn enter_shows_frames_pulses_and_log_lines_in_full() {
        let mut m = listening();
        m.packets[0].payload = (0..61).collect();
        m.on_key(DeckKey::Enter);
        assert!(m.on_key(DeckKey::Enter).is_empty(), "nothing is saved");
        let text = popup_text(&m);
        assert!(text.contains("433.920 MHz, GFSK 38k") && text.contains("Payload: 61 bytes"));
        assert!(text.contains("038: 38 39 3A 3B 3C"), "{text}");
        assert!(m.on_key(DeckKey::Soft(2)).is_empty() && m.view() == View::PacketDetail);
        m.on_key(DeckKey::Enter);

        m.on_key(DeckKey::Soft(3));
        m.on_key(DeckKey::Enter);
        assert!(m.popup.is_none(), "the first row still changes the preset");
        m.on_key(DeckKey::Soft(4));
        let why = format!("open err: {}", "no CC1101 answered on /dev/spidev0.1 ".repeat(4));
        m.push_log(why.clone());
        m.adv_nav.select(ADV_ROWS);
        m.on_key(DeckKey::Enter);
        assert_eq!(popup_text(&m), why.trim_end());
        m.on_key(DeckKey::Esc);

        let json = r#"{"model":"Nexus-TH","id":42,"temperature_C":21.5,"extra":"0xBEEF"}"#;
        let decoded = crate::ook::parse_rtl433_json_lines(json);
        m.apply_ook_decode(m.ook_bursts[0].id, decoded);
        m.preset = FifoPreset::OokAsync;
        m.adv_nav.select(ADV_ROWS - 1);
        m.on_key(DeckKey::Enter);
        let text = popup_text(&m);
        assert!(text.contains("0xBEEF"), "{text}");
        let p = m.ook_bursts[0].pulses[0];
        assert!(text.contains(&format!("in us: +{} -{} +", p.mark_us, p.gap_us)), "{text}");
    }

    #[test]
    fn ook_mode_toggles_decodes_renders_wave_and_qr() {
        let mut m = Model::new(
            true,
            PreflightCheck::ok(ExpectedHardware::Cc1101Subghz),
            false,
            None,
        );
        for b in crate::ook::demo_ook_bursts(m.band).into_iter().rev() {
            m.record_ook_burst(b);
        }
        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Packets);
        let eff = m.on_key(DeckKey::Soft(1));
        assert_eq!(eff, vec![Effect::PresetChanged(FifoPreset::OokAsync)]);
        assert!(m.preset.is_ook());

        let first_id = m.ook_bursts[0].id;
        m.apply_ook_decode(
            first_id,
            Some(Rtl433Decode {
                model: "Nexus-TH".into(),
                id: Some("42".into()),
                channel: Some("1".into()),
                battery_ok: Some(true),
                temperature_c: Some(21.5),
                humidity: Some(58.0),
                ..Default::default()
            }),
        );
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::OokDetail);
        let detail_txt = m.render().text();
        assert!(detail_txt.contains("Nexus-TH"), "{detail_txt}");
        assert!(detail_txt.contains("21.5 C"), "{detail_txt}");
        let (caption, bars) = m.ook_wave_view();
        assert!(caption.contains("Logic Strip"), "{caption}");
        assert!(!bars.is_empty());

        m.on_key(DeckKey::Soft(1));
        assert_eq!(m.view(), View::Qr);
        assert!(m.render().qr().is_some());
    }
}
