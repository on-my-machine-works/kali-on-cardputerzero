use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bands::{format_mhz, BandPreset};
use crate::cc1101::utc_hms;

pub const MIN_PULSE_US: u32 = 50;
pub const MIN_BURST_PULSES: usize = 6;
/// Pulse pairs that a burst with a known encoding needs to pass [`OokBurst::is_coherent`].
pub const MIN_CODED_PULSES: usize = 12;
/// The same for a burst that only has a regular timing.
pub const MIN_RAW_PULSES: usize = 18;
/// Slicer chatter is this short: it is the noise that the glitch filter lets through.
pub(crate) const MIN_TE_US: u32 = 90;
/// How far a carrier must be above the ambient noise to open a burst. The best of a row of
/// readings of noise gets there too, but its edges have no timing.
pub const NOISE_MARGIN_DB: i16 = 9;
/// A reading this far below the gate of an open burst is not the carrier of its transmitter.
pub const HOLD_HYSTERESIS_DB: i16 = 4;
/// Without a carrier or without edges for so long, a burst is over. Sensors wait up to 30 ms
/// between two frames, and `rtl_433` needs all the frames together.
pub const QUIET_CLOSE_US: u32 = 35_000;
/// What a capture has for its last gap, which has no end.
pub const LAST_GAP_US: u32 = 20_000;
/// The slicer makes such spikes in a gap. A real mark is not so short.
const MAX_SPIKE_US: u32 = 65;
/// No signal ends with one mark after such a gap.
const LONE_MARK_GAP_US: u32 = 8_000;
/// A gap that is longer than those between bits.
const SYNC_GAP_US: u64 = 2_000;
pub const MAX_BURST_PULSES: usize = 3_072;
pub const MAX_BURST_WINDOW_US: u64 = 650_000;
pub const MAX_OOK_BURSTS: usize = 64;
pub const WAVE_INNER_W: i32 = 304;
pub const RTL433_BIN: &str = "/usr/bin/rtl_433";
pub const RTL433_TIMEOUT: Duration = Duration::from_millis(1_800);
pub const RTL433_MAX_STDOUT: usize = 65_536;
const SUB_RAW_PAIRS_PER_LINE: usize = 256;
/// The level of a burst from a file that has none.
pub const NO_RSSI: i16 = i16::MIN;
/// Much more than an event of `rtl_433` has.
const MAX_DECODE_JSON: usize = 4_096;

static NEXT_BURST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_burst_id() -> u64 {
    NEXT_BURST_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PulsePair {
    pub mark_us: u32,
    pub gap_us: u32,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OokEncoding {
    Pwm1To3,
    Pwm1To2,
    Manchester,
    #[default]
    RawOok,
}

impl OokEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pwm1To3 => "PWM ~1:3",
            Self::Pwm1To2 => "PWM ~1:2",
            Self::Manchester => "Manchester",
            Self::RawOok => "Raw OOK",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedCode24 {
    pub code: u32,
    pub repeats: u16,
}

impl FixedCode24 {
    pub fn hex(self) -> String {
        format!("0x{:06X}", self.code & 0xFF_FFFF)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveBar {
    pub x_px: i32,
    pub w_px: i32,
    pub high: bool,
    pub sync: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OokProfile {
    pub pulse_count: usize,
    pub duration_ms: f32,
    pub te_us: u32,
    pub baud_est: u32,
    pub encoding: OokEncoding,
    pub fixed_code: Option<FixedCode24>,
    #[serde(skip)]
    pub wave_bars: Vec<WaveBar>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rtl433Decode {
    pub model: String,
    pub id: Option<String>,
    pub channel: Option<String>,
    pub battery_ok: Option<bool>,
    pub temperature_c: Option<f64>,
    pub humidity: Option<f64>,
    pub pressure_label: Option<String>,
    pub action: Option<String>,
    pub mic: Option<String>,
    pub repeats: u16,
    /// The event with all its fields.
    #[serde(skip)]
    pub json: String,
}

impl Rtl433Decode {
    pub fn header_summary(&self) -> String {
        let mut s = self.model.clone();
        let mut meta = Vec::new();
        if let Some(id) = &self.id {
            meta.push(format!("ID {id}"));
        }
        if let Some(ch) = &self.channel {
            meta.push(format!("Ch {ch}"));
        }
        if !meta.is_empty() {
            s.push_str(&format!(" ({})", meta.join(" · ")));
        }
        s
    }

    pub fn telemetry_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.temperature_c {
            parts.push(format!("{t:.1} C"));
        }
        if let Some(h) = self.humidity {
            if (h - h.round()).abs() < 0.05 {
                parts.push(format!("{:.0}% RH", h.round()));
            } else {
                parts.push(format!("{h:.1}% RH"));
            }
        }
        if let Some(p) = &self.pressure_label {
            parts.push(p.clone());
        }
        if let Some(act) = &self.action {
            parts.push(act.clone());
        }
        if let Some(bat) = self.battery_ok {
            parts.push(if bat { "Bat OK" } else { "Bat LOW" }.into());
        }
        if let Some(mic) = &self.mic {
            parts.push(mic.clone());
        }
        if parts.is_empty() {
            if self.repeats > 1 {
                format!("x{} frames", self.repeats)
            } else {
                "Decoded".into()
            }
        } else {
            parts.join(" · ")
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OokBadge {
    Decoding,
    Rtl433,
    FixedPwm,
    Raw,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OokBurst {
    pub id: u64,
    pub freq_hz: u32,
    pub band: BandPreset,
    pub peak_rssi_dbm: i16,
    pub pulses: Vec<PulsePair>,
    pub profile: OokProfile,
    pub rtl433: Option<Rtl433Decode>,
    #[serde(skip)]
    pub decode_pending: bool,
    /// The receiver was sure that this is not noise.
    #[serde(skip)]
    pub is_strong: bool,
    pub ts: String,
}

impl OokBurst {
    pub fn from_pulses(
        band: BandPreset,
        freq_hz: u32,
        peak_rssi_dbm: i16,
        pulses: Vec<PulsePair>,
        ts: String,
    ) -> Self {
        let profile = OokProfile::analyze(&pulses);
        Self {
            id: next_burst_id(),
            freq_hz,
            band,
            peak_rssi_dbm,
            pulses,
            profile,
            rtl433: None,
            decode_pending: false,
            is_strong: false,
            ts,
        }
    }

    pub fn rssi_dbm(&self) -> Option<i16> {
        (self.peak_rssi_dbm != NO_RSSI).then_some(self.peak_rssi_dbm)
    }

    pub fn rssi_label(&self) -> String {
        self.rssi_dbm().map_or_else(|| "no level".into(), |dbm| format!("{dbm}dBm"))
    }

    /// Whether the timing looks like a transmitter and not like receiver noise. A transmitter
    /// that starts or stops can spoil the pulses at the ends.
    pub fn is_coherent(&self) -> bool {
        if self.is_strong && self.pulses.iter().filter(|p| p.mark_us >= 120).count() >= 14 {
            return true;
        }
        self.is_coherent_as_a_whole() || has_clean_part(&self.pulses)
    }

    fn is_coherent_as_a_whole(&self) -> bool {
        if self.profile.te_us < MIN_TE_US {
            return false;
        }
        let known =
            self.profile.encoding != OokEncoding::RawOok || self.profile.fixed_code.is_some();
        (known && self.pulses.len() >= MIN_CODED_PULSES)
            || (self.pulses.len() >= MIN_RAW_PULSES
                && has_regular_timing(&self.pulses, self.profile.te_us))
    }

    pub fn badge(&self) -> OokBadge {
        if self.rtl433.is_some() {
            OokBadge::Rtl433
        } else if self.decode_pending {
            OokBadge::Decoding
        } else if self.profile.fixed_code.is_some() {
            OokBadge::FixedPwm
        } else {
            OokBadge::Raw
        }
    }

    pub fn row_title(&self) -> String {
        if let Some(d) = &self.rtl433 {
            return d.header_summary();
        }
        if let Some(fc) = self.profile.fixed_code {
            return format!("24-bit PWM {}", fc.hex());
        }
        format!("{} Burst", self.profile.encoding.label())
    }

    pub fn row_subtitle(&self) -> String {
        if let Some(d) = &self.rtl433 {
            return format!("{} · {}", d.telemetry_summary(), self.rssi_label());
        }
        format!(
            "Te {}us · {}p {:.0}ms · {}",
            self.profile.te_us,
            self.profile.pulse_count,
            self.profile.duration_ms,
            self.rssi_label()
        )
    }

    pub fn qr_summary_json(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct QrSummary<'a> {
            ts: &'a str,
            freq_mhz: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            rssi_dbm: Option<i16>,
            pulses: usize,
            duration_ms: f32,
            te_us: u32,
            baud_est: u32,
            encoding: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            fixed24: Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            fixed24_repeats: Option<u16>,
            #[serde(skip_serializing_if = "Option::is_none")]
            rtl433: Option<&'a Rtl433Decode>,
        }
        let summary = QrSummary {
            ts: &self.ts,
            freq_mhz: format_mhz(self.freq_hz),
            rssi_dbm: self.rssi_dbm(),
            pulses: self.profile.pulse_count,
            duration_ms: (self.profile.duration_ms * 10.0).round() / 10.0,
            te_us: self.profile.te_us,
            baud_est: self.profile.baud_est,
            encoding: self.profile.encoding.label(),
            fixed24: self.profile.fixed_code.map(FixedCode24::hex),
            fixed24_repeats: self.profile.fixed_code.map(|f| f.repeats),
            rtl433: self.rtl433.as_ref(),
        };
        let mut out = serde_json::to_vec(&summary).unwrap_or_default();
        if out.len() > 960 {
            let compact = QrSummary {
                rtl433: None,
                ..summary
            };
            out = serde_json::to_vec(&compact).unwrap_or_default();
        }
        out
    }
}

/// Makes `(mark, gap)` pairs of the edges on `GDO0` while the RSSI is above the gate. Spikes and
/// breaks of less than 50 us do not count.
pub struct OokSegmenter {
    in_burst: bool,
    burst_start_ns: u64,
    peak_rssi_dbm: i16,
    cur_rise_ns: Option<u64>,
    pending_mark: Option<(u32, u64)>,
    pulses: Vec<PulsePair>,
    /// Average of the readings of noise, in 1/1024 dB.
    noise_floor: Option<i32>,
    floor_readings: i32,
    open_gate_dbm: i16,
    drop: Option<CarrierDrop>,
}

/// The burst as it was when the carrier went away: what follows is slicer noise.
#[derive(Copy, Clone)]
struct CarrierDrop {
    since_ns: u64,
    pulses: usize,
    last_mark_us: Option<u32>,
}

impl Default for OokSegmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl OokSegmenter {
    pub fn new() -> Self {
        Self {
            in_burst: false,
            burst_start_ns: 0,
            peak_rssi_dbm: -120,
            cur_rise_ns: None,
            pending_mark: None,
            pulses: Vec::new(),
            noise_floor: None,
            floor_readings: 0,
            open_gate_dbm: 0,
            drop: None,
        }
    }

    /// Feeds a reading to the ambient average, which takes a quarter of a second to follow. Only
    /// those below the gate count, and not the gaps of an open burst, so a signal does not raise
    /// its own gate.
    pub fn observe_ambient(&mut self, rssi_dbm: i16, squelch_dbm: i16) {
        let is_loud = self.noise_floor.is_some() && rssi_dbm >= self.gate_dbm(squelch_dbm);
        if self.in_burst || is_loud {
            return;
        }
        let sample = i32::from(rssi_dbm) * 1024;
        self.floor_readings = (self.floor_readings + 1).min(64);
        let floor = self.noise_floor.unwrap_or(sample);
        self.noise_floor = Some(floor + (sample - floor) / self.floor_readings);
    }

    pub fn noise_floor_dbm(&self) -> Option<i16> {
        self.noise_floor.map(|f| (f / 1024) as i16)
    }

    pub fn gate_dbm(&self, squelch_dbm: i16) -> i16 {
        self.noise_floor_dbm()
            .map_or(squelch_dbm, |floor| squelch_dbm.max(floor + NOISE_MARGIN_DB))
    }

    /// The RSSI that keeps the open burst open. `None` without one.
    pub fn hold_dbm(&self) -> Option<i16> {
        self.in_burst.then_some(self.open_gate_dbm - HOLD_HYSTERESIS_DB)
    }

    pub fn open_gate_dbm(&self) -> i16 {
        self.open_gate_dbm
    }

    pub fn reset(&mut self) {
        self.in_burst = false;
        self.burst_start_ns = 0;
        self.peak_rssi_dbm = -120;
        self.cur_rise_ns = None;
        self.pending_mark = None;
        self.pulses.clear();
        self.drop = None;
    }

    pub fn push_edge(
        &mut self,
        rising: bool,
        ts_ns: u64,
        rssi_dbm: i16,
        squelch_dbm: i16,
    ) -> Option<Vec<PulsePair>> {
        let weak = self.hold_dbm().is_some_and(|hold| rssi_dbm < hold);
        if self.in_burst {
            self.peak_rssi_dbm = self.peak_rssi_dbm.max(rssi_dbm);
            if !weak {
                self.drop = None;
            } else if let Some(drop) = self.drop {
                if ts_ns.saturating_sub(drop.since_ns) / 1_000 >= u64::from(QUIET_CLOSE_US) {
                    return self.close_at(drop);
                }
            }
        }
        let gate_dbm = self.gate_dbm(squelch_dbm);
        let out = self.push_pulse_edge(rising, ts_ns, rssi_dbm, gate_dbm);
        if weak && self.in_burst && self.drop.is_none() {
            self.drop = Some(CarrierDrop {
                since_ns: ts_ns,
                pulses: self.pulses.len(),
                last_mark_us: self.pending_mark.map(|(mark_us, _)| mark_us),
            });
        }
        out
    }

    fn close_at(&mut self, drop: CarrierDrop) -> Option<Vec<PulsePair>> {
        self.pulses.truncate(drop.pulses);
        if let Some(mark_us) = drop.last_mark_us {
            self.pulses.push(PulsePair {
                mark_us,
                gap_us: LAST_GAP_US,
            });
        }
        self.take_burst()
    }

    fn push_pulse_edge(
        &mut self,
        rising: bool,
        ts_ns: u64,
        rssi_dbm: i16,
        gate_dbm: i16,
    ) -> Option<Vec<PulsePair>> {
        if rising {
            if self.cur_rise_ns.is_some() {
                return None;
            }
            if let Some((prev_mark_us, prev_fall_ns)) = self.pending_mark {
                let gap_us = (ts_ns.saturating_sub(prev_fall_ns) / 1_000) as u32;
                if gap_us < MIN_PULSE_US {
                    let orig_rise = prev_fall_ns.saturating_sub(u64::from(prev_mark_us) * 1_000);
                    self.pending_mark = None;
                    self.cur_rise_ns = Some(orig_rise);
                    return None;
                }
                if gap_us >= QUIET_CLOSE_US {
                    self.pulses.push(PulsePair {
                        mark_us: prev_mark_us,
                        gap_us: LAST_GAP_US,
                    });
                    self.pending_mark = None;
                    let out = self.take_burst();
                    if rssi_dbm >= gate_dbm {
                        self.start_burst(ts_ns, rssi_dbm, gate_dbm);
                    }
                    return out;
                }
                self.cur_rise_ns = Some(ts_ns);
                return None;
            }
            if !self.in_burst {
                if rssi_dbm < gate_dbm {
                    return None;
                }
                self.start_burst(ts_ns, rssi_dbm, gate_dbm);
            } else {
                self.cur_rise_ns = Some(ts_ns);
            }
            None
        } else {
            let rise_ns = self.cur_rise_ns.take()?;
            let mark_us = (ts_ns.saturating_sub(rise_ns) / 1_000) as u32;
            let in_sync_gap = self.pending_mark.is_some_and(|(_, prev_fall_ns)| {
                rise_ns.saturating_sub(prev_fall_ns) / 1_000 >= SYNC_GAP_US
            });
            let is_weak = self.hold_dbm().is_some_and(|hold| rssi_dbm < hold);
            let spike_us = if in_sync_gap || is_weak { MAX_SPIKE_US } else { MIN_PULSE_US };
            if mark_us < spike_us {
                // `pending_mark` stays, so the gap goes on over the spike.
                if self.pending_mark.is_none() && self.pulses.is_empty() {
                    self.reset();
                }
                return None;
            }
            let clamped_mark = mark_us.min(MAX_BURST_WINDOW_US as u32);
            if let Some((prev_mark_us, prev_fall_ns)) = self.pending_mark.take() {
                let gap_us = (rise_ns.saturating_sub(prev_fall_ns) / 1_000)
                    .max(u64::from(MIN_PULSE_US)) as u32;
                self.pulses.push(PulsePair {
                    mark_us: prev_mark_us,
                    gap_us,
                });
            }
            let elapsed_us = ts_ns.saturating_sub(self.burst_start_ns) / 1_000;
            if self.pulses.len() + 1 >= MAX_BURST_PULSES || elapsed_us >= MAX_BURST_WINDOW_US {
                self.pulses.push(PulsePair {
                    mark_us: clamped_mark,
                    gap_us: LAST_GAP_US,
                });
                return self.take_burst();
            }
            self.pending_mark = Some((clamped_mark, ts_ns));
            None
        }
    }

    pub fn flush_idle(&mut self, now_ns: u64) -> Option<Vec<PulsePair>> {
        if !self.in_burst {
            return None;
        }
        if let Some(rise_ns) = self.cur_rise_ns {
            let held_us = now_ns.saturating_sub(rise_ns) / 1_000;
            if held_us >= MAX_BURST_WINDOW_US {
                self.cur_rise_ns = None;
                if let Some((prev_mark_us, prev_fall_ns)) = self.pending_mark.take() {
                    let gap_us = (rise_ns.saturating_sub(prev_fall_ns) / 1_000)
                        .max(u64::from(MIN_PULSE_US)) as u32;
                    self.pulses.push(PulsePair {
                        mark_us: prev_mark_us,
                        gap_us,
                    });
                }
                self.pulses.push(PulsePair {
                    mark_us: MAX_BURST_WINDOW_US as u32,
                    gap_us: LAST_GAP_US,
                });
                return self.take_burst();
            }
            return None;
        }
        if let Some((prev_mark_us, prev_fall_ns)) = self.pending_mark {
            let quiet_us = now_ns.saturating_sub(prev_fall_ns) / 1_000;
            if quiet_us >= u64::from(QUIET_CLOSE_US) {
                self.pending_mark = None;
                self.pulses.push(PulsePair {
                    mark_us: prev_mark_us,
                    gap_us: LAST_GAP_US,
                });
                return self.take_burst();
            }
        }
        None
    }

    pub fn peak_rssi_dbm(&self) -> i16 {
        self.peak_rssi_dbm
    }

    fn start_burst(&mut self, ts_ns: u64, rssi_dbm: i16, gate_dbm: i16) {
        self.in_burst = true;
        self.open_gate_dbm = gate_dbm;
        self.drop = None;
        self.burst_start_ns = ts_ns;
        self.peak_rssi_dbm = rssi_dbm;
        self.cur_rise_ns = Some(ts_ns);
        self.pending_mark = None;
        self.pulses.clear();
    }

    fn take_burst(&mut self) -> Option<Vec<PulsePair>> {
        let mut pulses = std::mem::take(&mut self.pulses);
        drop_spikes(&mut pulses);
        self.in_burst = false;
        self.burst_start_ns = 0;
        self.cur_rise_ns = None;
        self.pending_mark = None;
        self.drop = None;
        if pulses.len() >= MIN_BURST_PULSES {
            Some(pulses)
        } else {
            None
        }
    }
}

impl OokProfile {
    pub fn analyze(pulses: &[PulsePair]) -> Self {
        if pulses.is_empty() {
            return Self::default();
        }
        let pulse_count = pulses.len();
        let mut total_us = 0u64;
        for (i, p) in pulses.iter().enumerate() {
            total_us += u64::from(p.mark_us);
            let is_trailing_close = i + 1 == pulse_count && p.gap_us >= LAST_GAP_US;
            if !is_trailing_close {
                total_us += u64::from(p.gap_us);
            }
        }
        let duration_ms = (total_us as f64 / 1_000.0) as f32;

        // A file can hold much more than a receiver puts in one burst, and this takes long.
        let pulses = &pulses[..pulse_count.min(MAX_BURST_PULSES)];
        let te_us = estimate_te_us(pulses);
        let (encoding, baud_est) = classify_encoding(pulses, te_us);
        let fixed_code = extract_fixed_pwm24(pulses, te_us);
        let wave_bars = build_wave_bars(pulses, te_us);

        Self {
            pulse_count,
            duration_ms,
            te_us,
            baud_est,
            encoding,
            fixed_code,
            wave_bars,
        }
    }
}

/// Takes out what noise left at the ends of a burst and in its gaps: marks that are much shorter
/// than those of the signal.
fn drop_spikes(pulses: &mut Vec<PulsePair>) {
    let te_us = estimate_te_us(pulses);
    let is_spike = |p: &PulsePair| p.mark_us < te_us * 6 / 10;
    let first = pulses.iter().position(|p| !is_spike(p)).unwrap_or(0);
    let mut kept = Vec::with_capacity(pulses.len());
    let mut rest = &pulses[first..];
    while let Some((&(mut pulse), after)) = rest.split_first() {
        let (spikes, after) = after.split_at(after.iter().take_while(|p| is_spike(p)).count());
        rest = after;
        let whole_us = spikes.iter().fold(pulse.gap_us, |sum, p| sum + p.mark_us + p.gap_us);
        match spikes.last() {
            Some(last) if after.is_empty() => pulse.gap_us = last.gap_us,
            Some(_) if whole_us >= 5 * te_us / 2 => pulse.gap_us = whole_us,
            _ => {
                kept.push(pulse);
                kept.extend_from_slice(spikes);
                continue;
            }
        }
        kept.push(pulse);
    }
    if let [.., before, last] = &mut kept[..] {
        if before.gap_us >= LONE_MARK_GAP_US {
            before.gap_us = last.gap_us;
            kept.pop();
        }
    }
    *pulses = kept;
}

fn estimate_te_us(pulses: &[PulsePair]) -> u32 {
    let mut widths = Vec::with_capacity(pulses.len() * 2);
    for p in pulses {
        if (MIN_PULSE_US..=6_000).contains(&p.mark_us) {
            widths.push(p.mark_us);
        }
        if (MIN_PULSE_US..=6_000).contains(&p.gap_us) {
            widths.push(p.gap_us);
        }
    }
    if widths.is_empty() {
        return pulses.first().map_or(0, |p| p.mark_us);
    }
    widths.sort_unstable();
    let min_support = (widths.len() / 7).max(3);
    for &seed in &widths {
        let lo = (seed * 74) / 100;
        let hi = (seed * 130) / 100;
        let mut sum = 0u64;
        let mut cnt = 0usize;
        for &w in &widths {
            if w < lo {
                continue;
            }
            if w > hi {
                break;
            }
            sum += u64::from(w);
            cnt += 1;
        }
        if cnt >= min_support {
            return ((sum + (cnt as u64 / 2)) / cnt as u64) as u32;
        }
    }
    widths[widths.len() / 4]
}

fn in_band(val: u32, center: u32, lo_pct: u32, hi_pct: u32) -> bool {
    let lo = (center.saturating_mul(lo_pct)) / 100;
    let hi = (center.saturating_mul(hi_pct)) / 100;
    val >= lo && val <= hi
}

fn classify_encoding(pulses: &[PulsePair], te_us: u32) -> (OokEncoding, u32) {
    if te_us == 0 || pulses.len() < MIN_BURST_PULSES {
        return (OokEncoding::RawOok, 0);
    }
    let sync_cut = te_us.saturating_mul(6).max(3_500);
    let mut data_total = 0usize;
    let mut pwm_1_3 = 0usize;
    let mut pwm_1_2 = 0usize;
    let mut man_valid = 0usize;
    let mut man_1_1 = 0usize;
    let mut man_mark_2 = 0usize;
    let mut man_gap_2 = 0usize;

    for p in pulses {
        if p.gap_us >= sync_cut || p.mark_us >= sync_cut {
            continue;
        }
        data_total += 1;
        let (short, long) = if p.mark_us <= p.gap_us {
            (p.mark_us, p.gap_us)
        } else {
            (p.gap_us, p.mark_us)
        };
        if in_band(short, te_us, 65, 140) && in_band(long, te_us, 235, 385) {
            pwm_1_3 += 1;
        }
        if in_band(short, te_us, 65, 140) && in_band(long, te_us, 160, 242) {
            pwm_1_2 += 1;
        }
        let m1 = in_band(p.mark_us, te_us, 68, 136);
        let m2 = in_band(p.mark_us, te_us, 164, 244);
        let g1 = in_band(p.gap_us, te_us, 68, 136);
        let g2 = in_band(p.gap_us, te_us, 164, 244);
        if (m1 || m2) && (g1 || g2) {
            man_valid += 1;
            if m1 && g1 {
                man_1_1 += 1;
            }
            if m2 {
                man_mark_2 += 1;
            }
            if g2 {
                man_gap_2 += 1;
            }
        }
    }

    // A file can hold times of more than an hour.
    let baud = |units: u32| 1_000_000 / te_us.saturating_mul(units);
    if data_total < 4 {
        return (OokEncoding::RawOok, baud(2));
    }
    if pwm_1_3 * 100 >= data_total * 70 {
        return (OokEncoding::Pwm1To3, baud(4));
    }
    if man_valid * 100 >= data_total * 78
        && man_1_1 * 100 >= data_total * 12
        && man_mark_2 > 0
        && man_gap_2 > 0
    {
        return (OokEncoding::Manchester, baud(2));
    }
    if pwm_1_2 * 100 >= data_total * 70 {
        return (OokEncoding::Pwm1To2, baud(3));
    }
    (OokEncoding::RawOok, baud(2))
}

fn percent(part: usize, whole: usize) -> usize {
    (part * 100).checked_div(whole).unwrap_or(0)
}

/// The share of `widths` that the two best groups of nearly equal widths hold together.
fn two_cluster_percent(widths: &[u32]) -> usize {
    let best = |left: &[u32]| {
        left.iter()
            .map(|&center| (center, left.iter().filter(|&&w| in_band(w, center, 86, 114)).count()))
            .max_by_key(|&(_, n)| n)
    };
    let Some((center, first)) = best(widths) else {
        return 0;
    };
    let rest: Vec<u32> = widths
        .iter()
        .copied()
        .filter(|&w| !in_band(w, center, 86, 114))
        .collect();
    percent(first + best(&rest).map_or(0, |(_, n)| n), widths.len())
}

fn has_regular_timing(pulses: &[PulsePair], te_us: u32) -> bool {
    let sync_cut = te_us.saturating_mul(6).max(3_500);
    let body = &pulses[..pulses.len().saturating_sub(1)];
    let (long, data): (Vec<u32>, Vec<u32>) =
        body.iter().map(|p| p.gap_us).partition(|&gap| gap >= sync_cut);

    let framed = long.iter().any(|&gap| {
        let same = long.iter().filter(|&&g| in_band(g, gap, 92, 108)).count();
        same >= 2 && percent(same, long.len()) >= 60
    });

    let marks: Vec<u32> = pulses.iter().map(|p| p.mark_us).collect();
    let on_grid = |w: u32| (1..=4).any(|k| w.abs_diff(k * te_us) * 100 <= te_us * 30);
    let hits = marks.iter().chain(&data).filter(|&&w| on_grid(w)).count();
    let gridded = percent(hits, marks.len() + data.len()) >= 45;

    // Random widths land on the grid too, but a transmitter uses only a few of them.
    (framed || gridded) && two_cluster_percent(&marks) >= 70 && two_cluster_percent(&data) >= 65
}

fn has_clean_part(pulses: &[PulsePair]) -> bool {
    const PART: usize = 16;
    pulses.windows(PART).step_by(PART / 4).any(|part| {
        let te_us = estimate_te_us(part);
        let marks: Vec<u32> = part.iter().map(|p| p.mark_us).collect();
        te_us >= MIN_TE_US
            && has_regular_timing(part, te_us)
            && two_cluster_percent(&marks) >= 90
    })
}

fn decode_pwm_bit(p: PulsePair, te_us: u32) -> Option<u32> {
    let (short, long, bit) = if p.mark_us >= p.gap_us {
        (p.gap_us, p.mark_us, 1u32)
    } else {
        (p.mark_us, p.gap_us, 0u32)
    };
    if in_band(short, te_us, 60, 145) && in_band(long, te_us, 220, 400) {
        Some(bit)
    } else {
        None
    }
}

fn extract_fixed_pwm24(pulses: &[PulsePair], te_us: u32) -> Option<FixedCode24> {
    if te_us == 0 || pulses.len() < 24 {
        return None;
    }
    let sync_gap = te_us.saturating_mul(7).max(3_500);
    let mut frames: Vec<u32> = Vec::new();
    let mut seg_start = 0usize;

    for (i, p) in pulses.iter().enumerate() {
        let is_end = i + 1 == pulses.len();
        if p.gap_us >= sync_gap || is_end {
            let seg = &pulses[seg_start..=i];
            seg_start = i + 1;
            let word = if seg.len() == 25 && in_band(seg[24].mark_us, te_us, 55, 155) {
                decode_24_slice(&seg[..24], te_us)
            } else if seg.len() == 24 {
                if p.gap_us >= sync_gap {
                    decode_23_plus_sync_bit(seg, te_us)
                } else {
                    decode_24_slice(seg, te_us)
                }
            } else {
                None
            };
            if let Some(w) = word {
                frames.push(w);
            }
        }
    }

    if frames.is_empty() {
        return None;
    }
    let mut best_code = frames[0];
    let mut best_count = 0u16;
    for &candidate in &frames {
        let count = frames.iter().filter(|&&w| w == candidate).count() as u16;
        if count > best_count {
            best_count = count;
            best_code = candidate;
        }
    }
    Some(FixedCode24 {
        code: best_code,
        repeats: best_count,
    })
}

fn decode_24_slice(seg: &[PulsePair], te_us: u32) -> Option<u32> {
    let mut word = 0u32;
    for &p in seg {
        word = (word << 1) | decode_pwm_bit(p, te_us)?;
    }
    Some(word)
}

fn decode_23_plus_sync_bit(seg: &[PulsePair], te_us: u32) -> Option<u32> {
    let mut word = 0u32;
    for &p in &seg[..23] {
        word = (word << 1) | decode_pwm_bit(p, te_us)?;
    }
    let last_mark = seg[23].mark_us;
    let last_bit = if in_band(last_mark, te_us, 220, 400) {
        1
    } else if in_band(last_mark, te_us, 60, 145) {
        0
    } else {
        return None;
    };
    Some((word << 1) | last_bit)
}

pub fn build_wave_bars(pulses: &[PulsePair], te_us: u32) -> Vec<WaveBar> {
    if pulses.is_empty() {
        return Vec::new();
    }
    let base_te = te_us.max(250);
    let sync_cut = base_te.saturating_mul(6).max(3_500);
    let start_idx = if pulses.len() > 4 && pulses[0].gap_us >= sync_cut {
        1
    } else {
        0
    };
    let slice = &pulses[start_idx..(start_idx + 20).min(pulses.len())];
    let mut raw: Vec<(u32, bool, bool)> = Vec::with_capacity(slice.len() * 2);
    let mut total = 0u64;
    for (idx, p) in slice.iter().enumerate() {
        let m = p.mark_us.clamp(MIN_PULSE_US, base_te.saturating_mul(6));
        raw.push((m, true, false));
        total += u64::from(m);

        let is_last = idx + 1 == slice.len();
        if is_last && p.gap_us >= LAST_GAP_US {
            break;
        }
        let is_sync = p.gap_us >= sync_cut;
        let g = if is_sync {
            base_te.saturating_mul(5)
        } else {
            p.gap_us.clamp(MIN_PULSE_US, base_te.saturating_mul(6))
        };
        raw.push((g, false, is_sync));
        total += u64::from(g);
    }
    if total == 0 || raw.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(raw.len());
    let mut acc_us = 0u64;
    let mut prev_x = 0i32;
    for (dur, high, sync) in raw {
        acc_us += u64::from(dur);
        let next_x = ((acc_us * WAVE_INNER_W as u64 + total / 2) / total) as i32;
        let end_x = next_x.clamp(prev_x + 1, WAVE_INNER_W);
        let w_px = end_x - prev_x;
        if w_px > 0 {
            out.push(WaveBar {
                x_px: prev_x,
                w_px,
                high,
                sync,
            });
            prev_x = end_x;
        }
        if prev_x >= WAVE_INNER_W {
            break;
        }
    }
    out
}

pub fn format_rtl433_ook(burst: &OokBurst) -> String {
    let mut out = String::with_capacity(256 + burst.pulses.len() * 14);
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            ";pulse data\n;version 1\n;timescale 1us\n;created {}\n;ook {} pulses\n;freq1 {}\n;centerfreq {}\n;samplerate 250000\n;range 42.1 dB\n{};snr 24.0 dB\n;noise -85.0 dB\n",
            burst.ts,
            burst.pulses.len(),
            burst.freq_hz,
            burst.freq_hz,
            burst.rssi_dbm().map_or_else(String::new, |dbm| format!(";rssi {dbm}.0 dB\n")),
        ),
    );
    for p in &burst.pulses {
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!("{} {}\n", p.mark_us.max(1), p.gap_us.max(1)),
        );
    }
    out.push_str(";end\n");
    out
}

pub fn format_subghz_raw_sub(burst: &OokBurst) -> String {
    let mut out = String::with_capacity(192 + burst.pulses.len() * 14);
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "Filetype: Flipper SubGhz RAW File\nVersion: 1\nFrequency: {}\nPreset: FuriHalSubGhzPresetOok650Async\nProtocol: RAW\n",
            burst.freq_hz,
        ),
    );
    for chunk in burst.pulses.chunks(SUB_RAW_PAIRS_PER_LINE) {
        out.push_str("RAW_Data:");
        for p in chunk {
            let mark = p.mark_us.clamp(1, 9_999_999);
            let gap = p.gap_us.clamp(1, 9_999_999);
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!(" {mark} -{gap}"));
        }
        out.push('\n');
    }
    out
}

struct TempOokGuard(PathBuf);

impl Drop for TempOokGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write_temp_ook(contents: &str) -> io::Result<TempOokGuard> {
    let rt = cz_cap::user_runtime_dir();
    let base = if rt.is_dir() {
        rt
    } else {
        std::env::temp_dir()
    };
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(".cz-subghz-{pid}-{seq}.ook"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(mut f) => {
                let guard = TempOokGuard(path);
                f.write_all(contents.as_bytes())?;
                f.flush()?;
                return Ok(guard);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to allocate temporary .ook file",
    ))
}

pub fn decode_with_rtl433(burst: &OokBurst) -> Option<Rtl433Decode> {
    decode_with_bin(Path::new(RTL433_BIN), burst, RTL433_TIMEOUT)
}

/// Kills `rtl_433` after `timeout`, and reads at most 64 KiB of its output.
pub fn decode_with_bin(bin: &Path, burst: &OokBurst, timeout: Duration) -> Option<Rtl433Decode> {
    if burst.pulses.is_empty() || !bin.exists() {
        return None;
    }
    let ook_text = format_rtl433_ook(burst);
    let guard = write_temp_ook(&ook_text).ok()?;

    let mut child = Command::new(bin)
        .arg("-r")
        .arg(&guard.0)
        .arg("-F")
        .arg("json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut capped = Vec::new();
        let _ = stdout
            .take(RTL433_MAX_STDOUT as u64)
            .read_to_end(&mut capped);
        capped
    });

    let start = Instant::now();
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break true;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break true;
            }
        }
    };

    if timed_out {
        return None;
    }
    let bytes = reader.join().ok()?;
    parse_rtl433_json_lines(&String::from_utf8_lossy(&bytes))
}

fn val_to_clean_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.into()),
        _ => None,
    }
}

pub fn parse_rtl433_json_lines(raw: &str) -> Option<Rtl433Decode> {
    let mut best: Option<Rtl433Decode> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(model) = v
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = v.get("id").and_then(val_to_clean_string);
        if let Some(cur) = &mut best {
            if cur.model == model && cur.id == id {
                cur.repeats = cur.repeats.saturating_add(1);
            }
            continue;
        }

        let channel = v.get("channel").and_then(val_to_clean_string);
        let battery_ok = v.get("battery_ok").and_then(|b| match b {
            Value::Bool(flag) => Some(*flag),
            Value::Number(n) => n.as_i64().map(|i| i != 0),
            _ => None,
        });
        let temperature_c = v.get("temperature_C").and_then(Value::as_f64).or_else(|| {
            v.get("temperature_F")
                .and_then(Value::as_f64)
                .map(|f| (f - 32.0) * (5.0 / 9.0))
        });
        let humidity = v.get("humidity").and_then(Value::as_f64);
        let pressure_label = if let Some(hpa) = v.get("pressure_hPa").and_then(Value::as_f64) {
            Some(format!("{hpa:.1} hPa"))
        } else if let Some(kpa) = v.get("pressure_kPa").and_then(Value::as_f64) {
            Some(format!("{kpa:.1} kPa"))
        } else {
            v.get("pressure_PSI")
                .and_then(Value::as_f64)
                .map(|psi| format!("{psi:.1} PSI"))
        };
        let action = ["cmd", "button", "state", "status", "event", "data", "code"]
            .into_iter()
            .find_map(|k| {
                v.get(k).and_then(|val| {
                    let s = val_to_clean_string(val)?;
                    if matches!(k, "button" | "cmd") && s.chars().all(|c| c.is_ascii_digit()) {
                        Some(format!("Btn {s}"))
                    } else {
                        Some(s)
                    }
                })
            });
        let mic = v.get("mic").and_then(val_to_clean_string);

        best = Some(Rtl433Decode {
            model: model.to_string(),
            id,
            channel,
            battery_ok,
            temperature_c,
            humidity,
            pressure_label,
            action,
            mic,
            repeats: 1,
            json: trimmed.chars().take(MAX_DECODE_JSON).collect(),
        });
    }
    best
}

pub fn synth_pwm24_pulses(code: u32, te_us: u32, repeats: usize) -> Vec<PulsePair> {
    let mut pulses = Vec::with_capacity(repeats * 25);
    let long = te_us * 3;
    let sync_gap = te_us * 31;
    for r in 0..repeats {
        for bit in (0..24).rev() {
            if ((code >> bit) & 1) != 0 {
                pulses.push(PulsePair {
                    mark_us: long,
                    gap_us: te_us,
                });
            } else {
                pulses.push(PulsePair {
                    mark_us: te_us,
                    gap_us: long,
                });
            }
        }
        pulses.push(PulsePair {
            mark_us: te_us,
            gap_us: if r + 1 == repeats {
                QUIET_CLOSE_US
            } else {
                sync_gap
            },
        });
    }
    pulses
}

pub fn synth_nexus_th_pulses(id: u8, channel: u8, temp_tenths_c: i16, rh: u8) -> Vec<PulsePair> {
    // 36-bit Nexus-TH frame: [id:8][bat:1][0:1][ch:2][temp_signed_12][0xF:4][humidity:8]
    let ch_bits = u64::from(channel.saturating_sub(1) & 0x03);
    let t_bits = (temp_tenths_c as u16 & 0x0FFF) as u64;
    let word: u64 = (u64::from(id) << 28)
        | (1u64 << 27)
        | (ch_bits << 24)
        | (t_bits << 12)
        | (0x0Fu64 << 8)
        | u64::from(rh);
    let mut pulses = Vec::with_capacity(4 * 37);
    for r in 0..4 {
        pulses.push(PulsePair {
            mark_us: 500,
            gap_us: 4_000,
        });
        for bit in (0..36).rev() {
            let one = ((word >> bit) & 1) != 0;
            pulses.push(PulsePair {
                mark_us: 500,
                gap_us: if one { 2_000 } else { 1_000 },
            });
        }
        if r == 3 {
            if let Some(last) = pulses.last_mut() {
                last.gap_us = QUIET_CLOSE_US;
            }
        }
    }
    pulses
}

pub fn demo_ook_bursts(band: BandPreset) -> Vec<OokBurst> {
    let ts = utc_hms();
    let hz = band.center_hz();
    vec![
        OokBurst::from_pulses(
            band,
            hz,
            -51,
            synth_nexus_th_pulses(42, 1, 215, 58),
            ts.clone(),
        ),
        OokBurst::from_pulses(
            band,
            hz,
            -48,
            synth_pwm24_pulses(0x5A3C02, 568, 5),
            ts.clone(),
        ),
        OokBurst::from_pulses(band, hz, -56, synth_pwm24_pulses(0xA5C309, 350, 4), ts),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmenter_discards_below_squelch_and_filters_sub_50us_glitches() {
        let mut seg = OokSegmenter::new();
        let sql = -80;

        let mut t = 1_000_000u64;
        for _ in 0..30 {
            assert!(seg.push_edge(true, t, -95, sql).is_none());
            t += 400_000;
            assert!(seg.push_edge(false, t, -95, sql).is_none());
            t += 400_000;
        }
        assert!(seg.flush_idle(t + 50_000_000).is_none());

        for i in 0..8 {
            assert!(seg.push_edge(true, t, -55, sql).is_none());
            if i == 2 {
                assert!(seg.push_edge(false, t + 150_000, -55, sql).is_none());
                assert!(seg.push_edge(true, t + 170_000, -55, sql).is_none());
            }
            t += 350_000;
            assert!(seg.push_edge(false, t, -55, sql).is_none());
            if i == 4 {
                assert!(seg.push_edge(true, t + 300_000, -55, sql).is_none());
                assert!(seg.push_edge(false, t + 315_000, -55, sql).is_none());
            }
            t += 1_050_000;
        }

        let burst = seg
            .flush_idle(t + u64::from(QUIET_CLOSE_US) * 1_000)
            .expect("burst closed on quiet gap");
        assert_eq!(burst.len(), 8);
        assert_eq!(burst[2].mark_us, 350);
        assert_eq!(burst[4].gap_us, 1_050);
        assert_eq!(seg.peak_rssi_dbm(), -55);
    }

    /// Edges of `pulses` from `t_ns` on, all at `rssi`. Returns the end and what was emitted.
    fn play(
        seg: &mut OokSegmenter,
        pulses: &[PulsePair],
        mut t_ns: u64,
        rssi: i16,
        squelch: i16,
    ) -> (u64, Vec<Vec<PulsePair>>) {
        let mut out = Vec::new();
        for p in pulses {
            out.extend(seg.push_edge(true, t_ns, rssi, squelch));
            t_ns += u64::from(p.mark_us) * 1_000;
            out.extend(seg.push_edge(false, t_ns, rssi, squelch));
            t_ns += u64::from(p.gap_us) * 1_000;
        }
        (t_ns, out)
    }

    struct Rng(u64);

    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }

        /// The waiting time between random events, as slicer chatter has it.
        fn chatter_us(&mut self, mean: f64) -> u32 {
            (f64::from(MIN_PULSE_US) - mean * (1.0 - self.unit()).ln()) as u32
        }

        fn jitter(&mut self, us: u32, percent: f64) -> u32 {
            (f64::from(us) * (1.0 + (self.unit() - 0.5) * percent / 50.0)) as u32
        }
    }

    fn noise(rng: &mut Rng, pairs: usize, mean: f64) -> Vec<PulsePair> {
        (0..pairs)
            .map(|_| PulsePair {
                mark_us: rng.chatter_us(mean),
                gap_us: rng.chatter_us(mean),
            })
            .collect()
    }

    fn pairs(raw: &[(u32, u32)]) -> Vec<PulsePair> {
        raw.iter().map(|&(mark_us, gap_us)| PulsePair { mark_us, gap_us }).collect()
    }

    fn burst(pulses: Vec<PulsePair>) -> OokBurst {
        OokBurst::from_pulses(BandPreset::Mhz433, 433_920_000, -60, pulses, String::new())
    }

    #[test]
    fn ambient_noise_raises_the_gate_but_a_signal_does_not() {
        let mut seg = OokSegmenter::new();
        assert_eq!(seg.gate_dbm(-78), -78);
        for _ in 0..200 {
            seg.observe_ambient(-101, -78);
        }
        assert_eq!(seg.noise_floor_dbm(), Some(-101));
        assert_eq!(seg.gate_dbm(-78), -78, "a quiet band leaves the squelch in charge");

        // A noisy place: chatter peaks at -75 dBm pass the squelch, but not the gate.
        for _ in 0..200 {
            seg.observe_ambient(-81, -78);
        }
        let floor = seg.noise_floor_dbm().unwrap();
        assert!((-83..=-80).contains(&floor), "{floor}");
        assert_eq!(seg.gate_dbm(-78), floor + NOISE_MARGIN_DB);
        let remote = synth_pwm24_pulses(0xA5C309, 350, 2);
        let (t, out) = play(&mut seg, &remote, 1_000_000, -75, -78);
        assert!(out.is_empty() && seg.hold_dbm().is_none());

        for _ in 0..200 {
            seg.observe_ambient(-50, -78);
        }
        assert_eq!(seg.noise_floor_dbm(), Some(floor));
        play(&mut seg, &remote, t, -60, -78);
        assert_eq!(seg.hold_dbm(), Some(floor + NOISE_MARGIN_DB - HOLD_HYSTERESIS_DB));
    }

    #[test]
    fn one_odd_first_reading_does_not_set_the_gate() {
        let mut seg = OokSegmenter::new();
        for dbm in [-79, -88, -86, -87, -86, -88, -86, -87, -86, -86] {
            seg.observe_ambient(dbm, -90);
        }
        assert_eq!(seg.noise_floor_dbm(), Some(-85));
        assert_eq!(seg.gate_dbm(-90), -76);
    }

    #[test]
    fn a_lost_carrier_ends_the_burst_without_the_chatter_after_it() {
        let mut rng = Rng(7);
        let mut frame = synth_pwm24_pulses(0xA5C309, 350, 1);
        frame.last_mut().unwrap().gap_us = 700;
        let mut seg = OokSegmenter::new();
        let (t0, out) = play(&mut seg, &frame, 1_000_000, -55, -78);
        assert!(out.is_empty());
        let (_, mut out) = play(&mut seg, &noise(&mut rng, 300, 90.0), t0, -97, -78);
        assert_eq!(out.len(), 1, "closed once, and the noise opened no other");
        let burst = out.remove(0);
        assert_eq!(burst.len(), 25);
        assert_eq!(burst[..24], frame[..24]);
        assert_eq!(burst[24].mark_us, 350);
        assert!(seg.hold_dbm().is_none());

        // Four dB of fading is no lost carrier, and neither are the gaps between marks.
        let mut seg = OokSegmenter::new();
        let (t, out) = play(&mut seg, &frame, 1_000_000, -77, -78);
        let (mut t, more) = play(&mut seg, &frame, t, -81, -78);
        assert!(out.is_empty() && more.is_empty() && seg.hold_dbm().is_some());
        for p in &frame {
            assert!(seg.push_edge(true, t, -60, -78).is_none());
            t += u64::from(p.mark_us) * 1_000;
            assert!(seg.push_edge(false, t, -110, -78).is_none());
            t += 11_000_000;
        }
        assert!(seg.hold_dbm().is_some());
    }

    #[test]
    fn the_gate_rejects_noise_and_keeps_remotes_and_sensors() {
        let mut rng = Rng(0x5EED);
        for mean in [30.0, 60.0, 150.0, 400.0, 1_200.0] {
            for pairs in [8, 12, 20, 60, 300] {
                let passed = (0..300)
                    .filter(|_| burst(noise(&mut rng, pairs, mean)).is_coherent())
                    .count();
                assert!(passed <= 3, "{passed} of 300 noise bursts, {pairs} pairs, mean {mean} us");
            }
        }

        let ppm = synth_nexus_th_pulses(42, 1, 215, 58);
        let manchester: Vec<PulsePair> = [(400, 400), (400, 800), (800, 400), (400, 400), (800, 800)]
            .into_iter()
            .cycle()
            .take(40)
            .map(|(mark_us, gap_us)| PulsePair { mark_us, gap_us })
            .collect();
        for (name, pulses) in [
            ("remote", synth_pwm24_pulses(0xA5C309, 350, 4)),
            ("one press", synth_pwm24_pulses(0x5A3C02, 568, 1)),
            ("weather", ppm.clone()),
            ("one frame", ppm[..37].to_vec()),
            ("manchester", manchester),
        ] {
            for _ in 0..200 {
                let real = pulses
                    .iter()
                    .map(|p| PulsePair {
                        mark_us: rng.jitter(p.mark_us, 9.0),
                        gap_us: rng.jitter(p.gap_us, 9.0),
                    })
                    .collect();
                assert!(burst(real).is_coherent(), "{name}");
            }
        }
        for b in demo_ook_bursts(BandPreset::Mhz433) {
            assert!(b.is_coherent(), "{}", b.row_title());
        }
        assert!(!burst(synth_pwm24_pulses(0xA5C309, 350, 1)[..11].to_vec()).is_coherent());
    }

    #[test]
    fn a_burst_lasts_over_gaps_of_35_ms_and_noise_does_not_split_them() {
        let frame = |gap_us| {
            let mut frame = synth_pwm24_pulses(0xA5C309, 350, 1);
            frame.last_mut().unwrap().gap_us = gap_us;
            frame
        };
        for (gap_us, frames_together) in [(10_850, true), (34_000, true), (36_000, false)] {
            let mut seg = OokSegmenter::new();
            let (t, out) = play(&mut seg, &frame(4_000), 1_000_000, -55, -78);
            assert!(out.is_empty());
            // One spike with the carrier away, and one with the carrier of the next frame.
            let (t, out) = play(&mut seg, &pairs(&[(64, 2_936)]), t, -95, -78);
            assert!(out.is_empty());
            let (t, out) = play(&mut seg, &pairs(&[(60, gap_us - 7_060)]), t, -55, -78);
            assert!(out.is_empty());
            let (t, mut out) = play(&mut seg, &frame(10_850), t, -55, -78);
            out.extend(seg.flush_idle(t + 40_000_000));
            if frames_together {
                assert_eq!(out.len(), 1, "{gap_us} us");
                assert_eq!(out[0].len(), 50, "{gap_us} us");
                assert_eq!(out[0][24], PulsePair { mark_us: 350, gap_us });
            } else {
                assert_eq!(out.iter().map(Vec::len).collect::<Vec<_>>(), [25, 25]);
            }
        }
    }

    #[test]
    fn spikes_go_and_short_marks_stay() {
        let cleaned = |raw: &[(u32, u32)]| {
            let mut pulses = pairs(raw);
            drop_spikes(&mut pulses);
            pulses
        };
        let data = [(350, 1_050), (1_050, 350), (350, 1_050), (1_050, 350)].repeat(4);
        let with = |before: &[(u32, u32)], after: &[(u32, u32)]| [before, &data, after, &data].concat();
        assert_eq!(cleaned(&with(&[(95, 60), (110, 900)], &[])), pairs(&with(&[], &[])));
        assert_eq!(
            cleaned(&with(&[], &[(350, 900), (100, 80), (120, 9_000)])),
            pairs(&with(&[], &[(350, 10_200)])),
        );
        assert_eq!(
            cleaned(&[&data[..], &[(350, 10_850), (200, LAST_GAP_US)]].concat()),
            pairs(&[&data[..], &[(350, LAST_GAP_US)]].concat()),
            "a lone mark at the end"
        );
        let short = with(&[], &[(200, 100)]);
        assert_eq!(cleaned(&short), pairs(&short), "no room for a gap here");
        let sync = with(&[(350, 9_000)], &[]);
        assert_eq!(cleaned(&sync), pairs(&sync), "a sync mark comes first");
    }

    #[test]
    fn spoiled_ends_do_not_hide_a_remote() {
        let mut rng = Rng(11);
        let mut hidden = 0;
        for _ in 0..200 {
            let mut pulses = noise(&mut rng, 14, 300.0);
            pulses.extend_from_slice(&synth_pwm24_pulses(0x5A3C02, 400, 1)[..20]);
            pulses.extend(noise(&mut rng, 14, 300.0));
            hidden += u32::from(!burst(pulses).is_coherent());
        }
        assert!(hidden <= 2, "{hidden} of 200");

        let mut odd = burst(noise(&mut rng, 40, 500.0));
        assert!(!odd.is_coherent());
        odd.is_strong = true;
        assert!(odd.is_coherent());
        odd.pulses.truncate(13);
        assert!(!odd.is_coherent(), "too few marks");
    }

    #[test]
    fn segmenter_enforces_max_window_cap() {
        let mut seg = OokSegmenter::new();
        let mut t = 1_000_000u64;
        let mut emitted = None;
        for _ in 0..900 {
            let _ = seg.push_edge(true, t, -60, -85);
            t += 500_000;
            if let Some(b) = seg.push_edge(false, t, -60, -85) {
                emitted = Some(b);
                break;
            }
            t += 500_000;
        }
        let burst = emitted.expect("the longest window ends a signal without an end");
        assert!(burst.len() <= MAX_BURST_PULSES);
        assert!((645..=655).contains(&burst.len()), "{}", burst.len());
    }

    #[test]
    fn profiler_classifies_pwm_1_3_pwm_1_2_manchester_and_noise() {
        let pwm13 = synth_pwm24_pulses(0xA5C309, 350, 4);
        let p13 = OokProfile::analyze(&pwm13);
        assert_eq!(p13.encoding, OokEncoding::Pwm1To3);
        assert!((340..=360).contains(&p13.te_us), "te={}", p13.te_us);
        assert_eq!(
            p13.fixed_code,
            Some(FixedCode24 {
                code: 0xA5C309,
                repeats: 4,
            })
        );
        assert!(!p13.wave_bars.is_empty());
        assert_eq!(
            p13.wave_bars.last().map(|b| b.x_px + b.w_px),
            Some(WAVE_INNER_W)
        );

        let mut pwm12 = Vec::new();
        for i in 0..24 {
            let (m, g) = if i % 2 == 0 { (400, 800) } else { (800, 400) };
            pwm12.push(PulsePair {
                mark_us: m,
                gap_us: g,
            });
        }
        let p12 = OokProfile::analyze(&pwm12);
        assert_eq!(p12.encoding, OokEncoding::Pwm1To2);
        assert!((390..=410).contains(&p12.te_us));

        // Marks and gaps of 400 and 800 us, also equal ones next to each other.
        let man_pattern = [
            (400, 400),
            (400, 800),
            (800, 400),
            (400, 400),
            (800, 800),
            (400, 400),
        ];
        let man: Vec<PulsePair> = man_pattern
            .iter()
            .cycle()
            .take(30)
            .map(|&(m, g)| PulsePair {
                mark_us: m,
                gap_us: g,
            })
            .collect();
        let pm = OokProfile::analyze(&man);
        assert_eq!(pm.encoding, OokEncoding::Manchester);
        assert!((390..=410).contains(&pm.te_us));
        assert!(pm.fixed_code.is_none());

        let noise_vals = [
            (65, 910),
            (230, 140),
            (1890, 75),
            (410, 2750),
            (95, 510),
            (1320, 190),
            (70, 3900),
            (615, 115),
            (2900, 430),
            (145, 1650),
        ];
        let noise: Vec<PulsePair> = noise_vals
            .iter()
            .cycle()
            .take(30)
            .map(|&(m, g)| PulsePair {
                mark_us: m,
                gap_us: g,
            })
            .collect();
        let pn = OokProfile::analyze(&noise);
        assert_eq!(pn.encoding, OokEncoding::RawOok);
        assert!(pn.fixed_code.is_none());
    }

    #[test]
    fn ook_and_sub_serializers_respect_headers_and_chunking() {
        let pulses = synth_pwm24_pulses(0x5A3C02, 568, 12); // 300 pairs -> 2 RAW_Data chunks
        let burst = OokBurst::from_pulses(
            BandPreset::Mhz433,
            433_920_000,
            -49,
            pulses,
            "12:00:00Z".into(),
        );
        let ook = format_rtl433_ook(&burst);
        assert!(ook.contains(";ook 300 pulses\n"));
        assert!(ook.contains(";freq1 433920000\n"));
        assert!(ook.contains(";centerfreq 433920000\n"));
        assert!(ook.contains(";samplerate 250000\n"));
        assert!(ook.contains("568 1704\n"));
        assert!(ook.ends_with(";end\n"));

        let sub = format_subghz_raw_sub(&burst);
        assert!(sub.starts_with("Filetype: Flipper SubGhz RAW File\nVersion: 1\nFrequency: 433920000\nPreset: FuriHalSubGhzPresetOok650Async\nProtocol: RAW\n"));
        let raw_lines: Vec<&str> = sub.lines().filter(|l| l.starts_with("RAW_Data:")).collect();
        assert_eq!(raw_lines.len(), 2);
        assert!(raw_lines[0].contains(" 568 -1704"));
        assert!(burst.qr_summary_json().len() < 1024);
    }

    #[test]
    fn rtl433_json_parser_deduplicates_repeats_and_timeout_kills_hung_child() {
        let sample = r#"
{"time":"@0.000000s","model":"Nexus-TH","id":42,"channel":1,"battery_ok":1,"temperature_C":21.5,"humidity":58}
{"time":"@0.045000s","model":"Nexus-TH","id":42,"channel":1,"battery_ok":1,"temperature_C":21.5,"humidity":58}
"#;
        let dec = parse_rtl433_json_lines(sample).expect("parsed Nexus-TH");
        assert_eq!(dec.model, "Nexus-TH");
        assert_eq!(dec.id.as_deref(), Some("42"));
        assert_eq!(dec.channel.as_deref(), Some("1"));
        assert_eq!(dec.battery_ok, Some(true));
        assert_eq!(dec.temperature_c, Some(21.5));
        assert_eq!(dec.humidity, Some(58.0));
        assert_eq!(dec.repeats, 2);
        assert!(dec.telemetry_summary().contains("21.5 C"));
        assert!(dec.telemetry_summary().contains("58% RH"));

        let tpms = r#"{"model":"Schrader-TPMS","id":"0x1A2B3C","pressure_kPa":235.5,"temperature_C":27.0,"mic":"CRC"}"#;
        let tdec = parse_rtl433_json_lines(tpms).expect("parsed TPMS");
        assert_eq!(tdec.pressure_label.as_deref(), Some("235.5 kPa"));
        assert_eq!(tdec.mic.as_deref(), Some("CRC"));

        // `/bin/sleep` does not take `-r`, so a script does the waiting.
        let dir = std::env::temp_dir().join(format!("cz-ook-to-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let hang_bin = dir.join("hang_rtl433.sh");
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o700)
                .open(&hang_bin)
                .unwrap();
            f.write_all(b"#!/bin/sh\nexec sleep 5\n").unwrap();
        }
        let burst = demo_ook_bursts(BandPreset::Mhz433).remove(0);
        let t0 = Instant::now();
        assert!(decode_with_bin(&hang_bin, &burst, Duration::from_millis(80)).is_none());
        assert!(t0.elapsed() < Duration::from_secs(1));
        let _ = fs::remove_dir_all(&dir);
    }
}
