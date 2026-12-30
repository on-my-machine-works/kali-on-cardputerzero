//! State machine and view models, without Slint.

use std::collections::VecDeque;

use cz_hub::Target;
use cz_kit::audio::{
    AudioOutput, StreamOutcome, HEADPHONES_UNPLUGGED_STOP, PLUG_IN, SPEAKER_BLOCKED,
};
use cz_kit::geometry::fit_px;
use cz_kit::keys::DeckKey;
use cz_kit::nav::ListNav;
use cz_kit::screen::{Body, Col, Detail, InspectPopup, Screen, Table};
use cz_kit::system::Posture;
use cz_kit::{Chip, Kv, Row, Softkey, Tone};

use crate::audio::{self, AudioConfig, AudioDemod, TermTemplate};
use crate::hw::HardwareStatus;
use crate::ism::{self, IsmEvent, IsmFreq, IsmStore, ISM_FREQS};
use crate::sweep::{
    self, format_freq_mhz, SweepAccumulator, SweepBand, SweepSnapshot, HIST_BARS, SWEEP_BANDS,
};
use crate::tcp::{
    self, bind_toggle_softkey, stream_softkey, NetEndpoints, TcpBind, TcpClientState, RTL_TCP_PORT,
};

/// More than the row shows, because the whole of it opens with Enter.
const MAX_ERROR_CHARS: usize = 600;

pub const APP: &str = "cz-radio";
pub const TITLE: &str = "Radio SDR";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Preset {
    Ism,
    Sweep,
    Audio,
    Tcp,
}

impl Preset {
    pub fn next(self) -> Self {
        match self {
            Self::Ism => Self::Sweep,
            Self::Sweep => Self::Audio,
            Self::Audio => Self::Tcp,
            Self::Tcp => Self::Ism,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ism => "ISM Sniff",
            Self::Sweep => "Sweep Bar",
            Self::Audio => "Audio RX",
            Self::Tcp => "IQ Server",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum View {
    Ism,
    IsmDetail,
    Sweep,
    SweepDetail,
    SweepHandoff,
    Audio,
    Tcp,
}

impl View {
    pub fn preset(self) -> Preset {
        match self {
            Self::Ism | Self::IsmDetail => Preset::Ism,
            Self::Sweep | Self::SweepDetail | Self::SweepHandoff => Preset::Sweep,
            Self::Audio => Preset::Audio,
            Self::Tcp => Preset::Tcp,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QrOverlay {
    pub heading: String,
    pub kind: String,
    pub file_name: String,
    pub payload: Vec<u8>,
    pub preview: String,
    pub frame_idx: usize,
    pub save_stem: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    RefreshEnv,
    StartIsm { dev_idx: usize, freq: IsmFreq },
    StartIsmCustom { dev_idx: usize, freq_hz: u64 },
    StartSweep { dev_idx: usize, band: SweepBand },
    StartAudio { dev_idx: usize, cfg: AudioConfig },
    TuneAudio(AudioConfig),
    SetAudioVolume(u16),
    /// `Speaker` in the settings of the device.
    SetSpeaker(bool),
    StartTcp { dev_idx: usize, bind: TcpBind },
    StopJob,
    OpenTerm(TermTemplate),
    Publish(Target),
    SaveIsm { freq_slug: String, lines: VecDeque<String> },
    SaveSweep { band_slug: String, csv: String },
    SaveSingle { stem: String, body: Vec<u8> },
    Quit,
}

#[derive(Clone, Debug)]
pub enum Msg {
    EnvRefreshed {
        hw: HardwareStatus,
        endpoints: NetEndpoints,
        tcp_proc_clients: u32,
        posture: Posture,
        headphones: Option<bool>,
        speaker: bool,
        storage_mode: cz_cap::StorageMode,
        now_unix: u64,
    },
    IsmBatch(Vec<String>),
    SweepBatch(Vec<String>),
    TcpLine(String),
    StderrLine(String),
    JobExited(Option<i32>),
    AudioEnded(StreamOutcome, Option<String>),
    Saved(Result<(String, cz_cap::StorageMode), String>),
}

#[derive(Clone, Debug)]
pub struct SweepRenderModel {
    pub callout: String,
    pub callout_tone: Tone,
    pub status_tag: String,
    pub status_tone: Tone,
    pub axis_start: String,
    pub axis_mid: String,
    pub axis_stop: String,
    pub snapshot: SweepSnapshot,
}

const ISM_COLS: &[Col] = &[
    ("Model", 6, 112, false),
    ("ID/Ch", 122, 54, false),
    ("Data", 180, 98, false),
    ("Hit", 282, 30, true),
];
const HANDOFF_COLS: &[Col] = &[("Peak / Cursor Handoff", 6, 250, false)];

pub struct Model {
    pub view: View,
    pub help: bool,
    pub qr: Option<QrOverlay>,
    pub popup: Option<InspectPopup>,
    pub hw: HardwareStatus,
    pub endpoints: NetEndpoints,
    pub posture: Posture,
    pub passive: bool,
    pub headphones: Option<bool>,
    /// `Speaker` in the settings of the device.
    pub speaker: bool,
    pub storage_mode: cz_cap::StorageMode,
    pub now_unix: u64,
    pub toast: String,
    pub running: Option<Preset>,
    pub last_error: Option<String>,

    pub ism_freq_idx: usize,
    pub ism_custom_hz: Option<u64>,
    pub ism: IsmStore,
    pub ism_nav: ListNav,
    /// The open event as it was then. New packets do not touch it.
    pub ism_open: Option<IsmEvent>,
    pub ism_detail_nav: ListNav,

    pub sweep_band_idx: usize,
    pub sweep_cursor: Option<usize>,
    pub sweep: SweepAccumulator,
    pub sweep_detail_nav: ListNav,
    pub handoff_nav: ListNav,
    /// Where the way back from the handoff goes.
    handoff_from: View,

    pub audio_cfg: AudioConfig,
    pub audio_nav: ListNav,

    pub tcp_bind: TcpBind,
    pub tcp_state: TcpClientState,
    pub tcp_proc_clients: u32,
    pub tcp_nav: ListNav,
    pub hw_nav: ListNav,
    pub help_nav: ListNav,
}

impl Model {
    pub fn new(
        hw: HardwareStatus,
        endpoints: NetEndpoints,
        passive: bool,
        now_unix: u64,
    ) -> Self {
        let mut ism_nav = ListNav::table();
        ism_nav.set_len(0);
        let mut ism_detail_nav = ListNav::detail();
        ism_detail_nav.set_len(8);
        let mut sweep_detail_nav = ListNav::detail();
        sweep_detail_nav.set_len(8);
        let mut handoff_nav = ListNav::table();
        handoff_nav.set_len(4);
        let mut audio_nav = ListNav::detail();
        audio_nav.set_len(7);
        let mut tcp_nav = ListNav::detail();
        tcp_nav.set_len(8);
        let mut hw_nav = ListNav::detail();
        hw_nav.set_len(8);
        let mut help_nav = ListNav::detail();
        help_nav.set_len(6);
        let posture = if passive {
            Posture::Passive
        } else {
            cz_kit::audio::current_posture()
        };
        let default_band = SWEEP_BANDS[0];
        let mut model = Self {
            view: View::Ism,
            help: false,
            qr: None,
            popup: None,
            hw,
            endpoints,
            posture,
            passive: posture.passive(),
            headphones: cz_kit::audio::probe_headphones_plugged(),
            speaker: cz_hub::speaker::on(),
            storage_mode: cz_cap::loot::current_mode(),
            now_unix,
            toast: String::new(),
            running: None,
            last_error: None,
            ism_freq_idx: 0,
            ism_custom_hz: None,
            ism: IsmStore::default(),
            ism_nav,
            ism_open: None,
            ism_detail_nav,
            sweep_band_idx: 0,
            sweep_cursor: None,
            sweep: SweepAccumulator::new(default_band),
            sweep_detail_nav,
            handoff_nav,
            handoff_from: View::Sweep,
            audio_cfg: AudioConfig::default(),
            audio_nav,
            tcp_bind: TcpBind::UsbGadget,
            tcp_state: TcpClientState::default(),
            tcp_proc_clients: 0,
            tcp_nav,
            hw_nav,
            help_nav,
        };
        model.follow_output(&mut Vec::new());
        model
    }

    pub fn current_freq(&self) -> IsmFreq {
        ISM_FREQS[self.ism_freq_idx % ISM_FREQS.len()]
    }

    pub fn current_band(&self) -> SweepBand {
        SWEEP_BANDS[self.sweep_band_idx % SWEEP_BANDS.len()]
    }

    pub fn sdr_ready(&self) -> bool {
        self.hw.has_usable_sdr()
    }

    pub fn tool_ready(&self, preset: Preset) -> bool {
        match preset {
            Preset::Ism => self.hw.tools.rtl_433,
            Preset::Sweep => self.hw.tools.rtl_power,
            Preset::Audio => self.hw.tools.rtl_fm,
            Preset::Tcp => self.hw.tools.rtl_tcp,
        }
    }

    pub fn ism_freq_short(&self) -> String {
        match self.ism_custom_hz {
            Some(hz) => format_freq_mhz(hz as f64),
            None => self.current_freq().short.to_string(),
        }
    }

    pub fn ism_freq_slug(&self) -> String {
        match self.ism_custom_hz {
            Some(hz) => format!("{:.3}m", hz as f64 / 1_000_000.0).replace('.', "_"),
            None => self.current_freq().slug.to_string(),
        }
    }

    pub fn target_sweep_freq_hz(&self) -> Option<u64> {
        if let Some(c) = self.sweep_cursor {
            return Some(self.sweep.bar_center_hz(c));
        }
        if let Some(pk) = self.sweep.peak_freq_hz {
            return Some(pk.round() as u64);
        }
        if self.sweep.snapshot().has_bins {
            let b = self.current_band();
            return Some((b.start_hz + b.stop_hz) / 2);
        }
        None
    }

    pub fn selected_ism_event(&self) -> Option<&IsmEvent> {
        if self.view == View::IsmDetail {
            self.ism_open.as_ref()
        } else {
            self.ism.events.get(self.ism_nav.sel)
        }
    }

    /// The views where `/` works. Nothing else is typed there.
    pub fn search_view(&self) -> bool {
        !self.help
            && self.qr.is_none()
            && matches!(self.view, View::Sweep | View::SweepDetail | View::Audio)
    }

    pub fn active_tcp_clients(&self) -> u32 {
        self.tcp_proc_clients.max(self.tcp_state.log_clients)
    }

    pub fn tcp_has_active_ip(&self) -> bool {
        match self.tcp_bind {
            TcpBind::UsbGadget => self.endpoints.usb_gadget_up,
            TcpBind::Lan(i) => i < self.endpoints.lan_ifaces.len() && !self.passive,
        }
    }

    pub fn show_sweep_canvas(&self) -> bool {
        self.view == View::Sweep && self.sdr_ready() && !self.help && self.qr.is_none()
    }

    pub fn iface_label(&self) -> String {
        match self.view.preset() {
            Preset::Ism => format!("[{}]", self.ism_freq_short()),
            Preset::Sweep => format!("[{}]", self.current_band().range),
            Preset::Audio => format!("[{}]", format_freq_mhz(self.audio_cfg.freq_hz as f64)),
            Preset::Tcp => format!("[{}]", self.tcp_bind.iface_label(&self.endpoints)),
        }
    }

    fn can_play_audio(&self) -> Result<(), &'static str> {
        audio::ready(self.headphones, self.speaker, self.posture).map(drop)
    }

    /// Headphones win over the speaker.
    fn follow_output(&mut self, out: &mut Vec<Effect>) {
        let output = if self.headphones != Some(true) && self.speaker {
            AudioOutput::Speaker
        } else {
            AudioOutput::Headphones
        };
        if output != self.audio_cfg.output {
            self.audio_cfg.output = output;
            out.push(Effect::SetAudioVolume(self.audio_cfg.volume_pct()));
        }
    }

    fn dev_idx(&self) -> usize {
        self.hw.usable_device().map(|d| d.index).unwrap_or(0)
    }

    fn stop_active(&mut self, out: &mut Vec<Effect>) {
        if self.running.take().is_some() {
            out.push(Effect::StopJob);
        }
        self.tcp_state.reset();
    }

    fn switch_preset(&mut self, out: &mut Vec<Effect>) {
        self.stop_active(out);
        self.last_error = None;
        self.view = match self.view.preset().next() {
            Preset::Ism => View::Ism,
            Preset::Sweep => View::Sweep,
            Preset::Audio => {
                self.audio_nav.select(0);
                View::Audio
            }
            Preset::Tcp => View::Tcp,
        };
        out.push(Effect::RefreshEnv);
    }

    fn cycle_freq(&mut self, forward: bool, out: &mut Vec<Effect>) {
        let was_running = self.running == Some(Preset::Ism);
        self.stop_active(out);
        self.ism_custom_hz = None;
        // A saved file is named after its frequency.
        self.ism.raw_lines.clear();
        let len = ISM_FREQS.len();
        self.ism_freq_idx = if forward {
            (self.ism_freq_idx + 1) % len
        } else {
            (self.ism_freq_idx + len - 1) % len
        };
        self.last_error = None;
        self.toast = format!("Freq {}", self.current_freq().short);
        if was_running && self.sdr_ready() && self.hw.tools.rtl_433 {
            self.running = Some(Preset::Ism);
            out.push(Effect::StartIsm {
                dev_idx: self.dev_idx(),
                freq: self.current_freq(),
            });
        }
    }

    fn cycle_band(&mut self, forward: bool, out: &mut Vec<Effect>) {
        let was_running = self.running == Some(Preset::Sweep);
        self.stop_active(out);
        self.sweep_cursor = None;
        let len = SWEEP_BANDS.len();
        self.sweep_band_idx = if forward {
            (self.sweep_band_idx + 1) % len
        } else {
            (self.sweep_band_idx + len - 1) % len
        };
        let band = self.current_band();
        self.sweep.reset(band);
        self.last_error = None;
        self.toast = format!("Band {}", band.range);
        if was_running && self.sdr_ready() && self.hw.tools.rtl_power {
            self.running = Some(Preset::Sweep);
            out.push(Effect::StartSweep {
                dev_idx: self.dev_idx(),
                band,
            });
        }
    }

    fn toggle_tcp_bind(&mut self, out: &mut Vec<Effect>) {
        if self.running == Some(Preset::Tcp) {
            self.toast = "Stop stream to change IP".into();
            return;
        }
        let sk = bind_toggle_softkey(self.tcp_bind, &self.endpoints, false, self.passive);
        if !sk.usable() {
            if sk.locked {
                self.toast = "Passive locks LAN IQ".into();
            } else {
                self.toast = "No active LAN IP".into();
            }
            return;
        }
        self.tcp_bind = match self.tcp_bind {
            TcpBind::UsbGadget => {
                if self.endpoints.lan_ifaces.is_empty() {
                    self.toast = "No active LAN IP".into();
                    return;
                }
                TcpBind::Lan(0)
            }
            TcpBind::Lan(i) => {
                let next = i + 1;
                if next < self.endpoints.lan_ifaces.len() {
                    TcpBind::Lan(next)
                } else {
                    TcpBind::UsbGadget
                }
            }
        };
        self.last_error = None;
        self.toast = format!("Bind {}", self.tcp_bind.endpoint_addr(&self.endpoints));
        let _ = out;
    }

    fn trigger_primary(&mut self, out: &mut Vec<Effect>) {
        let preset = self.view.preset();
        if self.running == Some(preset) {
            self.stop_active(out);
            self.toast = "Stopped".into();
            return;
        }
        if !self.sdr_ready() {
            out.push(Effect::RefreshEnv);
            self.toast = "Rechecked USB/14P".into();
            return;
        }
        if !self.tool_ready(preset) {
            self.toast = match preset {
                Preset::Ism => "rtl_433 not installed".into(),
                Preset::Sweep => "rtl_power not installed".into(),
                Preset::Audio => "librtlsdr not installed".into(),
                Preset::Tcp => "rtl_tcp not installed".into(),
            };
            return;
        }
        if preset == Preset::Audio {
            if let Err(why) = self.can_play_audio() {
                self.toast = why.into();
                out.push(Effect::RefreshEnv);
                return;
            }
        }
        self.stop_active(out);
        self.last_error = None;
        match preset {
            Preset::Ism => {
                self.running = Some(Preset::Ism);
                if let Some(hz) = self.ism_custom_hz {
                    self.toast = format!("Sniff {}", format_freq_mhz(hz as f64));
                    out.push(Effect::StartIsmCustom {
                        dev_idx: self.dev_idx(),
                        freq_hz: hz,
                    });
                } else {
                    let freq = self.current_freq();
                    self.toast = format!("Sniff {}", freq.short);
                    out.push(Effect::StartIsm {
                        dev_idx: self.dev_idx(),
                        freq,
                    });
                }
            }
            Preset::Sweep => {
                self.running = Some(Preset::Sweep);
                let band = self.current_band();
                self.sweep_cursor = None;
                self.sweep.reset(band);
                self.toast = format!("Sweep {}", band.range);
                out.push(Effect::StartSweep {
                    dev_idx: self.dev_idx(),
                    band,
                });
            }
            Preset::Audio => {
                self.running = Some(Preset::Audio);
                self.toast = format!(
                    "{} {} ({}%)",
                    self.audio_cfg.output.short_tag(),
                    format_freq_mhz(self.audio_cfg.freq_hz as f64),
                    self.audio_cfg.volume_pct()
                );
                out.push(Effect::SetAudioVolume(self.audio_cfg.volume_pct()));
                out.push(Effect::StartAudio {
                    dev_idx: self.dev_idx(),
                    cfg: self.audio_cfg,
                });
            }
            Preset::Tcp => {
                let sk = stream_softkey(self.tcp_bind, false, true, self.passive);
                if !sk.usable() {
                    self.toast = "Passive locks LAN IQ".into();
                    return;
                }
                if !self.tcp_has_active_ip() {
                    self.toast = "Bind IP inactive".into();
                    return;
                }
                self.running = Some(Preset::Tcp);
                self.tcp_state.reset();
                self.toast = format!("IQ {}", self.tcp_bind.endpoint_addr(&self.endpoints));
                out.push(Effect::StartTcp {
                    dev_idx: self.dev_idx(),
                    bind: self.tcp_bind,
                });
            }
        }
    }

    fn save_current(&mut self, out: &mut Vec<Effect>) {
        match self.view.preset() {
            Preset::Ism => {
                if self.ism.raw_lines.is_empty() {
                    self.toast = "No ISM frames yet".into();
                    return;
                }
                out.push(Effect::SaveIsm {
                    freq_slug: self.ism_freq_slug(),
                    lines: self.ism.raw_lines.clone(),
                });
            }
            Preset::Sweep => {
                if !self.sweep.snapshot().has_bins {
                    self.toast = "No sweep bins yet".into();
                    return;
                }
                out.push(Effect::SaveSweep {
                    band_slug: self.current_band().slug.into(),
                    csv: self.sweep.csv_export(),
                });
            }
            Preset::Audio => {
                self.toggle_speaker(out);
            }
            Preset::Tcp => {
                let target = self.tcp_bind.to_hub_target(&self.endpoints);
                self.toast = "URI pushed to Hub".into();
                out.push(Effect::Publish(target));
            }
        }
    }

    fn open_audio_term(&mut self, out: &mut Vec<Effect>) {
        if let Err(why) = self.can_play_audio() {
            self.toast = why.into();
            return;
        }
        self.stop_active(out);
        out.push(Effect::OpenTerm(TermTemplate::RtlFm {
            dev_idx: self.dev_idx(),
            cfg: self.audio_cfg,
        }));
    }

    fn toggle_speaker(&mut self, out: &mut Vec<Effect>) {
        let on = !self.speaker;
        if on && self.posture != Posture::Off {
            self.toast = SPEAKER_BLOCKED.into();
            return;
        }
        self.speaker = on;
        // The speaker is quiet before the receiver has ended.
        out.push(Effect::SetSpeaker(on));
        if self.running == Some(Preset::Audio) && self.can_play_audio().is_err() {
            self.stop_active(out);
        }
        self.follow_output(out);
        self.last_error = None;
        let state = if on { "on" } else { "off" };
        self.toast = format!("Speaker {state} (all apps)");
    }

    fn step_audio_volume(&mut self, up: bool, out: &mut Vec<Effect>) {
        let pct = self.audio_cfg.step_volume(up);
        out.push(Effect::SetAudioVolume(pct));
        self.toast = format!("{} Vol {pct}%", self.audio_cfg.output.short_tag());
    }

    fn adjust_audio_row(&mut self, forward: bool, out: &mut Vec<Effect>) {
        match self.audio_nav.sel {
            1 => self.step_audio_volume(forward, out),
            2 => self.step_audio_squelch(forward, out),
            3 => self.toggle_speaker(out),
            4 => self.cycle_audio_demod(out),
            5 => self.step_audio_gain(forward, out),
            _ => self.step_audio_freq(forward, out),
        }
    }

    fn live_or_restart_audio(&mut self, out: &mut Vec<Effect>) {
        if self.running != Some(Preset::Audio) {
            return;
        }
        if self.sdr_ready() && self.hw.tools.rtl_fm && self.can_play_audio().is_ok() {
            out.push(Effect::TuneAudio(self.audio_cfg));
        } else {
            self.stop_active(out);
        }
    }

    fn cycle_audio_demod(&mut self, out: &mut Vec<Effect>) {
        self.audio_cfg = self.audio_cfg.with_demod(self.audio_cfg.demod.next());
        self.last_error = None;
        self.toast = self.audio_cfg.demod.label().into();
        self.live_or_restart_audio(out);
    }

    fn step_audio_freq(&mut self, forward: bool, out: &mut Vec<Effect>) {
        self.audio_cfg.step_freq(forward);
        self.last_error = None;
        self.toast = format!("Tuned {}", format_freq_mhz(self.audio_cfg.freq_hz as f64));
        self.live_or_restart_audio(out);
    }

    fn step_audio_squelch(&mut self, up: bool, out: &mut Vec<Effect>) {
        self.audio_cfg.step_squelch(up);
        self.toast = if self.audio_cfg.squelch == 0 {
            "Squelch Open".into()
        } else {
            format!("Squelch {}", self.audio_cfg.squelch)
        };
        self.live_or_restart_audio(out);
    }

    fn step_audio_gain(&mut self, up: bool, out: &mut Vec<Effect>) {
        let gain = self.audio_cfg.step_gain(up);
        self.last_error = None;
        self.toast = format!("Gain {}", gain.label());
        self.live_or_restart_audio(out);
    }

    fn move_sweep_cursor(&mut self, forward: bool) {
        let snap = self.sweep.snapshot();
        if !snap.has_bins {
            return;
        }
        let cur = self
            .sweep_cursor
            .or(snap.peak_bar_idx)
            .unwrap_or(HIST_BARS / 2);
        let next = if forward {
            (cur + 1) % HIST_BARS
        } else {
            (cur + HIST_BARS - 1) % HIST_BARS
        };
        self.sweep_cursor = Some(next);
    }

    fn open_sweep_handoff(&mut self) {
        if self.target_sweep_freq_hz().is_none() {
            self.toast = "Run a sweep first".into();
            return;
        }
        self.handoff_nav.set_len(4);
        self.handoff_nav.select(0);
        self.handoff_from = self.view;
        self.view = View::SweepHandoff;
    }

    fn execute_handoff(&mut self, slot: usize, out: &mut Vec<Effect>) {
        let Some(hz) = self.target_sweep_freq_hz() else {
            self.toast = "No peak frequency".into();
            return;
        };
        self.stop_active(out);
        self.last_error = None;
        let dev_idx = self.dev_idx();
        match slot {
            0 => {
                self.audio_cfg = self.audio_cfg.retune_hz(hz);
                self.audio_nav.select(0);
                self.view = View::Audio;
                match self.can_play_audio() {
                    Ok(()) if self.sdr_ready() && self.hw.tools.rtl_fm => {
                        self.running = Some(Preset::Audio);
                        self.toast = format!(
                            "{} {} ({}%)",
                            self.audio_cfg.output.short_tag(),
                            format_freq_mhz(hz as f64),
                            self.audio_cfg.volume_pct()
                        );
                        out.push(Effect::SetAudioVolume(self.audio_cfg.volume_pct()));
                        out.push(Effect::StartAudio {
                            dev_idx,
                            cfg: self.audio_cfg,
                        });
                    }
                    Err(why) => {
                        self.toast = why.into();
                    }
                    Ok(()) => {
                        self.toast = format!("Audio {}", format_freq_mhz(hz as f64));
                    }
                }
            }
            1 => {
                self.ism_custom_hz = Some(hz);
                self.ism.clear();
                self.ism_nav.set_len(0);
                self.view = View::Ism;
                if self.sdr_ready() && self.hw.tools.rtl_433 {
                    self.running = Some(Preset::Ism);
                    self.toast = format!("Sniff {}", format_freq_mhz(hz as f64));
                    out.push(Effect::StartIsmCustom {
                        dev_idx,
                        freq_hz: hz,
                    });
                } else {
                    self.toast = format!("ISM {}", format_freq_mhz(hz as f64));
                }
            }
            2 => {
                self.view = self.handoff_from;
                out.push(Effect::OpenTerm(TermTemplate::Rtl433 {
                    dev_idx,
                    freq_hz: hz,
                }));
            }
            _ => {
                self.view = self.handoff_from;
                let cfg = AudioConfig::tune_for_freq(hz);
                out.push(Effect::OpenTerm(TermTemplate::RtlFm { dev_idx, cfg }));
            }
        }
    }

    fn push_hub_current(&mut self, out: &mut Vec<Effect>) {
        match self.view {
            View::Ism | View::IsmDetail => {
                if let Some(ev) = self.selected_ism_event() {
                    let target = ev.to_hub_target();
                    self.toast = "Event pushed to Hub".into();
                    out.push(Effect::Publish(target));
                } else {
                    self.toast = "Select an event first".into();
                }
            }
            View::Sweep | View::SweepDetail | View::SweepHandoff => {
                if let Some(target) = self.sweep.peak_hub_target() {
                    self.toast = "Peak pushed to Hub".into();
                    out.push(Effect::Publish(target));
                } else {
                    self.toast = "No sweep peak yet".into();
                }
            }
            View::Audio => {
                let val = format!(
                    "{} {}",
                    self.audio_cfg.demod.short_tag(),
                    format_freq_mhz(self.audio_cfg.freq_hz as f64)
                );
                let target = Target::new(cz_hub::Kind::Serial, val, APP, "RTL-SDR Audio");
                self.toast = "Freq pushed to Hub".into();
                out.push(Effect::Publish(target));
            }
            View::Tcp => {
                let target = self.tcp_bind.to_hub_target(&self.endpoints);
                self.toast = "URI pushed to Hub".into();
                out.push(Effect::Publish(target));
            }
        }
    }

    fn open_ism_qr(&mut self) {
        let Some(ev) = self.selected_ism_event().cloned() else {
            self.toast = "Select an event first".into();
            return;
        };
        let payload = if !ev.raw_json.is_empty() && ev.raw_json.len() <= cz_kit::qr::MAX_QR_BYTES {
            ev.raw_json.clone().into_bytes()
        } else {
            serde_json::json!({
                "freq": ev.freq_short,
                "model": ev.model,
                "id": ev.device_id,
                "channel": ev.channel,
                "data": ev.telemetry_short,
                "rssi_db": ev.rssi_db,
                "snr_db": ev.snr_db,
                "hits": ev.hits,
            })
            .to_string()
            .into_bytes()
        };
        let preview = format!("{} {} {}", ev.model, ev.id_cell(), ev.telemetry_short);
        let slug = ev.freq_short.replace('.', "_").to_ascii_lowercase();
        self.qr = Some(QrOverlay {
            heading: "ISM Event QR".into(),
            kind: "rtl_433 JSON".into(),
            file_name: format!("ism_ev_{slug}.json"),
            payload,
            preview,
            frame_idx: 0,
            save_stem: Some(format!("ism_ev_{slug}")),
        });
    }

    fn open_tcp_qr(&mut self) {
        if !self.tcp_has_active_ip() {
            self.toast = if self.tcp_bind.is_lan() && self.passive {
                "Passive locks LAN IQ".into()
            } else {
                "Bind IP inactive".into()
            };
            return;
        }
        let uri = self.tcp_bind.connect_uri(&self.endpoints);
        self.qr = Some(QrOverlay {
            heading: "IQ Server QR".into(),
            kind: "rtl_tcp URI".into(),
            file_name: "rtltcp.uri".into(),
            payload: uri.clone().into_bytes(),
            preview: uri,
            frame_idx: 0,
            save_stem: None,
        });
    }

    fn nav(&mut self) -> Option<&mut ListNav> {
        Some(match self.view {
            View::Ism if self.sdr_ready() => &mut self.ism_nav,
            View::Ism => &mut self.hw_nav,
            View::IsmDetail => &mut self.ism_detail_nav,
            View::SweepDetail => &mut self.sweep_detail_nav,
            View::SweepHandoff => &mut self.handoff_nav,
            View::Audio if !self.sdr_ready() => &mut self.hw_nav,
            View::Audio => &mut self.audio_nav,
            View::Tcp => &mut self.tcp_nav,
            View::Sweep => return None,
        })
    }

    pub fn key(&mut self, key: DeckKey, out: &mut Vec<Effect>) -> bool {
        // No view here has an input bar, so the digits stay shortcuts.
        let key = match key {
            DeckKey::TypeChar(c @ '4'..='8') => DeckKey::Soft(c as u8 - b'4'),
            key => key,
        };
        if InspectPopup::take_key(&mut self.popup, key) {
            return true;
        }
        if key == DeckKey::Help {
            self.help = !self.help;
            self.help_nav.select(0);
            return true;
        }
        if self.help {
            match key {
                DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc | DeckKey::Enter => {
                    self.help = false;
                }
                k if self.help_nav.key(k) => {}
                _ => return false,
            }
            return true;
        }
        if let Some(qr) = self.qr.clone() {
            match key {
                DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc => {
                    self.qr = None;
                }
                DeckKey::Left => {
                    if let Some(q) = &mut self.qr {
                        q.frame_idx = q.frame_idx.wrapping_sub(1);
                    }
                }
                DeckKey::Right => {
                    if let Some(q) = &mut self.qr {
                        q.frame_idx = q.frame_idx.wrapping_add(1);
                    }
                }
                DeckKey::Soft(2) => self.push_hub_current(out),
                DeckKey::Soft(4) | DeckKey::Enter => {
                    if let Some(stem) = qr.save_stem {
                        out.push(Effect::SaveSingle {
                            stem,
                            body: qr.payload,
                        });
                    } else if key == DeckKey::Enter {
                        self.push_hub_current(out);
                    }
                }
                _ => return false,
            }
            return true;
        }
        match key {
            DeckKey::Soft(0) | DeckKey::Back | DeckKey::Esc => match self.view {
                View::IsmDetail => {
                    self.view = View::Ism;
                }
                View::SweepDetail => {
                    self.view = View::Sweep;
                }
                View::SweepHandoff => {
                    self.view = self.handoff_from;
                }
                // `q` and Backspace lead back, not out.
                _ if key == DeckKey::Back => {}
                View::Ism | View::Sweep | View::Audio | View::Tcp => {
                    self.stop_active(out);
                    out.push(Effect::Quit);
                }
            },
            DeckKey::Search if matches!(self.view, View::Sweep | View::SweepDetail) => {
                self.open_sweep_handoff();
            }
            DeckKey::Search if self.view == View::Audio && self.sdr_ready() => {
                self.open_audio_term(out);
            }
            DeckKey::Soft(1) => match self.view {
                View::IsmDetail => self.open_ism_qr(),
                View::SweepDetail => self.open_sweep_handoff(),
                View::SweepHandoff => self.execute_handoff(0, out),
                View::Ism | View::Sweep | View::Audio | View::Tcp => self.switch_preset(out),
            },
            DeckKey::Soft(2) => match self.view {
                View::Ism => self.cycle_freq(true, out),
                View::Sweep => self.cycle_band(true, out),
                View::Audio => self.cycle_audio_demod(out),
                View::SweepHandoff => self.execute_handoff(1, out),
                View::IsmDetail | View::SweepDetail => self.push_hub_current(out),
                View::Tcp => self.toggle_tcp_bind(out),
            },
            DeckKey::Soft(3) => match self.view {
                View::Tcp => self.open_tcp_qr(),
                View::SweepHandoff => self.execute_handoff(2, out),
                View::Ism | View::IsmDetail | View::Sweep | View::SweepDetail | View::Audio => {
                    self.save_current(out);
                }
            },
            DeckKey::Soft(4) => match self.view {
                View::SweepHandoff => self.execute_handoff(3, out),
                _ => self.trigger_primary(out),
            },
            DeckKey::Enter => match self.view {
                View::Ism if self.sdr_ready() && self.selected_ism_event().is_some() => {
                    self.ism_open = self.selected_ism_event().cloned();
                    self.ism_detail_nav = ListNav::detail();
                    self.ism_detail_nav.set_len(8);
                    self.view = View::IsmDetail;
                }
                View::Sweep if self.sdr_ready() && self.sweep.snapshot().has_bins => {
                    self.sweep_detail_nav = ListNav::detail();
                    self.sweep_detail_nav.set_len(8);
                    self.view = View::SweepDetail;
                }
                View::IsmDetail => self.popup = self.ism_open.as_ref().map(IsmEvent::inspect),
                View::SweepDetail => self.open_sweep_handoff(),
                View::SweepHandoff => {
                    let sel = self.handoff_nav.sel;
                    self.execute_handoff(sel, out);
                }
                View::Tcp if self.sdr_ready() => {
                    self.popup = InspectPopup::row(&self.tcp_nav, &self.tcp_items());
                }
                _ => self.trigger_primary(out),
            },
            DeckKey::Up if self.view == View::Sweep => self.move_sweep_cursor(true),
            DeckKey::Down if self.view == View::Sweep => self.move_sweep_cursor(false),
            DeckKey::PageUp if self.view == View::Audio && self.sdr_ready() => {
                self.step_audio_volume(true, out);
            }
            DeckKey::PageDown if self.view == View::Audio && self.sdr_ready() => {
                self.step_audio_volume(false, out);
            }
            k if self.nav().is_some_and(|nav| nav.key(k)) => {}
            DeckKey::Left => match self.view {
                View::Ism => self.cycle_freq(false, out),
                View::Sweep => self.cycle_band(false, out),
                View::Audio => self.adjust_audio_row(false, out),
                View::Tcp => self.toggle_tcp_bind(out),
                View::IsmDetail | View::SweepDetail | View::SweepHandoff => {}
            },
            DeckKey::Right => match self.view {
                View::Ism => self.cycle_freq(true, out),
                View::Sweep => self.cycle_band(true, out),
                View::Audio => self.adjust_audio_row(true, out),
                View::Tcp => self.toggle_tcp_bind(out),
                View::IsmDetail | View::SweepDetail | View::SweepHandoff => {}
            },
            _ => return false,
        }
        true
    }

    pub fn apply(&mut self, msg: Msg, out: &mut Vec<Effect>) {
        match msg {
            Msg::EnvRefreshed {
                hw,
                endpoints,
                tcp_proc_clients,
                posture,
                headphones,
                speaker,
                storage_mode,
                now_unix,
            } => {
                let passive = posture.passive();
                let became_passive = passive && !self.passive;
                let unplug_edge = self.headphones == Some(true) && headphones != Some(true);
                self.hw = hw;
                self.endpoints = endpoints;
                self.tcp_proc_clients = tcp_proc_clients;
                self.posture = posture;
                self.passive = passive;
                self.headphones = headphones;
                self.speaker = speaker;
                self.storage_mode = storage_mode;
                self.now_unix = now_unix;
                if let TcpBind::Lan(i) = self.tcp_bind {
                    if i >= self.endpoints.lan_ifaces.len() && self.running != Some(Preset::Tcp) {
                        self.tcp_bind = TcpBind::UsbGadget;
                    }
                }
                if became_passive && self.running == Some(Preset::Tcp) && self.tcp_bind.is_lan() {
                    self.stop_active(out);
                    self.tcp_bind = TcpBind::UsbGadget;
                    self.toast = "Passive: LAN IQ off".into();
                }
                self.follow_output(out);
                if self.running == Some(Preset::Audio) {
                    let why = if unplug_edge {
                        Err(HEADPHONES_UNPLUGGED_STOP)
                    } else {
                        self.can_play_audio()
                    };
                    if let Err(why) = why {
                        self.stop_active(out);
                        self.toast = why.into();
                    }
                }
            }
            Msg::IsmBatch(lines) => {
                let freq_short = self.ism_freq_short();
                let held = self.ism.events.get(self.ism_nav.sel).map(|e| e.key.clone());
                let mut added = false;
                for line in lines {
                    if self.ism.feed_line(&line, &freq_short) {
                        added = true;
                    }
                }
                if added {
                    // A full store drops its oldest device, and all the others move up.
                    let events = &self.ism.events;
                    match events.iter().position(|e| Some(&e.key) == held.as_ref()) {
                        Some(at) => self.ism_nav.moved(at, events.len()),
                        None => self.ism_nav.set_len(events.len()),
                    }
                }
            }
            Msg::SweepBatch(lines) => {
                for line in lines {
                    self.sweep.feed_line(&line);
                }
            }
            Msg::TcpLine(line) => {
                self.tcp_state.feed_line(&line);
            }
            Msg::StderrLine(line) => {
                let t = line.trim();
                if t.is_empty() {
                    return;
                }
                if self.running == Some(Preset::Tcp) {
                    self.tcp_state.feed_line(t);
                }
                let low = t.to_ascii_lowercase();
                if low.contains("error")
                    || low.contains("failed")
                    || low.contains("no supported")
                    || low.contains("usb_claim_interface")
                    || low.contains("permission denied")
                {
                    self.last_error = Some(cz_kit::fit(t, MAX_ERROR_CHARS));
                }
            }
            Msg::JobExited(code) => {
                let prev = self.running.take();
                if prev == Some(Preset::Tcp) {
                    self.tcp_state.listening = false;
                    self.tcp_state.log_clients = 0;
                }
                if let Some(c) = code {
                    if c != 0 {
                        self.toast = self
                            .last_error
                            .clone()
                            .unwrap_or_else(|| format!("Exited ({c})"));
                    } else if prev == Some(Preset::Sweep) && self.sweep.sweep_count > 0 {
                        self.toast = format!("{} sweeps done", self.sweep.sweep_count);
                    } else if prev == Some(Preset::Sweep) {
                        self.toast = "Sweep done".into();
                    }
                }
            }
            Msg::AudioEnded(outcome, err_msg) => {
                if self.running == Some(Preset::Audio) {
                    self.running = None;
                }
                if let Some(err) = err_msg {
                    self.last_error = Some(err.clone());
                    self.toast = err;
                } else {
                    match outcome {
                        StreamOutcome::RefusedNoHeadphones => {
                            self.headphones = Some(false);
                            self.toast = PLUG_IN.into();
                        }
                        StreamOutcome::Unplugged => {
                            self.headphones = Some(false);
                            self.follow_output(out);
                            self.toast = HEADPHONES_UNPLUGGED_STOP.into();
                        }
                        StreamOutcome::RefusedPosture | StreamOutcome::PostureBlocked => {
                            self.toast = SPEAKER_BLOCKED.into();
                        }
                        StreamOutcome::RefusedHardware | StreamOutcome::Failed => {
                            self.toast = "Audio stream failed".into();
                        }
                        StreamOutcome::Stopped => self.toast = "Hidden: sound off".into(),
                        StreamOutcome::Done => {}
                    }
                }
            }
            Msg::Saved(res) => {
                self.toast = match res {
                    Ok((path, mode)) => {
                        self.storage_mode = mode;
                        let name = path.rsplit('/').next().unwrap_or(&path);
                        if mode == cz_cap::StorageMode::TmpfsFallback {
                            format!("TMP {}", cz_kit::fit(name, 13))
                        } else {
                            format!("Saved {}", cz_kit::fit(name, 11))
                        }
                    }
                    Err(msg) => cz_kit::system::save_error("Save", &msg, 24),
                };
            }
        }
    }

    pub fn softkeys(&self) -> Vec<Softkey> {
        if self.help {
            let mut keys = vec![Softkey::close(true)];
            keys.resize_with(5, Softkey::none);
            return keys;
        }
        if let Some(qr) = &self.qr {
            return vec![
                Softkey::close(true),
                Softkey::none(),
                Softkey::new("ToHub"),
                Softkey::none(),
                if qr.save_stem.is_some() {
                    Softkey::new("Save")
                } else {
                    Softkey::none()
                },
            ];
        }
        let sdr_ok = self.sdr_ready();
        match self.view {
            View::Ism => {
                let running = self.running == Some(Preset::Ism);
                vec![
                    Softkey::close(false),
                    Softkey::new("Mode"),
                    Softkey::new("Freq"),
                    Softkey::new("Save").enabled(!self.ism.raw_lines.is_empty()),
                    if !sdr_ok {
                        Softkey::new("Check")
                    } else if running {
                        Softkey::new("Stop").active(true)
                    } else {
                        Softkey::new("Sniff").enabled(self.hw.tools.rtl_433)
                    },
                ]
            }
            View::IsmDetail => {
                let running = self.running == Some(Preset::Ism);
                let has_ev = self.selected_ism_event().is_some();
                vec![
                    Softkey::close(true),
                    Softkey::new("QR").enabled(has_ev),
                    Softkey::new("ToHub").enabled(has_ev),
                    Softkey::new("Save").enabled(!self.ism.raw_lines.is_empty()),
                    if running {
                        Softkey::new("Stop").active(true)
                    } else {
                        Softkey::new("Sniff").enabled(sdr_ok && self.hw.tools.rtl_433)
                    },
                ]
            }
            View::Sweep => {
                let running = self.running == Some(Preset::Sweep);
                let has_bins = self.sweep.snapshot().has_bins;
                vec![
                    Softkey::close(false),
                    Softkey::new("Mode"),
                    Softkey::new("Band"),
                    Softkey::new("Save").enabled(has_bins),
                    if !sdr_ok {
                        Softkey::new("Check")
                    } else if running {
                        Softkey::new("Stop").active(true)
                    } else {
                        Softkey::new("Sweep").enabled(self.hw.tools.rtl_power)
                    },
                ]
            }
            View::SweepDetail => {
                let running = self.running == Some(Preset::Sweep);
                let has_bins = self.sweep.snapshot().has_bins;
                vec![
                    Softkey::close(true),
                    Softkey::new("Jump").enabled(self.target_sweep_freq_hz().is_some()),
                    Softkey::new("ToHub").enabled(self.sweep.peak_freq_hz.is_some()),
                    Softkey::new("Save").enabled(has_bins),
                    if running {
                        Softkey::new("Stop").active(true)
                    } else {
                        Softkey::new("Sweep").enabled(sdr_ok && self.hw.tools.rtl_power)
                    },
                ]
            }
            View::SweepHandoff => vec![
                Softkey::close(true),
                Softkey::new("Audio"),
                Softkey::new("Sniff"),
                Softkey::new("433CLI"),
                Softkey::new("FmCLI"),
            ],
            View::Audio => {
                let running = self.running == Some(Preset::Audio);
                let speaker = if self.speaker {
                    Softkey::new("Spk:ON").active(true)
                } else {
                    Softkey::new("Spk:OFF")
                };
                vec![
                    Softkey::close(false),
                    Softkey::new("Mode"),
                    Softkey::new("Demod"),
                    speaker.enabled(sdr_ok),
                    if !sdr_ok {
                        Softkey::new("Check")
                    } else if running {
                        Softkey::new("Stop").active(true)
                    } else {
                        Softkey::new("Listen").enabled(self.hw.tools.rtl_fm)
                    },
                ]
            }
            View::Tcp => {
                let running = self.running == Some(Preset::Tcp);
                vec![
                    Softkey::close(false),
                    Softkey::new("Mode"),
                    bind_toggle_softkey(self.tcp_bind, &self.endpoints, running, self.passive),
                    Softkey::new("QR").enabled(self.tcp_has_active_ip()),
                    if !sdr_ok {
                        Softkey::new("Check")
                    } else {
                        stream_softkey(
                            self.tcp_bind,
                            running,
                            sdr_ok
                                && self.hw.tools.rtl_tcp
                                && (self.tcp_has_active_ip() || self.passive),
                            self.passive,
                        )
                    },
                ]
            }
        }
    }

    pub fn chips(&self) -> Vec<Chip> {
        let mut chips = Vec::new();
        if let Some(d) = self.hw.primary_device() {
            if d.dvb_claimed {
                chips.push(Chip::new("[DVB LOCK]", Tone::Warn));
            }
        } else {
            chips.push(Chip::new("[NO SDR]", Tone::Warn));
        }
        if self.passive {
            chips.push(Chip::new("[PASSIVE]", Tone::Warn));
        } else if self.running.is_some() {
            chips.push(Chip::new("[RX LIVE]", Tone::Ok));
        } else {
            chips.push(Chip::new("[IDLE]", Tone::Ok));
        }
        let storage_tone = match self.storage_mode {
            cz_cap::StorageMode::Vault => Tone::Ok,
            cz_cap::StorageMode::TmpfsFallback => Tone::Warn,
            cz_cap::StorageMode::Local => Tone::Dim,
        };
        chips.push(Chip::new(self.storage_mode.label(), storage_tone));
        chips
    }

    pub fn sweep_view(&self) -> SweepRenderModel {
        let band = self.current_band();
        let mut snap = self.sweep.snapshot();
        if let Some(cur) = self.sweep_cursor {
            for (i, b) in snap.bars.iter_mut().enumerate() {
                b.is_peak = i == cur;
            }
        }
        let callout = if let Some(cur) = self.sweep_cursor {
            let hz = self.sweep.bar_center_hz(cur);
            match self.sweep.bar_db(cur) {
                Some(db) => format!("Cur {} {db:.1}dB (/ Jump)", format_freq_mhz(hz as f64)),
                None => format!("Cur {} (/ Jump)", format_freq_mhz(hz as f64)),
            }
        } else if let (Some(hz), Some(pk), Some(flr)) =
            (snap.peak_freq_hz, snap.peak_db, snap.floor_db)
        {
            format!("Pk {} {pk:.1}dB Flr {flr:.0}dB", format_freq_mhz(hz))
        } else if let Some(err) = &self.last_error {
            err.clone()
        } else if !self.hw.tools.rtl_power {
            "rtl_power missing (apt install rtl-sdr)".into()
        } else {
            band.range.to_string()
        };
        let callout_tone = if self.last_error.is_some() {
            Tone::Bad
        } else if snap.peak_freq_hz.is_some() {
            Tone::Accent
        } else if !self.hw.tools.rtl_power {
            Tone::Warn
        } else {
            Tone::Dim
        };
        let (status_tag, status_tone) = if self.running == Some(Preset::Sweep) {
            (format!("#{} LIVE", self.sweep.sweep_count), Tone::Ok)
        } else if snap.has_bins {
            (format!("#{} HOLD", self.sweep.sweep_count), Tone::Warn)
        } else {
            ("IDLE".into(), Tone::Dim)
        };
        SweepRenderModel {
            callout,
            callout_tone,
            status_tag,
            status_tone,
            axis_start: band.axis.0.into(),
            axis_mid: band.axis.1.into(),
            axis_stop: band.axis.2.into(),
            snapshot: snap,
        }
    }

    fn tcp_items(&self) -> Vec<Kv> {
        let addr = self.tcp_bind.endpoint_addr(&self.endpoints);
        let uri = self.tcp_bind.connect_uri(&self.endpoints);
        let running = self.running == Some(Preset::Tcp);
        let clients = self.active_tcp_clients();
        let (clients_text, clients_tone) = if !running {
            ("Stopped (passive idle)".into(), Tone::Dim)
        } else if clients > 0 {
            (format!("{clients} connected"), Tone::Ok)
        } else if self.tcp_state.listening {
            ("0 waiting (listening)".into(), Tone::Accent)
        } else {
            ("Starting rtl_tcp...".into(), Tone::Accent)
        };
        let (exp_text, exp_tone) = match self.tcp_bind {
            TcpBind::UsbGadget => ("USB-C gadget offload only", Tone::Ok),
            TcpBind::Lan(_) if self.passive => ("LAN locked by Passive", Tone::Warn),
            TcpBind::Lan(_) => ("Explicit LAN interface IP", Tone::Warn),
        };
        let dev_text = match self.hw.usable_device() {
            Some(d) => format!("{} ({})", d.product, d.vid_pid()),
            None => "No usable RTL2832U".into(),
        };
        let log_line = if let Some(err) = &self.last_error {
            (err.clone(), Tone::Bad)
        } else if !self.tcp_state.last_line.is_empty() {
            (self.tcp_state.last_line.clone(), Tone::Dim)
        } else if !self.hw.tools.rtl_tcp {
            ("rtl_tcp missing (apt install rtl-sdr)".into(), Tone::Warn)
        } else {
            (format!("rtl_tcp -a {} -p {RTL_TCP_PORT}", self.tcp_bind.ip_string(&self.endpoints)), Tone::Dim)
        };
        let bind_note = match self.tcp_bind {
            TcpBind::UsbGadget if self.endpoints.usb_gadget_up => format!("{addr} (USB0 UP)"),
            TcpBind::UsbGadget => format!("{addr} (USB0 down)"),
            TcpBind::Lan(_) => format!("{addr} ({})", self.tcp_bind.iface_label(&self.endpoints)),
        };
        vec![
            Kv::new("Bind", bind_note).tone(Tone::Accent),
            Kv::new("Connect", format!("rtl_tcp={addr}")).tone(Tone::Fg),
            Kv::new("URI", uri).tone(Tone::Fg),
            Kv::new("Clients", clients_text).tone(clients_tone),
            Kv::new("Expose", exp_text).tone(exp_tone),
            Kv::new("Device", dev_text).tone(Tone::Dim),
            Kv::new("Log", log_line.0).tone(log_line.1),
            Kv::new("Guard", "Never on 0.0.0.0").tone(Tone::Dim),
        ]
    }

    pub fn render(&self) -> Screen {
        self.render_view().keep_awake(self.running.is_some())
    }

    fn render_help(&self) -> Screen {
        let items = [
            Kv::new("What", "Receive with an RTL-SDR dongle"),
            Kv::new("Modes", "ISM packets, sweep, audio, IQ server"),
            Kv::new("Enter", "Shows a whole event or IQ server row"),
            Kv::new("Audio", "Default HP (80%); [7] SPK (50%, Stealth off)"),
            Kv::new("Sweep", "Up/Down cursor; Enter -> Jump to Audio/CLI"),
            Kv::new("Posture", "Stealth/Passive block SPK; Passive locks LAN IQ"),
        ];
        Screen {
            title: "Help".into(),
            softkeys: self.softkeys(),
            body: Body::Detail(
                Detail::windowed("Radio SDR Help", &self.help_nav, &items).key_w(62),
            ),
            ..Default::default()
        }
    }

    fn render_view(&self) -> Screen {
        if self.help {
            return self.render_help();
        }
        if let Some(qr) = &self.qr {
            if let Ok((qv, _)) = cz_kit::qr::build_qr_view(
                &qr.heading,
                &qr.kind,
                &qr.file_name,
                &qr.payload,
                qr.frame_idx,
                &qr.preview,
            ) {
                return Screen {
                    title: "QR Share".into(),
                    chips: self.chips(),
                    softkeys: self.softkeys(),
                    busy: self.running.is_some(),
                    progress: String::new(),
                    toast: self.toast.clone(),
                    search_view: false,
                    body: Body::Qr(qv),
                    popup: None,
                    keep_awake: false,
                };
            }
        }
        let sdr_ok = self.sdr_ready();
        let busy = self.running.is_some();
        let (title, body) = match self.view {
            View::Ism if !sdr_ok => {
                let items = self.hw.header_items();
                let mut nav = self.hw_nav;
                nav.set_len(items.len());
                (
                    "No SDR".into(),
                    Body::Detail(
                        Detail::windowed("RTL-SDR absent | 14P mux & rail status", &nav, &items)
                            .key_w(64),
                    ),
                )
            }
            View::Ism => {
                let freq_short = self.ism_freq_short();
                let desc = if self.ism_custom_hz.is_some() {
                    "Sweep Peak"
                } else {
                    self.current_freq().desc
                };
                let header = format!(
                    "{freq_short} {desc} | {} dev / {} pkt",
                    self.ism.events.len(),
                    self.ism.total_frames
                );
                let empty = if let Some(err) = &self.last_error {
                    err.clone()
                } else if self.running == Some(Preset::Ism) {
                    format!("Listening on {freq_short} (rtl_433)...")
                } else if !self.hw.tools.rtl_433 {
                    "rtl_433 missing (apt install rtl-433)".into()
                } else {
                    "No packets yet".into()
                };
                let events = &self.ism.events;
                (
                    "ISM Sniff".into(),
                    Body::Table(
                        Table::windowed(ISM_COLS, &self.ism_nav, |i| {
                            let ev = &events[i];
                            Row::new([
                                fit_px(&ev.model, 112),
                                fit_px(&ev.id_cell(), 54),
                                fit_px(&ev.telemetry_short, 98),
                                ev.hits_cell(),
                            ])
                            .sub(fit_px(&ev.sub_line(), 296))
                            .tone(if ev.battery_low { Tone::Warn } else { Tone::Fg })
                        })
                        .compact(false)
                        .header(header)
                        .empty(empty),
                    ),
                )
            }
            View::IsmDetail => {
                let items = self
                    .selected_ism_event()
                    .map(IsmEvent::detail_items)
                    .unwrap_or_default();
                let mut nav = self.ism_detail_nav;
                nav.set_len(items.len());
                (
                    "ISM Detail".into(),
                    Body::Detail(
                        Detail::windowed("rtl_433 event", &nav, &items)
                            .key_w(58),
                    ),
                )
            }
            View::Sweep if !sdr_ok => {
                let items = self.hw.header_items();
                let mut nav = self.hw_nav;
                nav.set_len(items.len());
                (
                    "No SDR".into(),
                    Body::Detail(
                        Detail::windowed("RTL-SDR absent | 14P mux & rail status", &nav, &items)
                            .key_w(64),
                    ),
                )
            }
            View::Sweep => {
                let items = Vec::new();
                let mut nav = ListNav::detail();
                nav.set_len(0);
                (
                    "Sweep Bar".into(),
                    Body::Detail(Detail::windowed("", &nav, &items)),
                )
            }
            View::SweepDetail => {
                let items = self.sweep.detail_items();
                let mut nav = self.sweep_detail_nav;
                nav.set_len(items.len());
                (
                    "Sweep Info".into(),
                    Body::Detail(
                        Detail::windowed("rtl_power stats", &nav, &items)
                            .key_w(54),
                    ),
                )
            }
            View::SweepHandoff => {
                let hz = self.target_sweep_freq_hz().unwrap_or(433_920_000);
                let mhz = format_freq_mhz(hz as f64);
                let auto_demod = AudioDemod::for_freq_hz(hz);
                let rows = [
                    (
                        format!("Audio RX ({})", auto_demod.label()),
                        format!("Listen to {mhz}"),
                        "[5]",
                    ),
                    (
                        "ISM Sniff (rtl_433)".to_string(),
                        format!("Decode sensors & fobs at {mhz}"),
                        "[6]",
                    ),
                    (
                        "Terminal: rtl_433 CLI".to_string(),
                        format!("Open rtl_433 -f {hz} in cz-term"),
                        "[7]",
                    ),
                    (
                        "Terminal: rtl_fm CLI".to_string(),
                        format!("Open rtl_fm -f {hz} -M {} in cz-term", auto_demod.rtl_fm_mod_flag()),
                        "[8]",
                    ),
                ];
                let tag = if self.sweep_cursor.is_some() {
                    "Cursor"
                } else {
                    "Peak"
                };
                (
                    "Peak Jump".into(),
                    Body::Table(
                        Table::windowed(HANDOFF_COLS, &self.handoff_nav, |i| {
                            Row::new([rows[i].0.clone()])
                                .sub(fit_px(&rows[i].1, 294))
                                .badge(rows[i].2, Tone::Accent)
                        })
                        .header(format!("{tag} {mhz} | Reaps rtl_power first"))
                        .badge(276, 32),
                    ),
                )
            }
            View::Audio if !sdr_ok => {
                let items = self.hw.header_items();
                let mut nav = self.hw_nav;
                nav.set_len(items.len());
                (
                    "No SDR".into(),
                    Body::Detail(
                        Detail::windowed("RTL-SDR absent | 14P mux & rail status", &nav, &items)
                            .key_w(64),
                    ),
                )
            }
            View::Audio => {
                let native = self.hw.tools.librtlsdr;
                let items = self.audio_cfg.detail_items(
                    self.can_play_audio(),
                    self.running == Some(Preset::Audio),
                    self.hw.tools.rtl_fm,
                    native,
                    self.last_error.as_deref(),
                );
                let mut nav = self.audio_nav;
                nav.set_len(items.len());
                let rate_khz = self.audio_cfg.demod.active_pcm_rate_hz(native) / 1_000;
                let out_label = match self.audio_cfg.output {
                    AudioOutput::Headphones => "Headphones",
                    AudioOutput::Speaker => "SPEAKER",
                };
                let heading = format!("RTL-SDR {rate_khz} kHz -> pw-cat | Out: {out_label}");
                (
                    "Audio RX".into(),
                    Body::Detail(Detail::windowed(heading, &nav, &items).key_w(58)),
                )
            }
            View::Tcp if !sdr_ok => {
                let items = self.hw.header_items();
                let mut nav = self.hw_nav;
                nav.set_len(items.len());
                (
                    "No SDR".into(),
                    Body::Detail(
                        Detail::windowed("RTL-SDR absent | 14P mux & rail status", &nav, &items)
                            .key_w(64),
                    ),
                )
            }
            View::Tcp => {
                let items = self.tcp_items();
                let mut nav = self.tcp_nav;
                nav.set_len(items.len());
                (
                    "IQ Server".into(),
                    Body::Detail(
                        Detail::windowed(
                            "rtl_tcp offload | default 10.55.0.1:1234",
                            &nav,
                            &items,
                        )
                        .key_w(54),
                    ),
                )
            }
        };

        let _ = (ism::MAX_ISM_EVENTS, sweep::HIST_BARS, tcp::RTL_TCP_PORT);

        Screen {
            title,
            chips: self.chips(),
            softkeys: self.softkeys(),
            busy,
            progress: String::new(),
            toast: self.toast.clone(),
            search_view: self.search_view(),
            body,
            popup: None,
            keep_awake: false,
        }
        .with_popup(&self.popup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::{HeaderGuidance, SdrDevice, ToolBins};
    use cz_cap::{LockStatus, RailStatus};
    use std::path::PathBuf;

    fn mock_hw(with_sdr: bool) -> HardwareStatus {
        HardwareStatus {
            devices: if with_sdr {
                vec![SdrDevice {
                    index: 0,
                    usb_id: "1-1.2".into(),
                    busnum: 1,
                    devnum: 2,
                    vid: "0bda".into(),
                    pid: "2838".into(),
                    product: "RTL2838UHIDIR".into(),
                    serial: "00000001".into(),
                    dvb_claimed: false,
                }]
            } else {
                Vec::new()
            },
            rails: RailStatus {
                ext_5v_out: Some(false),
                ext_usb_gpio_fun: Some(false),
                ..Default::default()
            },
            cap_lock: LockStatus {
                locked: false,
                holder: None,
                owner: None,
                path: PathBuf::from("/tmp/none"),
            },
            spi0_nfc_present: false,
            guidance: HeaderGuidance::NeedsUsbMuxAnd5v,
            tools: ToolBins {
                rtl_433: true,
                rtl_power: true,
                rtl_fm: true,
                rtl_tcp: true,
                librtlsdr: true,
            },
        }
    }

    #[test]
    fn switching_presets_always_stops_active_job() {
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![],
        };
        let mut m = Model::new(mock_hw(true), eps, false, 1_796_311_800);
        let mut out = Vec::new();
        assert!(m.running.is_none());

        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Ism));
        assert!(matches!(out.last(), Some(Effect::StartIsm { .. })));

        out.clear();
        m.key(DeckKey::Soft(1), &mut out);
        assert_eq!(m.view, View::Sweep);
        assert_eq!(m.running, None);
        assert!(out.contains(&Effect::StopJob));
    }

    #[test]
    fn passive_stops_running_lan_tcp_listener() {
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![tcp::LanEndpoint {
                iface: "lan0".into(),
                ip: "10.0.20.15".parse().unwrap(),
            }],
        };
        let mut m = Model::new(mock_hw(true), eps.clone(), false, 1_796_311_800);
        let mut out = Vec::new();
        m.key(DeckKey::Soft(1), &mut out);
        m.key(DeckKey::Soft(1), &mut out);
        m.key(DeckKey::Soft(1), &mut out);
        assert_eq!(m.view, View::Tcp);

        m.key(DeckKey::Soft(2), &mut out);
        assert_eq!(m.tcp_bind, TcpBind::Lan(0));
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Tcp));

        out.clear();
        m.apply(
            Msg::EnvRefreshed {
                hw: mock_hw(true),
                endpoints: eps,
                tcp_proc_clients: 0,
                posture: Posture::Passive,
                headphones: Some(false),
                speaker: false,
                storage_mode: cz_cap::StorageMode::Local,
                now_unix: 1_796_311_801,
            },
            &mut out,
        );
        assert!(out.contains(&Effect::StopJob));
        assert_eq!(m.running, None);
        assert_eq!(m.tcp_bind, TcpBind::UsbGadget);
        assert!(m.toast.contains("Passive"));
    }

    #[test]
    fn missing_rtl_binaries_surface_clean_status_without_spawning() {
        let mut hw = mock_hw(true);
        hw.tools = ToolBins::default();
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![],
        };
        let mut m = Model::new(hw, eps, false, 1_796_311_800);
        let mut out = Vec::new();

        let ism_screen = m.render();
        match &ism_screen.body {
            Body::Table(t) => assert!(t.empty.contains("rtl_433 missing"), "{}", t.empty),
            _ => panic!("expected ISM table view"),
        }
        assert!(!ism_screen.softkeys[4].enabled);
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.toast, "rtl_433 not installed");
        assert!(out.is_empty());

        m.view = View::Sweep;
        let sw = m.sweep_view();
        assert!(sw.callout.contains("rtl_power missing"), "{}", sw.callout);
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.toast, "rtl_power not installed");
        assert!(out.is_empty());

        m.view = View::Tcp;
        let tcp_screen = m.render();
        match &tcp_screen.body {
            Body::Detail(d) => assert!(
                d.items.iter().any(|kv| kv.value.contains("rtl_tcp missing")),
                "{:?}",
                d.items
            ),
            _ => panic!("expected TCP detail view"),
        }
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.toast, "rtl_tcp not installed");
        assert!(out.is_empty());
    }

    #[test]
    fn help_opens_over_a_view_and_goes_back_to_it() {
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![],
        };
        let mut m = Model::new(mock_hw(true), eps, false, 1_796_311_800);
        let mut out = Vec::new();
        m.key(DeckKey::Soft(1), &mut out);
        out.clear();
        m.key(DeckKey::Help, &mut out);
        assert!(!m.show_sweep_canvas());
        assert_eq!(m.softkeys()[0].label, "Back");
        assert!(m.softkeys()[1..].iter().all(|k| k.label.is_empty()));
        m.key(DeckKey::Soft(0), &mut out);
        assert!(m.show_sweep_canvas() && out.is_empty());
    }

    #[test]
    fn audio_refuses_with_no_output_and_sweep_handoff_stops_rtl_power_first() {
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![],
        };
        let mut m = Model::new(mock_hw(true), eps.clone(), false, 1_796_311_800);
        (m.headphones, m.speaker) = (Some(false), false);
        let mut out = Vec::new();

        m.view = View::Sweep;
        m.sweep_band_idx = 4;
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Sweep));
        out.clear();
        m.sweep.feed_line(
            "2026-12-22, 10:20:00, 99000000, 100000000, 500000, 100, -82.0, -34.0",
        );
        m.key(DeckKey::Search, &mut out);
        assert_eq!(m.view, View::SweepHandoff);

        m.key(DeckKey::Soft(1), &mut out);
        assert_eq!(m.view, View::Audio);
        assert_eq!(m.audio_cfg.demod, AudioDemod::Wbfm);
        assert!(out.contains(&Effect::StopJob));
        assert!(!out.iter().any(|e| matches!(e, Effect::StartAudio { .. })));
        assert_eq!(m.toast, PLUG_IN);

        out.clear();
        m.headphones = Some(true);
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Audio));
        assert!(out.iter().any(|e| matches!(e, Effect::StartAudio { .. })));

        out.clear();
        m.apply(
            Msg::EnvRefreshed {
                hw: mock_hw(true),
                endpoints: eps,
                tcp_proc_clients: 0,
                posture: Posture::Passive,
                headphones: Some(false),
                speaker: false,
                storage_mode: cz_cap::StorageMode::Local,
                now_unix: 1_796_311_805,
            },
            &mut out,
        );
        assert!(out.contains(&Effect::StopJob));
        assert_eq!(m.running, None);
        assert_eq!(m.toast, HEADPHONES_UNPLUGGED_STOP);
    }

    #[test]
    fn audio_plays_where_the_headphones_and_the_setting_say() {
        let mut m = ready_model();
        m.view = View::Audio;
        let env = |m: &mut Model, headphones: bool, speaker: bool, posture: Posture| {
            let mut out = Vec::new();
            let env = Msg::EnvRefreshed {
                hw: mock_hw(true),
                endpoints: m.endpoints.clone(),
                tcp_proc_clients: 0,
                posture,
                headphones: Some(headphones),
                speaker,
                storage_mode: cz_cap::StorageMode::Local,
                now_unix: 1_796_311_810,
            };
            m.apply(env, &mut out);
            out
        };
        let press = |m: &mut Model, key: DeckKey| {
            let mut out = Vec::new();
            m.key(key, &mut out);
            out
        };
        let listen = |m: &mut Model| {
            press(m, DeckKey::Soft(4)).into_iter().find_map(|e| match e {
                Effect::StartAudio { cfg, .. } => Some((cfg.output, cfg.volume_pct())),
                _ => None,
            })
        };
        let playing = |m: &Model| m.running == Some(Preset::Audio);

        env(&mut m, false, true, Posture::Off);
        assert_eq!(listen(&mut m), Some((AudioOutput::Speaker, 50)));
        press(&mut m, DeckKey::Down);
        let up = press(&mut m, DeckKey::Right);
        assert_eq!(up, [Effect::SetAudioVolume(60)], "live");
        // Headphones go in: the driver moves the sound, with a volume of its own.
        let out = env(&mut m, true, true, Posture::Off);
        assert_eq!(out, [Effect::SetAudioVolume(80)]);
        assert!(playing(&m));
        // Stealth does not touch headphones.
        assert_eq!(env(&mut m, true, true, Posture::Stealth), []);
        let out = env(&mut m, false, true, Posture::Off);
        assert_eq!(out, [Effect::SetAudioVolume(60), Effect::StopJob]);
        assert_eq!(m.toast, HEADPHONES_UNPLUGGED_STOP);

        for posture in [Posture::Stealth, Posture::Passive] {
            env(&mut m, false, true, Posture::Off);
            assert!(listen(&mut m).is_some());
            assert_eq!(env(&mut m, false, true, posture), [Effect::StopJob]);
            assert_eq!(m.toast, SPEAKER_BLOCKED);
            assert_eq!(listen(&mut m), None);
            assert_eq!(m.toast, SPEAKER_BLOCKED);
        }

        env(&mut m, false, false, Posture::Off);
        assert_eq!(listen(&mut m), None);
        assert_eq!(m.toast, PLUG_IN);
        assert_eq!(press(&mut m, DeckKey::Search), [], "the terminal has no output either");
        assert_eq!(m.toast, PLUG_IN);
    }

    #[test]
    fn the_speaker_key_changes_the_setting_of_the_device() {
        let mut m = ready_model();
        m.view = View::Audio;
        m.posture = Posture::Off;
        (m.headphones, m.speaker) = (Some(false), false);
        m.follow_output(&mut Vec::new());
        let press = |m: &mut Model, slot: u8| {
            let mut out = Vec::new();
            m.key(DeckKey::Soft(slot), &mut out);
            out
        };
        assert_eq!(m.render().softkeys[3].label, "Spk:OFF");
        let on = press(&mut m, 3);
        assert_eq!(on, [Effect::SetSpeaker(true), Effect::SetAudioVolume(50)]);
        assert_eq!(m.toast, "Speaker on (all apps)");
        assert_eq!(m.render().softkeys[3].label, "Spk:ON");

        press(&mut m, 4);
        assert_eq!(m.running, Some(Preset::Audio));
        let off = press(&mut m, 3);
        let quiet_first = [
            Effect::SetSpeaker(false),
            Effect::StopJob,
            Effect::SetAudioVolume(80),
        ];
        assert_eq!(off, quiet_first);
        assert_eq!(m.running, None);

        // In headphones the sound goes on.
        m.headphones = Some(true);
        press(&mut m, 4);
        for on in [true, false] {
            assert_eq!(press(&mut m, 3), [Effect::SetSpeaker(on)]);
            assert_eq!(m.running, Some(Preset::Audio));
        }

        m.posture = Posture::Stealth;
        assert_eq!(press(&mut m, 3), []);
        assert_eq!((m.speaker, m.toast.as_str()), (false, SPEAKER_BLOCKED));
    }

    fn ready_model() -> Model {
        let eps = NetEndpoints {
            usb_gadget_up: true,
            lan_ifaces: vec![],
        };
        Model::new(mock_hw(true), eps, false, 1_796_311_800)
    }

    fn swept(view: View) -> Model {
        let mut m = ready_model();
        m.view = view;
        m.sweep
            .feed_line("2026-12-22, 10:20:00, 433000000, 435000000, 500000, 100, -82, -34, -80, -81");
        m
    }

    #[test]
    fn a_running_receiver_keeps_the_panel_lit_in_every_view() {
        let mut m = ready_model();
        assert!(!m.render().keep_awake);
        for preset in [Preset::Ism, Preset::Tcp] {
            m.running = Some(preset);
            assert!(m.render().keep_awake);
            m.help = true;
            assert!(m.render().keep_awake);
            m.help = false;
        }
        m.running = None;
        assert!(!m.render().keep_awake);
    }

    #[test]
    fn slash_jumps_and_digits_stay_shortcuts() {
        use cz_kit::keys::{map, KeyCtx};
        let press = |m: &mut Model, text: &str| {
            let ctx = KeyCtx {
                input_focused: false,
                search_view: m.search_view(),
            };
            let mut out = Vec::new();
            if let Some(key) = map(text, false, ctx) {
                m.key(key, &mut out);
            }
            out
        };
        for from in [View::Sweep, View::SweepDetail] {
            let mut m = swept(from);
            assert!(m.render().search_view);
            press(&mut m, "/");
            assert_eq!(m.view, View::SweepHandoff);
            // A terminal takes over, and the way back is the view that you came from.
            let out = press(&mut m, "7");
            assert!(matches!(out[..], [Effect::OpenTerm(TermTemplate::Rtl433 { .. })]));
            assert_eq!(m.view, from);
        }

        let mut m = ready_model();
        m.view = View::Audio;
        m.headphones = Some(true);
        let out = press(&mut m, "/");
        assert!(matches!(out[..], [Effect::OpenTerm(TermTemplate::RtlFm { .. })]));
        press(&mut m, "5");
        assert_eq!(m.view, View::Tcp);
    }

    #[test]
    fn back_leads_back_but_never_out() {
        for view in [View::Ism, View::Sweep, View::Audio, View::Tcp] {
            let mut m = ready_model();
            m.view = view;
            let mut out = Vec::new();
            m.key(DeckKey::Back, &mut out);
            assert!(out.is_empty() && m.view == view, "{view:?}");
            m.key(DeckKey::Soft(0), &mut out);
            assert!(out.contains(&Effect::Quit), "{view:?}");
        }
    }

    #[test]
    fn a_detail_keeps_its_band_and_enter_opens_the_handoff() {
        let mut m = swept(View::SweepDetail);
        let mut out = Vec::new();
        m.key(DeckKey::Right, &mut out);
        assert!(out.is_empty() && m.sweep_band_idx == 0 && m.sweep.snapshot().has_bins);
        m.key(DeckKey::Enter, &mut out);
        assert_eq!(m.view, View::SweepHandoff);
        m.key(DeckKey::Back, &mut out);
        assert_eq!(m.view, View::SweepDetail);
        assert_eq!(m.sweep_view().axis_mid, "434.0M");
    }

    #[test]
    fn a_full_event_list_moves_under_neither_cursor_nor_detail() {
        let mut m = ready_model();
        let line = |id: usize| format!(r#"{{"model":"Dev","id":{id},"data":"aa"}}"#);
        let mut out = Vec::new();
        m.apply(Msg::IsmBatch((0..ism::MAX_ISM_EVENTS).map(line).collect()), &mut out);
        m.ism_nav.select(20);
        m.key(DeckKey::Enter, &mut out);
        let open = m.render().text();
        assert!(open.contains("20"), "{open}");

        m.apply(Msg::IsmBatch((100..105).map(line).collect()), &mut out);
        assert_eq!((m.ism_nav.sel, m.render().text()), (15, open.clone()));
        m.apply(Msg::IsmBatch((200..260).map(line).collect()), &mut out);
        assert_eq!(m.render().text(), open, "its device left the list");
        m.key(DeckKey::Right, &mut out);
        assert_eq!(m.ism_freq_idx, 0);

        // Packets of the last frequency do not go into a file of the new one.
        m.key(DeckKey::Back, &mut out);
        m.key(DeckKey::Right, &mut out);
        assert!(m.ism.raw_lines.is_empty() && !m.render().softkeys[3].usable());
    }

    #[test]
    fn enter_opens_the_whole_event_and_the_whole_row() {
        let mut m = ready_model();
        let mut out = Vec::new();
        let long = "ab".repeat(90);
        let line = format!(r#"{{"model":"Dev","id":7,"data":"{long}","mod":"ASK"}}"#);
        m.apply(Msg::IsmBatch(vec![line]), &mut out);
        m.key(DeckKey::Enter, &mut out);
        assert_eq!((m.view, m.popup.is_none()), (View::IsmDetail, true));
        m.key(DeckKey::Enter, &mut out);
        let whole: String =
            m.popup.as_ref().unwrap().lines.iter().map(|l| l.text.as_str()).collect();
        assert!(whole.contains(&long) && whole.contains("mod: ASK"), "{whole}");
        assert!(m.render().text().contains("[Dev 1-"));

        // The window keeps the keys of the view under it.
        m.key(DeckKey::TypeChar('8'), &mut out);
        m.key(DeckKey::Soft(3), &mut out);
        assert!(out.is_empty() && m.running.is_none());
        m.key(DeckKey::Esc, &mut out);
        assert_eq!((m.view, m.popup.is_none()), (View::IsmDetail, true));

        m.view = View::Tcp;
        m.running = Some(Preset::Tcp);
        let error = format!("usb_claim_interface error -6 on {}", "bus 1 port 3 ".repeat(12));
        m.apply(Msg::StderrLine(error.clone()), &mut out);
        m.tcp_nav.select(6);
        m.key(DeckKey::Enter, &mut out);
        let popup = m.popup.as_ref().unwrap();
        let whole: Vec<_> = popup.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!((popup.title.as_str(), whole.join(" ")), ("Log", error.trim_end().into()));
        assert_eq!(m.running, Some(Preset::Tcp), "Enter does not stop the stream");
    }

    #[test]
    fn a_stream_needs_an_address() {
        let mut m = ready_model();
        m.view = View::Tcp;
        assert!(m.render().softkeys[4].usable());
        m.endpoints.usb_gadget_up = false;
        assert!(!m.render().softkeys[4].usable());
        let mut out = Vec::new();
        m.key(DeckKey::Soft(4), &mut out);
        assert!(out.is_empty() && m.running.is_none());
        assert_eq!(m.toast, "Bind IP inactive");

        m.endpoints.usb_gadget_up = true;
        m.key(DeckKey::Soft(3), &mut out);
        let labels: Vec<_> = m.softkeys().into_iter().map(|k| k.label).collect();
        assert_eq!(labels.iter().filter(|l| *l == "ToHub").count(), 1, "{labels:?}");
    }

    #[test]
    fn live_audio_retunes_frequency_squelch_demod_and_gain_without_stopping_stream() {
        use crate::audio::TunerGain;

        let mut m = ready_model();
        m.view = View::Audio;
        m.headphones = Some(true);
        let mut out = Vec::new();
        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Audio));
        assert!(out.iter().any(|e| matches!(e, Effect::StartAudio { .. })));

        out.clear();
        let prev_hz = m.audio_cfg.freq_hz;
        m.key(DeckKey::Right, &mut out);
        assert_eq!(m.audio_cfg.freq_hz, prev_hz + 100_000);
        assert_eq!(out, [Effect::TuneAudio(m.audio_cfg)]);
        assert_eq!(m.running, Some(Preset::Audio));

        m.audio_nav.select(2);
        out.clear();
        m.key(DeckKey::Right, &mut out);
        assert_eq!(m.audio_cfg.squelch, 10);
        assert_eq!(out, [Effect::TuneAudio(m.audio_cfg)]);

        m.audio_nav.select(4);
        out.clear();
        m.key(DeckKey::Right, &mut out);
        assert_eq!(m.audio_cfg.demod, AudioDemod::AirbandAm);
        assert_eq!(out, [Effect::TuneAudio(m.audio_cfg)]);

        m.audio_nav.select(5);
        out.clear();
        m.key(DeckKey::Right, &mut out);
        assert_eq!(m.audio_cfg.gain, TunerGain::Db9);
        assert_eq!(out, [Effect::TuneAudio(m.audio_cfg)]);
        let rendered = m.render().text();
        assert!(rendered.contains("RTL-SDR 48 kHz -> pw-cat"), "{rendered}");
        assert!(rendered.contains("9.0 dB"), "{rendered}");
    }

    #[test]
    fn fallback_am_and_nbfm_report_24000_hz_while_wbfm_and_native_report_48000_hz() {
        let mut m = ready_model();
        m.view = View::Audio;
        m.headphones = Some(true);
        m.hw.tools.librtlsdr = false;
        let mut out = Vec::new();

        m.key(DeckKey::Soft(4), &mut out);
        assert_eq!(m.running, Some(Preset::Audio));
        let wbfm_txt = m.render().text();
        assert!(wbfm_txt.contains("RTL-SDR 48 kHz -> pw-cat"), "{wbfm_txt}");
        assert!(wbfm_txt.contains("LIVE 48000 Hz s16le"), "{wbfm_txt}");

        for demod in [
            AudioDemod::AirbandAm,
            AudioDemod::VhfNbfm,
            AudioDemod::UhfNbfm,
        ] {
            m.audio_cfg = m.audio_cfg.with_demod(demod);
            let txt = m.render().text();
            assert!(txt.contains("RTL-SDR 24 kHz -> pw-cat"), "{demod:?}: {txt}");
            assert!(txt.contains("LIVE 24000 Hz s16le"), "{demod:?}: {txt}");
        }

        m.hw.tools.librtlsdr = true;
        for demod in AudioDemod::ALL {
            m.audio_cfg = m.audio_cfg.with_demod(demod);
            let txt = m.render().text();
            assert!(txt.contains("RTL-SDR 48 kHz -> pw-cat"), "{demod:?}: {txt}");
            assert!(txt.contains("LIVE 48000 Hz s16le"), "{demod:?}: {txt}");
        }
    }
}
