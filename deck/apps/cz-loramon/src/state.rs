use std::collections::VecDeque;

use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::{PreflightCheck, TxInterlock};
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Detail, InspectPopup, Screen};

use crate::decoder::{FrameKind, LoraPacket};
use crate::sx1262::{
    HopPlan, RadioConfig, BW_PRESETS_KHZ, FREQ_PRESETS_MHZ, SF_PRESETS, SYNC_PRESETS,
};

pub const APP: &str = "cz-loramon";
pub const TITLE: &str = "LoRa Inspector";
pub const MAX_FRAMES: usize = 128;
pub const MAX_SPARK: usize = 48;
pub const MAX_LOG_LINES: usize = 200;
const STREAM_ROWS: usize = 3;
/// The rows of the Advanced view above those of the open packet.
const TUNING_ROWS: usize = 7;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    Stream,
    FrameDetail,
    Qr,
    Advanced,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Preset {
    Meshtastic,
    MeshCoreUs,
    MeshCoreEu,
    MeshUsHop,
    MeshEuHop,
    Lorawan,
    LorawanUsHop,
    LorawanEuHop,
    PingTest,
}

impl Preset {
    pub const ALL: &[Self] = &[
        Self::Meshtastic,
        Self::MeshCoreUs,
        Self::MeshCoreEu,
        Self::MeshUsHop,
        Self::MeshEuHop,
        Self::Lorawan,
        Self::LorawanUsHop,
        Self::LorawanEuHop,
        Self::PingTest,
    ];

    pub fn next(self, delta: i32) -> Self {
        let at = Self::ALL.iter().position(|p| *p == self).unwrap_or(0) as i32;
        Self::ALL[(at + delta).rem_euclid(Self::ALL.len() as i32) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Meshtastic => "Meshtastic Band",
            Self::MeshCoreUs => "MeshCore US",
            Self::MeshCoreEu => "MeshCore EU Narrow",
            Self::MeshUsHop => "Meshtastic US Hop",
            Self::MeshEuHop => "Meshtastic EU Hop",
            Self::Lorawan => "LoRaWAN Public",
            Self::LorawanUsHop => "LoRaWAN US915 Hop",
            Self::LorawanEuHop => "LoRaWAN EU868 Hop",
            Self::PingTest => "Link Ping Test",
        }
    }

    pub fn hop_plan(self) -> HopPlan {
        match self {
            Self::MeshUsHop => HopPlan::MeshUs915,
            Self::MeshEuHop => HopPlan::MeshEu868,
            Self::LorawanUsHop => HopPlan::Us915Fsb2,
            Self::LorawanEuHop => HopPlan::Eu868Multi,
            _ => HopPlan::Off,
        }
    }

    pub fn config(self) -> RadioConfig {
        if let Some(base) = self.hop_plan().base_config() {
            return base;
        }
        match self {
            Self::Meshtastic => RadioConfig {
                freq_mhz: 906.875,
                sf: 11,
                bw_khz: 250.0,
                sync_word: 0x2B,
            },
            Self::MeshCoreUs => RadioConfig {
                freq_mhz: 910.525,
                sf: 8,
                bw_khz: 62.5,
                sync_word: 0x12,
            },
            Self::MeshCoreEu => RadioConfig {
                freq_mhz: 869.618,
                sf: 8,
                bw_khz: 62.5,
                sync_word: 0x12,
            },
            Self::Lorawan => RadioConfig {
                freq_mhz: 903.9,
                sf: 7,
                bw_khz: 125.0,
                sync_word: 0x34,
            },
            _ => RadioConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    /// Stops `meshtasticd` and starts it again when the app ends.
    Takeover,
    /// Stops `meshtasticd` and leaves it stopped.
    StopMesh,
    EnterDemo,
    StartRx,
    StopRx,
    Reconfigure(RadioConfig),
    SendPing(RadioConfig),
    SaveLoot,
    SaveSingleFrame(LoraPacket),
    PushHub(Target),
}

#[derive(Clone, Debug)]
pub struct MonitorRowData {
    pub tag: String,
    pub summary: String,
    pub meta: String,
    pub tone: i32,
}

#[derive(Clone, Debug)]
pub struct MonitorViewData {
    pub kpi_left: String,
    pub kpi_right: String,
    pub kpi_tone: i32,
    pub rows: Vec<MonitorRowData>,
    pub selected_row: i32,
    pub spark_pct: Vec<f32>,
    pub spark_good: Vec<bool>,
    pub spark_left: String,
    pub spark_right: String,
}

pub fn plain_frame_label(kind: FrameKind) -> &'static str {
    match kind {
        FrameKind::JoinRequest => "LoRaWAN Join",
        FrameKind::JoinAccept => "Join Reply",
        FrameKind::UnconfDataUp | FrameKind::ConfDataUp => "LoRaWAN Data",
        FrameKind::UnconfDataDown | FrameKind::ConfDataDown => "Gateway Data",
        FrameKind::MeshCore => "MeshCore",
        FrameKind::MeshRaw => "Mesh Frame",
        FrameKind::Proprietary => "Vendor Frame",
        FrameKind::RawLora => "Raw Signal",
    }
}

pub fn plain_frame_summary(pkt: &LoraPacket) -> String {
    match pkt.decoded.kind {
        FrameKind::JoinRequest => "Device requesting join".into(),
        FrameKind::JoinAccept => "Encrypted join reply".into(),
        FrameKind::UnconfDataUp | FrameKind::ConfDataUp => "Sensor upload packet".into(),
        FrameKind::UnconfDataDown | FrameKind::ConfDataDown => "Downlink control packet".into(),
        FrameKind::MeshCore => pkt.decoded.summary.clone(),
        FrameKind::MeshRaw => format!("{} byte mesh broadcast", pkt.payload.len()),
        FrameKind::Proprietary => format!("{} byte vendor frame", pkt.payload.len()),
        FrameKind::RawLora => format!("{} byte radio packet", pkt.payload.len()),
    }
}

fn inspect_frame(p: &LoraPacket) -> InspectPopup {
    let mut text = format!(
        "{}\nSignal: {} dBm, SNR {:+.1} dB\nCRC: {}\nRadio: {:.3} MHz, SF{}, {} kHz, sync 0x{:02X}\n",
        p.decoded.summary,
        p.rssi_dbm,
        p.snr_db,
        if p.crc_ok { "ok" } else { "wrong" },
        p.freq_mhz,
        p.sf,
        p.bw_khz,
        p.sync_word,
    );
    for (key, value) in &p.decoded.fields {
        text.push_str(&format!("{key}: {value}\n"));
    }
    text.push_str(&format!("Payload: {} bytes", p.payload.len()));
    InspectPopup::text(plain_frame_label(p.decoded.kind), &text).and_bytes(&p.payload, &[])
}

pub fn signal_word(rssi_dbm: i16) -> &'static str {
    if rssi_dbm >= -75 {
        "Strong"
    } else if rssi_dbm >= -95 {
        "Fair"
    } else {
        "Weak"
    }
}

pub struct Model {
    pub popup: Option<InspectPopup>,
    /// `meshtasticd` is stopped only for as long as this app runs.
    pub mesh_paused: bool,
    pub stack: ViewStack<View>,
    pub preset: Preset,
    pub demo: bool,
    pub preflight: PreflightCheck,
    pub running: bool,
    pub passive: bool,
    pub cfg: RadioConfig,
    pub hop: HopPlan,
    pub frames: Vec<LoraPacket>,
    pub selected_frame: usize,
    /// The packet of the open detail, QR and Advanced views. New arrivals do not touch it.
    pub inspected: Option<LoraPacket>,
    pub qr_frame_idx: usize,
    pub spark_rssi: VecDeque<i16>,
    pub spark_snr: VecDeque<f32>,
    pub last_rssi: i16,
    pub last_snr: f32,
    pub interlock: TxInterlock,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub detail_nav: ListNav,
    pub adv_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        demo: bool,
        passive: bool,
        preflight: PreflightCheck,
        loot: Option<LootDir>,
    ) -> Self {
        let mut help_nav = ListNav::detail();
        help_nav.set_len(6);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let root = if preflight.ready {
            View::Stream
        } else {
            View::Preflight
        };
        let mut model = Self {
            popup: None,
            mesh_paused: false,
            stack: ViewStack::new(root),
            preset: Preset::Meshtastic,
            demo,
            preflight,
            running: false,
            passive,
            cfg: Preset::Meshtastic.config(),
            hop: HopPlan::Off,
            frames: Vec::new(),
            selected_frame: 0,
            inspected: None,
            qr_frame_idx: 0,
            spark_rssi: VecDeque::with_capacity(MAX_SPARK),
            spark_snr: VecDeque::with_capacity(MAX_SPARK),
            last_rssi: -120,
            last_snr: 0.0,
            interlock: TxInterlock::new(),
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav: ListNav::detail(),
            detail_nav: ListNav::detail(),
            adv_nav,
            help_nav,
        };
        model.pre_nav.set_len(model.preflight_items().len());
        model
    }

    fn preflight_items(&self) -> Vec<Kv> {
        let check = &self.preflight;
        let mut items = vec![
            Kv::new("Required", check.expected.clone()).tone(Tone::Accent),
            Kv::new("Detected", check.detected.clone()).tone(Tone::Warn),
        ];
        if check.can_pause_mesh {
            let takeover = if self.passive {
                "Stays off on exit (Passive is on)"
            } else {
                "Resumes on exit unless Passive is on"
            };
            items.push(Kv::new("Takeover", takeover).tone(Tone::Ok));
            items.push(Kv::new("StopMesh", "Mesh stays off after you leave"));
        } else {
            items.push(Kv::new("Next Step", check.fix_hint.clone()));
        }
        items
    }

    /// `takeover` is false for a stop that lasts.
    pub fn mesh_stopped(&mut self, takeover: bool) {
        self.mesh_paused = takeover;
        let state = if takeover { "paused" } else { "stopped" };
        self.toast = format!("meshtasticd {state}");
        self.push_log(format!("{state} meshtasticd.service"));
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

    fn storage_row(&self) -> Kv {
        match self.loot.as_ref().map(|l| l.mode) {
            Some(StorageMode::Vault) => {
                Kv::new("Storage", StorageMode::Vault.describe()).tone(Tone::Ok)
            }
            Some(mode) => Kv::new("Storage", mode.describe()).tone(Tone::Dim),
            None => Kv::new("Storage", "Not available").tone(Tone::Warn),
        }
    }

    pub fn tx_armed(&self) -> bool {
        self.hop == HopPlan::Off
            && !self.passive
            && self.interlock.is_armed_for("868/915 MHz")
    }

    pub fn set_hop_plan(&mut self, plan: HopPlan) {
        self.hop = plan;
        if plan != HopPlan::Off {
            self.interlock.disarm();
            if let Some(base) = plan.base_config() {
                self.cfg = base;
            }
        }
        self.match_preset();
    }

    /// Names what the radio is set to, also when a person set it value by value.
    fn match_preset(&mut self) {
        let same = |p: &&Preset| p.config() == self.cfg && p.hop_plan() == self.hop;
        if let Some(preset) = Preset::ALL.iter().find(same) {
            self.preset = *preset;
        }
    }

    pub fn mode_label(&self) -> &'static str {
        if self.preset.config() == self.cfg && self.preset.hop_plan() == self.hop {
            self.preset.label()
        } else {
            "Custom Tuning"
        }
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        self.pre_nav.set_len(self.preflight_items().len());
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack.replace_in_place(View::Preflight, View::Stream);
        } else if !self.preflight.ready && !self.demo && self.stack.current() != View::Help {
            self.stack.reset(View::Preflight);
        }
    }

    pub fn push_log(&mut self, line: impl Into<String>) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line.into());
    }

    pub fn push_spark(&mut self, rssi_dbm: i16, snr_db: f32) {
        self.last_rssi = rssi_dbm;
        self.last_snr = snr_db;
        if self.spark_rssi.len() >= MAX_SPARK {
            self.spark_rssi.pop_front();
            self.spark_snr.pop_front();
        }
        self.spark_rssi.push_back(rssi_dbm);
        self.spark_snr.push_back(snr_db);
    }

    pub fn record_frame(&mut self, pkt: LoraPacket) {
        self.push_spark(pkt.rssi_dbm, pkt.snr_db);
        self.push_log(format!(
            "{} {} {}dBm SNR:{:.1}",
            pkt.decoded.kind.short_tag(),
            pkt.decoded.summary,
            pkt.rssi_dbm,
            pkt.snr_db
        ));
        self.frames.insert(0, pkt);
        if self.frames.len() > MAX_FRAMES {
            self.frames.pop();
        }
        if self.selected_frame > 0 {
            self.selected_frame = (self.selected_frame + 1).min(self.frames.len() - 1);
        }
    }

    fn save_capture(&mut self) -> Vec<Effect> {
        if self.frames.is_empty() {
            self.toast = "No packets to save".into();
            return Vec::new();
        }
        vec![Effect::SaveLoot]
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn move_in_frames(&mut self, key: DeckKey) -> bool {
        let mut nav = ListNav::new(STREAM_ROWS);
        nav.len = self.frames.len();
        nav.sel = self.selected_frame;
        let moved = nav.key(key);
        self.selected_frame = nav.sel;
        moved
    }

    fn open_advanced(&mut self) {
        if self.stack.current() != View::FrameDetail {
            self.inspected = self.frames.get(self.selected_frame).cloned();
        }
        self.adv_nav.set_len(self.advanced_items().len());
        self.adv_nav.select(0);
        self.stack.push(View::Advanced);
    }

    fn cycle_preset(&mut self, delta: i32) -> Vec<Effect> {
        self.preset = self.preset.next(delta);
        self.cfg = self.preset.config();
        self.set_hop_plan(self.preset.hop_plan());
        vec![Effect::Reconfigure(self.cfg)]
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        if self.stack.pop() || !quit_at_root {
            Vec::new()
        } else {
            vec![Effect::Quit]
        }
    }

    fn adjust_cfg(&mut self, delta: i32) -> Vec<Effect> {
        match self.adv_nav.sel {
            0 => {
                self.hop = HopPlan::Off;
                let idx = FREQ_PRESETS_MHZ
                    .iter()
                    .position(|f| (*f - self.cfg.freq_mhz).abs() < 0.05)
                    .unwrap_or(3) as i32;
                let next = (idx + delta).rem_euclid(FREQ_PRESETS_MHZ.len() as i32) as usize;
                self.cfg.freq_mhz = FREQ_PRESETS_MHZ[next];
                self.match_preset();
                vec![Effect::Reconfigure(self.cfg)]
            }
            1 => {
                self.set_hop_plan(self.hop.next(delta));
                self.toast = format!("Hop: {}", self.hop.label());
                vec![Effect::Reconfigure(self.cfg)]
            }
            2 if self.hop.has_own_sf() => {
                self.toast = "Hop plan sets the SF".into();
                Vec::new()
            }
            2 => {
                let idx = SF_PRESETS
                    .iter()
                    .position(|&s| s == self.cfg.sf)
                    .unwrap_or(0) as i32;
                let next = (idx + delta).rem_euclid(SF_PRESETS.len() as i32) as usize;
                self.cfg.sf = SF_PRESETS[next];
                self.match_preset();
                vec![Effect::Reconfigure(self.cfg)]
            }
            3 => {
                let idx = BW_PRESETS_KHZ
                    .iter()
                    .position(|b| (*b - self.cfg.bw_khz).abs() < 1.0)
                    .unwrap_or(1) as i32;
                let next = (idx + delta).rem_euclid(BW_PRESETS_KHZ.len() as i32) as usize;
                self.cfg.bw_khz = BW_PRESETS_KHZ[next];
                self.match_preset();
                vec![Effect::Reconfigure(self.cfg)]
            }
            4 => {
                let idx = SYNC_PRESETS
                    .iter()
                    .position(|(w, _)| *w == self.cfg.sync_word)
                    .unwrap_or(0) as i32;
                let next = (idx + delta).rem_euclid(SYNC_PRESETS.len() as i32) as usize;
                self.cfg.sync_word = SYNC_PRESETS[next].0;
                self.match_preset();
                vec![Effect::Reconfigure(self.cfg)]
            }
            _ => Vec::new(),
        }
    }

    fn inspect_advanced(&self) -> Option<InspectPopup> {
        let items = self.advanced_items();
        let row = items.get(self.adv_nav.sel).filter(|_| self.adv_nav.sel >= TUNING_ROWS)?;
        match (&self.inspected, row.key.as_str()) {
            (Some(p), "Hex" | "ASCII") => {
                Some(InspectPopup::bytes(format!("Payload ({} bytes)", p.payload.len()), &p.payload))
            }
            _ => InspectPopup::row(&self.adv_nav, &items),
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
                DeckKey::Enter | DeckKey::Soft(4) => {
                    if self.preflight.can_pause_mesh {
                        vec![Effect::Takeover]
                    } else {
                        vec![Effect::RetryPreflight]
                    }
                }
                DeckKey::Soft(1) if self.preflight.can_pause_mesh => vec![Effect::StopMesh],
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Stream);
                    vec![Effect::EnterDemo]
                }
                k if self.pre_nav.key(k) => Vec::new(),
                _ => Vec::new(),
            },
            View::Stream => match key {
                k if self.move_in_frames(k) => Vec::new(),
                DeckKey::Left => self.cycle_preset(-1),
                DeckKey::Right | DeckKey::Soft(2) => self.cycle_preset(1),
                DeckKey::Soft(4) if self.running => {
                    self.running = false;
                    vec![Effect::StopRx]
                }
                DeckKey::Soft(4) => {
                    self.running = true;
                    vec![Effect::StartRx]
                }
                DeckKey::Enter => {
                    if let Some(pkt) = self.frames.get(self.selected_frame) {
                        self.inspected = Some(pkt.clone());
                        self.detail_nav.set_len(5);
                        self.detail_nav.select(0);
                        self.stack.push(View::FrameDetail);
                    } else {
                        self.toast = "Waiting for packets".into();
                    }
                    Vec::new()
                }
                DeckKey::Soft(1) => self.save_capture(),
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::FrameDetail => match key {
                DeckKey::Enter => {
                    self.popup = self.inspected.as_ref().map(inspect_frame);
                    Vec::new()
                }
                DeckKey::Soft(4) => self.save_capture(),
                DeckKey::Soft(1) => {
                    if self.inspected.is_some() {
                        self.qr_frame_idx = 0;
                        self.stack.push(View::Qr);
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if let Some(pkt) = &self.inspected {
                        let target = Target::new(
                            Kind::Serial,
                            format!(
                                "{} {} dBm",
                                plain_frame_label(pkt.decoded.kind),
                                pkt.rssi_dbm
                            ),
                            APP,
                            format!("{:.1} MHz", pkt.freq_mhz),
                        );
                        vec![Effect::PushHub(target)]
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
                    if let Some(pkt) = self.inspected.clone() {
                        vec![Effect::SaveSingleFrame(pkt)]
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            },
            View::Advanced => match key {
                DeckKey::Soft(1) => {
                    if self.passive {
                        self.toast = "Locked by Passive".into();
                        return Vec::new();
                    }
                    if self.hop != HopPlan::Off {
                        self.toast = "Turn Hopper off for TX".into();
                        return Vec::new();
                    }
                    if self.tx_armed() {
                        self.interlock.disarm();
                        self.push_log("TX disarmed -> Safe RX");
                    } else {
                        self.interlock.confirm_antenna("868/915 MHz");
                        self.toast = "Antenna confirmed".into();
                        self.push_log("antenna confirmed: 868/915 MHz");
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => {
                    if self.passive {
                        self.toast = "Locked by Passive".into();
                        Vec::new()
                    } else if self.hop != HopPlan::Off {
                        self.toast = "Turn Hopper off for TX".into();
                        Vec::new()
                    } else if self.tx_armed() {
                        vec![Effect::SendPing(self.cfg)]
                    } else {
                        self.toast = "Confirm antenna first".into();
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => {
                    self.set_hop_plan(self.hop.next(1));
                    self.toast = format!("Hop: {}", self.hop.label());
                    vec![Effect::Reconfigure(self.cfg)]
                }
                DeckKey::Soft(4) => self.save_capture(),
                DeckKey::Enter => {
                    self.popup = self.inspect_advanced();
                    Vec::new()
                }
                k if self.adv_nav.key(k) => Vec::new(),
                DeckKey::Left => self.adjust_cfg(-1),
                DeckKey::Right => self.adjust_cfg(1),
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

    pub fn monitor_view(&self) -> MonitorViewData {
        let count = self.frames.len();
        let kpi_left = if !self.running {
            format!("{} · Paused", self.mode_label())
        } else if count == 0 {
            format!("{} · Listening", self.mode_label())
        } else {
            format!("{} · {count} packet(s)", self.mode_label())
        };
        let (kpi_right, kpi_tone) = if self.running {
            ("RX".into(), Tone::Ok as i32)
        } else {
            ("IDLE".into(), Tone::Dim as i32)
        };

        let start = if self.selected_frame >= 3 {
            self.selected_frame - 2
        } else {
            0
        };
        let rows: Vec<MonitorRowData> = self
            .frames
            .iter()
            .skip(start)
            .take(STREAM_ROWS)
            .map(|p| {
                let tone = match p.decoded.kind {
                    FrameKind::JoinRequest | FrameKind::JoinAccept => Tone::Warn,
                    FrameKind::ConfDataUp | FrameKind::ConfDataDown => Tone::Ok,
                    FrameKind::MeshCore | FrameKind::MeshRaw => Tone::Accent,
                    _ => Tone::Fg,
                };
                MonitorRowData {
                    tag: plain_frame_label(p.decoded.kind).into(),
                    summary: fit_px(&plain_frame_summary(p), 142),
                    meta: format!("{} dBm", p.rssi_dbm),
                    tone: tone as i32,
                }
            })
            .collect();
        let selected_row = if self.frames.is_empty() {
            -1
        } else {
            (self.selected_frame - start) as i32
        };

        let spark_pct: Vec<f32> = self
            .spark_rssi
            .iter()
            .map(|&r| ((r + 130) as f32 / 90.0).clamp(0.0, 1.0))
            .collect();
        let spark_good: Vec<bool> = self.spark_snr.iter().map(|&s| s >= 0.0).collect();

        MonitorViewData {
            kpi_left,
            kpi_right,
            kpi_tone,
            rows,
            selected_row,
            spark_pct,
            spark_good,
            spark_left: format!(
                "{} ({} dBm)",
                signal_word(self.last_rssi),
                self.last_rssi
            ),
            spark_right: format!(
                "{} {}",
                self.hop
                    .span_label()
                    .map_or_else(|| format!("{:.3}M", self.cfg.freq_mhz), str::to_string),
                self.cfg.modem_label(self.hop.has_own_sf())
            ),
        }
    }

    fn advanced_items(&self) -> Vec<Kv> {
        let armed = self.tx_armed();
        let mut items = vec![
            Kv::new("Freq", format!("{:.3} MHz  < >", self.cfg.freq_mhz)).tone(Tone::Accent),
            Kv::new("Hopper", format!("{}  < >", self.hop.label())).tone(
                if self.hop != HopPlan::Off {
                    Tone::Ok
                } else {
                    Tone::Dim
                },
            ),
            Kv::new(
                "Spread",
                if self.hop.has_own_sf() {
                    "SF7-11 (hop plan)".into()
                } else {
                    format!("SF{}  < >", self.cfg.sf)
                },
            ),
            Kv::new("BW", format!("{}  < >", self.cfg.bw_label())),
            Kv::new(
                "Sync",
                format!("0x{:02X} ({})  < >", self.cfg.sync_word, self.cfg.sync_label()),
            ),
            Kv::new(
                "Antenna",
                if armed {
                    "Confirmed (868/915 MHz)"
                } else {
                    "Confirm matched RP-SMA"
                },
            )
            .tone(if armed { Tone::Warn } else { Tone::Dim }),
            Kv::new(
                "Passive",
                if self.passive {
                    "Active (TX locked)"
                } else {
                    "Off"
                },
            )
            .tone(if self.passive { Tone::Bad } else { Tone::Ok }),
        ];
        debug_assert_eq!(items.len(), TUNING_ROWS);
        if let Some(p) = &self.inspected {
            for (k, v) in &p.decoded.fields {
                items.push(Kv::new(k.clone(), v.clone()));
            }
            items.push(Kv::new("Hex", p.hex_preview()));
            items.push(Kv::new("ASCII", p.ascii_preview()));
        }
        for (i, l) in self.logs.iter().rev().take(6).enumerate() {
            items.push(Kv::new(format!("Log {i}"), l.clone()).tone(Tone::Dim));
        }
        items
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.mesh_paused {
            chips.push(Chip::new("[MESH PAUSED]", Tone::Warn));
        }
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.hop != HopPlan::Off {
            let n = self.hop.stops().len();
            chips.push(Chip::new(format!("HOP:{n}"), Tone::Accent));
        }
        if self.tx_armed() {
            chips.push(Chip::new("TX:ARM", Tone::Warn));
        }
        if self.passive {
            chips.push(Chip::new("PASSIVE", Tone::Bad));
        }
        chips.push(self.storage_chip());

        let close = Softkey::close(!self.stack.at_root());

        let screen = match self.stack.current() {
            View::Preflight => {
                let items = self.preflight_items();
                let (stop, action) = if self.preflight.can_pause_mesh {
                    (Softkey::new("StopMesh"), "Takeover")
                } else {
                    (Softkey::none(), "Retry")
                };
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        stop,
                        Softkey::new("Demo"),
                        Softkey::none(),
                        Softkey::new(action),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Hardware Check", &self.pre_nav, &items).key_w(68),
                    ),
                    ..Default::default()
                }
            }
            View::Stream => Screen {
                title: "Stream".into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::new("Save").enabled(!self.frames.is_empty()),
                    Softkey::new("Preset"),
                    Softkey::new("Adv"),
                    Softkey::new(if self.running { "Pause" } else { "Listen" }),
                ],
                busy: self.running,
                toast: self.toast.clone(),
                body: Body::Detail(Detail::windowed("Stream", &self.detail_nav, &[])),
                ..Default::default()
            },
            View::FrameDetail => {
                let items = self
                    .inspected
                    .as_ref()
                    .map(|p| {
                        vec![
                            Kv::new("Type", plain_frame_label(p.decoded.kind)).tone(Tone::Accent),
                            Kv::new("Summary", plain_frame_summary(p)),
                            Kv::new(
                                "Signal",
                                format!("{} ({} dBm)", signal_word(p.rssi_dbm), p.rssi_dbm),
                            )
                            .tone(if p.crc_ok {
                                Tone::Ok
                            } else {
                                Tone::Bad
                            }),
                            Kv::new(
                                "Band",
                                format!(
                                    "{:.3} MHz · SF{} · {} kHz",
                                    p.freq_mhz, p.sf, p.bw_khz
                                ),
                            ),
                            self.storage_row(),
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Packet".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("QR").enabled(self.inspected.is_some()),
                        Softkey::new("ToHub"),
                        Softkey::new("Adv"),
                        Softkey::new("Save").enabled(!self.frames.is_empty()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Packet Summary", &self.detail_nav, &items).key_w(60),
                    ),
                    ..Default::default()
                }
            }
            View::Qr => {
                let body = self
                    .inspected
                    .as_ref()
                    .and_then(|p| {
                        let json = serde_json::to_vec(p).ok()?;
                        let preview = format!(
                            "{} {} {}dBm",
                            p.decoded.kind.short_tag(),
                            p.decoded.summary,
                            p.rssi_dbm
                        );
                        cz_kit::qr::build_qr_view(
                            "LoRa Frame QR",
                            p.decoded.kind.short_tag(),
                            "lora_pkt.json",
                            &json,
                            self.qr_frame_idx,
                            &preview,
                        )
                        .ok()
                        .map(|(qv, _)| Body::Qr(qv))
                    })
                    .unwrap_or_else(|| Body::Detail(Detail::windowed("No Frame", &self.detail_nav, &[])));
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
                let armed = self.tx_armed();
                let items = self.advanced_items();
                let mut nav = self.adv_nav;
                nav.set_len(items.len());
                let arm_sk = if self.passive {
                    Softkey::probe("Arm TX", true)
                } else if self.hop != HopPlan::Off {
                    Softkey::disabled("Arm TX")
                } else if armed {
                    Softkey::new("Disarm").active(true)
                } else {
                    Softkey::new("Arm TX")
                };
                let ping_sk = if self.passive {
                    Softkey::probe("Ping", true)
                } else if armed {
                    Softkey::new("Ping")
                } else {
                    Softkey::disabled("Ping")
                };
                let hop_sk = Softkey::new("Hop").active(self.hop != HopPlan::Off);
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        arm_sk,
                        ping_sk,
                        hop_sk,
                        Softkey::new("Save").enabled(!self.frames.is_empty()),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Detail(
                        Detail::windowed("Radio Tuning & Raw Hex", &nav, &items).key_w(58),
                    ),
                    ..Default::default()
                }
            }
            View::Help => {
                let items = vec![
                    Kv::new("What", "Inspect raw LoRa & LoRaWAN frames"),
                    Kv::new("vs Mesh", "Use Mesh for chat; here for raw RF"),
                    Kv::new("Hardware", "Cap LoRa-1262 (attach 868/915 antenna)"),
                    Kv::new("Keys", "Left/Right changes preset or value"),
                    Kv::new("Enter", "Shows a packet or a log line in full"),
                    Kv::new("Safety", "TX stays locked until antenna confirmed"),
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
                        Detail::windowed("LoRa Inspector Quick Help", &self.help_nav, &items)
                            .key_w(68),
                    ),
                    ..Default::default()
                }
            }
        };
        screen.with_popup(&self.popup).keep_awake(self.running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progressive_flow_pause_mesh_and_passive_lock() {
        let mut m = Model::new(
            false,
            false,
            PreflightCheck {
                ready: false,
                expected: "Cap LoRa-1262".into(),
                detected: "Radio held by meshtasticd".into(),
                fix_hint: "Pause meshtasticd".into(),
                can_pause_mesh: true,
                ..Default::default()
            },
            None,
        );
        assert_eq!(m.view(), View::Preflight);
        for (key, effect) in [
            (DeckKey::Enter, Effect::Takeover),
            (DeckKey::Soft(4), Effect::Takeover),
            (DeckKey::Soft(1), Effect::StopMesh),
        ] {
            assert_eq!(m.on_key(key), vec![effect]);
        }

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Stream);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartRx]);
        assert_eq!(m.render().softkeys[4].label, "Pause");
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StopRx]);

        let next = Preset::MeshCoreUs.config();
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::Reconfigure(next)]);
        m.on_key(DeckKey::Left);
        m.on_key(DeckKey::Left);
        assert_eq!(m.preset, Preset::PingTest);
        assert!(!m.monitor_view().kpi_left.contains("0x"));
        assert!(!m.monitor_view().kpi_left.contains("SF"));
        assert_eq!(m.monitor_view().spark_right, "915.000M SF7 BW125 SW:0x12");

        m.on_key(DeckKey::Soft(3));
        assert_eq!(m.view(), View::Advanced);
        assert!(!m.tx_armed());
        m.on_key(DeckKey::Soft(1)); // Arm TX
        assert!(m.tx_armed());
        assert_eq!(m.on_key(DeckKey::Soft(2)), vec![Effect::SendPing(m.cfg)]);

        let mut sm = Model::new(
            true,
            true,
            PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262),
            None,
        );
        sm.on_key(DeckKey::Soft(3));
        sm.on_key(DeckKey::Soft(1));
        assert!(!sm.tx_armed());
        assert!(sm.render().softkeys[1].locked);
    }

    #[test]
    fn every_view_says_that_mesh_is_only_paused() {
        let busy = PreflightCheck {
            can_pause_mesh: true,
            detected: "Radio held by meshtasticd".into(),
            ..Default::default()
        };
        let ready = || PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262);
        let mut m = Model::new(false, false, busy.clone(), None);
        let paused = |m: &Model| m.render().chips.iter().any(|c| c.text == "[MESH PAUSED]");

        let setup = m.render();
        let labels: Vec<_> = setup.softkeys.iter().map(|k| k.label.as_str()).collect();
        assert_eq!(labels, ["Close", "StopMesh", "Demo", "", "Takeover"]);
        assert!(setup
            .text()
            .contains("Takeover: Resumes on exit unless Passive is on"));
        assert!(setup.text().contains("StopMesh: Mesh stays off after you leave"));
        assert!(!paused(&m));

        let passive_setup = Model::new(false, true, busy.clone(), None).render();
        assert!(passive_setup
            .text()
            .contains("Takeover: Stays off on exit (Passive is on)"));

        m.mesh_stopped(true);
        m.set_preflight(ready());
        for p in crate::mock_frames(m.cfg) {
            m.record_frame(p);
        }
        let views = [
            (DeckKey::Enter, View::FrameDetail),
            (DeckKey::Soft(1), View::Qr),
            (DeckKey::Back, View::FrameDetail),
            (DeckKey::Soft(3), View::Advanced),
            (DeckKey::Help, View::Help),
        ];
        assert!(m.view() == View::Stream && paused(&m));
        for (key, view) in views {
            m.on_key(key);
            assert!(m.view() == view && paused(&m), "{view:?}");
        }

        // The service came back on its own, and this time it has to stay off.
        m.on_key(DeckKey::Help);
        m.set_preflight(busy);
        assert_eq!((m.view(), m.pre_nav.len), (View::Preflight, 4));
        m.mesh_stopped(false);
        m.set_preflight(ready());
        assert!(m.view() == View::Stream && !paused(&m));

        let none = PreflightCheck { fix_hint: "Seat Cap".into(), ..Default::default() };
        m.set_preflight(none);
        assert!(m.on_key(DeckKey::Soft(1)).is_empty(), "there is no service to stop");
        assert_eq!(m.on_key(DeckKey::Enter), vec![Effect::RetryPreflight]);
    }

    #[test]
    fn enabling_8_channel_hopper_automatically_disarms_tx_interlock() {
        let mut m = Model::new(
            true,
            false,
            PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262),
            None,
        );
        m.on_key(DeckKey::Soft(3)); // Advanced
        m.on_key(DeckKey::Soft(1)); // Arm TX
        assert!(m.tx_armed());

        let eff = m.on_key(DeckKey::Soft(3)); // [7] Hop
        assert_eq!(m.hop, HopPlan::MeshUs915);
        assert!(!m.tx_armed());
        assert!(!eff.is_empty());
        m.on_key(DeckKey::Soft(1));
        assert!(!m.tx_armed());
        assert!(m.toast.contains("Hopper"));

        for plan in [HopPlan::MeshEu868, HopPlan::Us915Fsb2, HopPlan::Eu868Multi, HopPlan::Off] {
            m.on_key(DeckKey::Soft(3));
            assert_eq!(m.hop, plan);
        }
        m.on_key(DeckKey::Soft(1));
        assert!(m.tx_armed());
    }

    #[test]
    fn listening_keeps_the_panel_lit_and_a_pause_does_not() {
        let ready = PreflightCheck {
            ready: true,
            ..Default::default()
        };
        let mut m = Model::new(false, false, ready, None);
        assert!(!m.render().keep_awake);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StartRx]);
        assert!(m.render().keep_awake);
        assert_eq!(m.on_key(DeckKey::Soft(4)), vec![Effect::StopRx]);
        assert!(!m.render().keep_awake);
    }

    #[test]
    fn the_header_says_what_the_radio_does() {
        use cz_kit::geometry::{fit_title_px, row_px};
        let ready = PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262);
        let mut m = Model::new(true, false, ready, None);
        m.on_key(DeckKey::Soft(3));
        for (plan, name, modem) in [
            (HopPlan::MeshUs915, "Meshtastic US Hop", "SF7-11 BW250 SW:0x2B"),
            (HopPlan::MeshEu868, "Meshtastic EU Hop", "SF7-11 BW250 SW:0x2B"),
            (HopPlan::Us915Fsb2, "LoRaWAN US915 Hop", "SF7 BW125 SW:0x34"),
            (HopPlan::Eu868Multi, "LoRaWAN EU868 Hop", "SF7 BW125 SW:0x34"),
        ] {
            m.on_key(DeckKey::Soft(3));
            assert_eq!((m.hop, m.mode_label()), (plan, name));
            let px = cz_kit::screen::TOAST_PX;
            assert_eq!(fit_title_px(&m.toast, px), m.toast);
            let v = m.monitor_view();
            assert!(v.spark_right.ends_with(modem), "{}", v.spark_right);
        }

        // A changed value keeps the plan, and the name does not pretend.
        m.adv_nav.select(2);
        m.on_key(DeckKey::Right);
        assert_eq!((m.hop, m.cfg.sf), (HopPlan::Eu868Multi, 8));
        assert_eq!(m.mode_label(), "Custom Tuning");
        m.on_key(DeckKey::Left);
        assert_eq!(m.mode_label(), "LoRaWAN EU868 Hop");

        // A mesh plan has the spreading factor of each preset.
        m.set_hop_plan(HopPlan::MeshEu868);
        assert!(m.on_key(DeckKey::Right).is_empty());
        assert_eq!(m.cfg.sf, 11);

        // Both texts share one line, also at their longest.
        for preset in Preset::ALL {
            m.cfg = preset.config();
            m.hop = preset.hop_plan();
            for rssi in [-70, -90, -120] {
                m.last_rssi = rssi;
                let v = m.monitor_view();
                let px = row_px(&v.spark_left) + row_px(&v.spark_right);
                assert!(px <= 300, "{px}: {} {}", v.spark_left, v.spark_right);
            }
        }
    }

    #[test]
    fn enter_shows_the_whole_packet_and_the_whole_log_line() {
        let ready = PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262);
        let mut m = Model::new(false, false, ready, None);
        let mut p = crate::mock_frames(Preset::Meshtastic.config())[0].clone();
        p.payload = (0..=254).collect();
        p.decoded.fields = vec![("From".into(), "!a1b2c3d4".into())];
        m.record_frame(p);
        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::FrameDetail);
        assert!(m.on_key(DeckKey::Enter).is_empty(), "nothing is saved");
        let popup = m.popup.clone().unwrap();
        let lines: Vec<_> = popup.lines.iter().map(|l| l.text.as_str()).collect();
        assert!(lines.contains(&"From: !a1b2c3d4") && lines.contains(&"Payload: 255 bytes"));
        let hex: Vec<_> = popup.lines.iter().filter(|l| !l.cells.is_empty()).collect();
        assert_eq!((hex.len(), &hex[31].text[..8]), (32, "0F8: F8 "));
        assert!(hex[8].text.ends_with("|@ABCDEFG|"));

        assert!(m.on_key(DeckKey::Soft(4)).is_empty(), "the window has the keys");
        m.on_key(DeckKey::Esc);
        assert_eq!((m.view(), m.popup.is_none()), (View::FrameDetail, true));

        let error = format!("TX err: {}", "radio does not answer on SPI0 ".repeat(5));
        m.push_log(error.clone());
        m.on_key(DeckKey::Soft(3));
        m.on_key(DeckKey::Enter);
        assert!(m.popup.is_none(), "a value to change has no more to show");
        let newest = m.advanced_items().iter().position(|kv| kv.key == "Log 0").unwrap();
        m.adv_nav.select(newest);
        m.on_key(DeckKey::Enter);
        let popup = m.popup.clone().unwrap();
        let lines: Vec<_> = popup.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!((popup.title.as_str(), lines.join(" ")), ("Log 0", error.trim_end().into()));
        m.on_key(DeckKey::Enter);
        for _ in 0..2 {
            m.on_key(DeckKey::Up);
            m.on_key(DeckKey::Enter);
            assert_eq!(m.popup.as_ref().unwrap().title, "Payload (255 bytes)");
            m.on_key(DeckKey::Enter);
        }
    }

    #[test]
    fn new_packets_leave_the_cursor_and_the_open_packet_alone() {
        let ready = PreflightCheck::ok(cz_cap::ExpectedHardware::Lora1262);
        let mut m = Model::new(false, false, ready, None);
        assert!(!m.render().softkeys[1].enabled);
        assert!(m.on_key(DeckKey::Soft(1)).is_empty());
        assert_eq!(m.toast, "No packets to save");
        m.on_key(DeckKey::Soft(3));
        assert!(m.on_key(DeckKey::Soft(4)).is_empty());
        m.on_key(DeckKey::Soft(0));

        let feed = |m: &mut Model| {
            for p in crate::mock_frames(Preset::MeshCoreUs.config()) {
                m.record_frame(p);
            }
        };
        feed(&mut m);
        assert_eq!(m.selected_frame, 0, "the top follows the newest");
        m.on_key(DeckKey::Down);
        let held = m.frames[1].payload_hex.clone();
        for _ in 0..4 {
            feed(&mut m);
            assert_eq!(m.frames[m.selected_frame].payload_hex, held);
        }

        m.on_key(DeckKey::Enter);
        let detail = m.render().text();
        // The packet keeps its own settings, whatever the radio does now.
        assert!(detail.contains("SF8") && detail.contains("62.5 kHz"), "{detail}");
        m.on_key(DeckKey::Soft(1));
        let qr = format!("{:?}", m.render().body);
        m.cfg = Preset::Lorawan.config();
        for _ in 0..50 {
            feed(&mut m);
        }
        assert_eq!(m.frames.len(), MAX_FRAMES);
        assert_eq!(format!("{:?}", m.render().body), qr);
        m.on_key(DeckKey::Soft(0));
        assert_eq!(m.render().text(), detail);
    }
}
