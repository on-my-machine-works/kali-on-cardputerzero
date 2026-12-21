use std::collections::VecDeque;

use cz_cap::loot::{LootDir, StorageMode};
use cz_cap::{PreflightCheck, TxInterlock};
use cz_hub::{Kind, Target};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::model::{Chip, Kv, Row, Softkey, Tone};
use cz_kit::nav::{ListNav, ViewStack};
use cz_kit::screen::{Body, Col, Detail, Screen, Table};

use crate::decoder::{FrameKind, LoraPacket};
use crate::sx1262::{RadioConfig, BW_PRESETS_KHZ, FREQ_PRESETS_MHZ, SF_PRESETS, SYNC_PRESETS};

pub const APP: &str = "cz-loramon";
pub const TITLE: &str = "LoRa Inspector";
pub const MAX_FRAMES: usize = 128;
pub const MAX_SPARK: usize = 48;
pub const MAX_LOG_LINES: usize = 200;

const HOME_COLS: &[Col] = &[("LoRa Inspector", 6, 300, false)];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Preflight,
    Presets,
    Stream,
    FrameDetail,
    Advanced,
    Help,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Preset {
    Meshtastic,
    MeshCoreUs,
    MeshCoreEu,
    Lorawan,
    PingTest,
}

impl Preset {
    pub const ALL: &[Self] = &[
        Self::Meshtastic,
        Self::MeshCoreUs,
        Self::MeshCoreEu,
        Self::Lorawan,
        Self::PingTest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Meshtastic => "Meshtastic Band",
            Self::MeshCoreUs => "MeshCore US",
            Self::MeshCoreEu => "MeshCore EU Narrow",
            Self::Lorawan => "LoRaWAN Public",
            Self::PingTest => "Link Ping Test",
        }
    }

    pub fn config(self) -> RadioConfig {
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
            Self::PingTest => RadioConfig::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Quit,
    RetryPreflight,
    PauseMesh,
    EnterDemo,
    StartRx,
    StopRx,
    Reconfigure(RadioConfig),
    SendPing(RadioConfig),
    SaveLoot,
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
    pub stack: ViewStack<View>,
    pub preset: Preset,
    pub demo: bool,
    pub preflight: PreflightCheck,
    pub running: bool,
    pub stealth: bool,
    pub cfg: RadioConfig,
    pub frames: Vec<LoraPacket>,
    pub selected_frame: usize,
    pub spark_rssi: VecDeque<i16>,
    pub spark_snr: VecDeque<f32>,
    pub last_rssi: i16,
    pub last_snr: f32,
    pub interlock: TxInterlock,
    pub loot: Option<LootDir>,
    pub toast: String,
    pub logs: VecDeque<String>,
    pub pre_nav: ListNav,
    pub home_nav: ListNav,
    pub detail_nav: ListNav,
    pub adv_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        demo: bool,
        stealth: bool,
        preflight: PreflightCheck,
        loot: Option<LootDir>,
    ) -> Self {
        let mut pre_nav = ListNav::detail();
        pre_nav.set_len(4);
        let mut home_nav = ListNav::table();
        home_nav.set_len(Preset::ALL.len());
        let mut help_nav = ListNav::detail();
        help_nav.set_len(5);
        let mut adv_nav = ListNav::detail();
        adv_nav.set_len(6);
        let root = if preflight.ready {
            View::Presets
        } else {
            View::Preflight
        };
        Self {
            stack: ViewStack::new(root),
            preset: Preset::Meshtastic,
            demo,
            preflight,
            running: false,
            stealth,
            cfg: Preset::Meshtastic.config(),
            frames: Vec::new(),
            selected_frame: 0,
            spark_rssi: VecDeque::with_capacity(MAX_SPARK),
            spark_snr: VecDeque::with_capacity(MAX_SPARK),
            last_rssi: -120,
            last_snr: 0.0,
            interlock: TxInterlock::new(),
            loot,
            toast: String::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            pre_nav,
            home_nav,
            detail_nav: ListNav::detail(),
            adv_nav,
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

    pub fn tx_armed(&self) -> bool {
        !self.stealth && self.interlock.is_armed_for("868/915 MHz")
    }

    pub fn set_preflight(&mut self, check: PreflightCheck) {
        self.preflight = check;
        if self.preflight.ready && self.stack.root() == View::Preflight {
            self.stack.replace_in_place(View::Preflight, View::Presets);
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
        self.selected_frame = self.selected_frame.min(self.frames.len().saturating_sub(1));
    }

    fn toggle_help(&mut self) {
        if self.stack.current() != View::Help {
            self.help_nav.select(0);
        }
        self.stack.toggle(View::Help);
    }

    fn open_advanced(&mut self) {
        let extra = self
            .frames
            .get(self.selected_frame)
            .map(|p| p.decoded.fields.len() + 2)
            .unwrap_or(0);
        self.adv_nav.set_len(6 + extra + self.logs.len().min(6));
        self.adv_nav.select(0);
        self.stack.push(View::Advanced);
    }

    fn select_preset(&mut self) -> Vec<Effect> {
        let preset = Preset::ALL
            .get(self.home_nav.sel)
            .copied()
            .unwrap_or(Preset::Meshtastic);
        self.preset = preset;
        self.cfg = preset.config();
        self.running = true;
        self.stack.push(View::Stream);
        vec![Effect::StartRx]
    }

    fn step_back(&mut self, quit_at_root: bool) -> Vec<Effect> {
        let leaving = self.stack.current();
        if self.stack.pop() {
            if leaving == View::Stream && self.running {
                self.running = false;
                return vec![Effect::StopRx];
            }
            Vec::new()
        } else if quit_at_root {
            vec![Effect::Quit]
        } else {
            Vec::new()
        }
    }

    fn adjust_cfg(&mut self, delta: i32) -> Vec<Effect> {
        match self.adv_nav.sel {
            0 => {
                let idx = FREQ_PRESETS_MHZ
                    .iter()
                    .position(|f| (*f - self.cfg.freq_mhz).abs() < 0.05)
                    .unwrap_or(3) as i32;
                let next = (idx + delta).rem_euclid(FREQ_PRESETS_MHZ.len() as i32) as usize;
                self.cfg.freq_mhz = FREQ_PRESETS_MHZ[next];
                vec![Effect::Reconfigure(self.cfg)]
            }
            1 => {
                let idx = SF_PRESETS
                    .iter()
                    .position(|&s| s == self.cfg.sf)
                    .unwrap_or(0) as i32;
                let next = (idx + delta).rem_euclid(SF_PRESETS.len() as i32) as usize;
                self.cfg.sf = SF_PRESETS[next];
                vec![Effect::Reconfigure(self.cfg)]
            }
            2 => {
                let idx = BW_PRESETS_KHZ
                    .iter()
                    .position(|b| (*b - self.cfg.bw_khz).abs() < 1.0)
                    .unwrap_or(1) as i32;
                let next = (idx + delta).rem_euclid(BW_PRESETS_KHZ.len() as i32) as usize;
                self.cfg.bw_khz = BW_PRESETS_KHZ[next];
                vec![Effect::Reconfigure(self.cfg)]
            }
            3 => {
                let idx = SYNC_PRESETS
                    .iter()
                    .position(|(w, _)| *w == self.cfg.sync_word)
                    .unwrap_or(0) as i32;
                let next = (idx + delta).rem_euclid(SYNC_PRESETS.len() as i32) as usize;
                self.cfg.sync_word = SYNC_PRESETS[next].0;
                vec![Effect::Reconfigure(self.cfg)]
            }
            _ => Vec::new(),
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
                DeckKey::Enter | DeckKey::Soft(1) => {
                    if self.preflight.can_pause_mesh {
                        vec![Effect::PauseMesh]
                    } else {
                        vec![Effect::RetryPreflight]
                    }
                }
                DeckKey::Soft(2) => {
                    self.demo = true;
                    self.preflight.ready = true;
                    self.stack.reset(View::Presets);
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
            View::Presets => match key {
                DeckKey::Up => {
                    self.home_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.home_nav.down();
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(1) => self.select_preset(),
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::Stream => match key {
                DeckKey::Up => {
                    self.selected_frame = self.selected_frame.saturating_sub(1);
                    Vec::new()
                }
                DeckKey::Down => {
                    if !self.frames.is_empty() {
                        self.selected_frame = (self.selected_frame + 1).min(self.frames.len() - 1);
                    }
                    Vec::new()
                }
                DeckKey::Enter | DeckKey::Soft(1) => {
                    if self.frames.get(self.selected_frame).is_some() {
                        self.detail_nav.set_len(5);
                        self.detail_nav.select(0);
                        self.stack.push(View::FrameDetail);
                    } else {
                        self.toast = "Waiting for packets".into();
                    }
                    Vec::new()
                }
                DeckKey::Soft(2) => vec![Effect::SaveLoot],
                DeckKey::Soft(3) => {
                    self.open_advanced();
                    Vec::new()
                }
                _ => Vec::new(),
            },
            View::FrameDetail => match key {
                DeckKey::Enter | DeckKey::Soft(1) => vec![Effect::SaveLoot],
                DeckKey::Soft(2) => {
                    if let Some(pkt) = self.frames.get(self.selected_frame) {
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
                DeckKey::Soft(1) => {
                    if self.stealth {
                        self.toast = "Blocked in Stealth Mode".into();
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
                    if self.stealth {
                        self.toast = "Blocked in Stealth Mode".into();
                        Vec::new()
                    } else if self.tx_armed() {
                        vec![Effect::SendPing(self.cfg)]
                    } else {
                        self.toast = "Confirm antenna first".into();
                        Vec::new()
                    }
                }
                DeckKey::Soft(3) => vec![Effect::SaveLoot],
                DeckKey::Up => {
                    self.adv_nav.up();
                    Vec::new()
                }
                DeckKey::Down => {
                    self.adv_nav.down();
                    Vec::new()
                }
                DeckKey::Left => self.adjust_cfg(-1),
                DeckKey::Right => self.adjust_cfg(1),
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

    pub fn monitor_view(&self) -> MonitorViewData {
        let count = self.frames.len();
        let kpi_left = if count == 0 {
            format!("{} · Listening", self.preset.label())
        } else {
            format!("{} · {count} packet(s)", self.preset.label())
        };
        let kpi_right = if self.demo {
            "DEMO".into()
        } else if self.stealth {
            "STEALTH".into()
        } else if self.running {
            "RX".into()
        } else {
            "IDLE".into()
        };
        let kpi_tone = if self.stealth {
            Tone::Bad as i32
        } else if self.demo {
            Tone::Warn as i32
        } else if self.running {
            Tone::Ok as i32
        } else {
            Tone::Dim as i32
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
            .take(3)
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
                "Signal: {} ({} dBm)",
                signal_word(self.last_rssi),
                self.last_rssi
            ),
            spark_right: if self.tx_armed() {
                "TX: Armed".into()
            } else {
                "TX: Safe".into()
            },
        }
    }

    pub fn render(&self) -> Screen {
        let mut chips = Vec::new();
        if self.demo {
            chips.push(Chip::new("DEMO", Tone::Warn));
        }
        if self.tx_armed() {
            chips.push(Chip::new("TX:ARM", Tone::Warn));
        }
        if self.stealth {
            chips.push(Chip::new("STEALTH", Tone::Bad));
        }
        chips.push(if self.vault_locked() {
            Chip::new("TMP", Tone::Dim)
        } else {
            Chip::new("VAULT", Tone::Ok)
        });

        let close = Softkey::close(!self.stack.at_root());

        match self.stack.current() {
            View::Preflight => {
                let items = vec![
                    Kv::new("Required", self.preflight.expected.clone()).tone(Tone::Accent),
                    Kv::new("Detected", self.preflight.detected.clone()).tone(Tone::Warn),
                    Kv::new("Next Step", self.preflight.fix_hint.clone()),
                    Kv::new("Demo", "Press [6] Demo to explore packets").tone(Tone::Ok),
                ];
                let action = if self.preflight.can_pause_mesh {
                    "Pause"
                } else {
                    "Retry"
                };
                Screen {
                    title: "Setup".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new(action),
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
            View::Presets => {
                let rows = [
                    ("1. Meshtastic Band", "Listen for nearby Meshtastic packets"),
                    ("2. MeshCore US", "910.525 MHz · SF8 · 62.5 kHz narrow"),
                    (
                        "3. MeshCore EU Narrow",
                        "869.618 MHz · SF8 · 62.5 kHz narrow",
                    ),
                    ("4. LoRaWAN Public", "Inspect smart sensor & gateway frames"),
                    ("5. Link Ping Test", "Check radio noise & range (RX safe)"),
                ];
                let table = Table::windowed(HOME_COLS, &self.home_nav, |i| {
                    let (t, sub) = rows[i];
                    Row::new([t.to_string()]).sub(sub)
                })
                .header("Raw LoRa radio diagnostics");
                Screen {
                    title: "Presets".into(),
                    chips,
                    softkeys: vec![
                        close,
                        Softkey::new("Start"),
                        Softkey::none(),
                        Softkey::new("Adv"),
                        Softkey::new("Help"),
                    ],
                    toast: self.toast.clone(),
                    body: Body::Table(table),
                    ..Default::default()
                }
            }
            View::Stream => Screen {
                title: "Stream".into(),
                chips,
                softkeys: vec![
                    close,
                    Softkey::new("Detail"),
                    Softkey::new("Save"),
                    Softkey::new("Adv"),
                    Softkey::new("Help"),
                ],
                busy: self.running,
                toast: self.toast.clone(),
                body: Body::Detail(Detail::windowed("Stream", &self.detail_nav, &[])),
                ..Default::default()
            },
            View::FrameDetail => {
                let items = self
                    .frames
                    .get(self.selected_frame)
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
                                format!("{:.3} MHz · {}", p.freq_mhz, self.cfg.bw_label()),
                            ),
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
                        ]
                    })
                    .unwrap_or_default();
                Screen {
                    title: "Packet".into(),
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
                        Detail::windowed("Packet Summary", &self.detail_nav, &items).key_w(60),
                    ),
                    ..Default::default()
                }
            }
            View::Advanced => {
                let armed = self.tx_armed();
                let mut items = vec![
                    Kv::new("Freq", format!("{:.3} MHz  < >", self.cfg.freq_mhz))
                        .tone(Tone::Accent),
                    Kv::new("Spread", format!("SF{}  < >", self.cfg.sf)),
                    Kv::new("BW", format!("{}  < >", self.cfg.bw_label())),
                    Kv::new(
                        "Sync",
                        format!(
                            "0x{:02X} ({})  < >",
                            self.cfg.sync_word,
                            self.cfg.sync_label()
                        ),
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
                        "Stealth",
                        if self.stealth {
                            "Active (TX locked)"
                        } else {
                            "Off"
                        },
                    )
                    .tone(if self.stealth { Tone::Bad } else { Tone::Ok }),
                ];
                if let Some(p) = self.frames.get(self.selected_frame) {
                    for (k, v) in &p.decoded.fields {
                        items.push(Kv::new(k.clone(), v.clone()));
                    }
                    items.push(Kv::new("Hex", fit_px(&p.hex_preview(), 238)));
                    items.push(Kv::new("ASCII", fit_px(&p.ascii_preview(), 238)));
                }
                for (i, l) in self.logs.iter().rev().take(6).enumerate() {
                    items.push(Kv::new(format!("Log {i}"), fit_px(l, 238)).tone(Tone::Dim));
                }
                let mut nav = self.adv_nav;
                nav.set_len(items.len());
                let arm_sk = if self.stealth {
                    Softkey::probe("Arm TX", true)
                } else if armed {
                    Softkey::new("Disarm").active(true)
                } else {
                    Softkey::new("Arm TX")
                };
                let ping_sk = if self.stealth {
                    Softkey::probe("Ping", true)
                } else if armed {
                    Softkey::new("Ping")
                } else {
                    Softkey::disabled("Ping")
                };
                Screen {
                    title: "Advanced".into(),
                    chips,
                    softkeys: vec![
                        close,
                        arm_sk,
                        ping_sk,
                        Softkey::new("Save"),
                        Softkey::new("Help"),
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
                    Kv::new("Keys", "D-Pad Tune · Enter Open · 4-8 Keys"),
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
                        Softkey::new("Help").active(true),
                    ],
                    body: Body::Detail(
                        Detail::windowed("LoRa Inspector Quick Help", &self.help_nav, &items)
                            .key_w(68),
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

    #[test]
    fn progressive_flow_pause_mesh_and_stealth_lock() {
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
        assert_eq!(m.on_key(DeckKey::Enter), vec![Effect::PauseMesh]);

        m.on_key(DeckKey::Soft(2));
        assert_eq!(m.view(), View::Presets);
        assert_eq!(m.render().softkeys[0].label, "Close");
        assert_eq!(m.render().softkeys[4].label, "Help");

        m.on_key(DeckKey::Enter);
        assert_eq!(m.view(), View::Stream);
        assert!(!m.monitor_view().kpi_left.contains("0x"));
        assert!(!m.monitor_view().kpi_left.contains("SF"));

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
}
