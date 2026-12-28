use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::bands::{format_mhz, BandPreset};
use crate::cc1101::utc_hms;

pub const MIN_PULSE_US: u32 = 50;
pub const MIN_BURST_PULSES: usize = 6;
pub const BURST_GAP_CLOSE_US: u32 = 20_000;
pub const MAX_BURST_PULSES: usize = 2_048;
pub const MAX_BURST_WINDOW_US: u64 = 400_000;
pub const MAX_OOK_BURSTS: usize = 64;
pub const WAVE_INNER_W: i32 = 304;
const SUB_RAW_PAIRS_PER_LINE: usize = 256;

static NEXT_BURST_ID: AtomicU64 = AtomicU64::new(1);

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
            ts,
        }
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
            return format!("{} · {}dBm", d.telemetry_summary(), self.peak_rssi_dbm);
        }
        format!(
            "Te {}us · {}p {:.0}ms · {}dBm",
            self.profile.te_us,
            self.profile.pulse_count,
            self.profile.duration_ms,
            self.peak_rssi_dbm
        )
    }

    pub fn qr_summary_json(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct QrSummary<'a> {
            ts: &'a str,
            freq_mhz: String,
            rssi_dbm: i16,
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
            rssi_dbm: self.peak_rssi_dbm,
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
        }
    }

    pub fn reset(&mut self) {
        self.in_burst = false;
        self.burst_start_ns = 0;
        self.peak_rssi_dbm = -120;
        self.cur_rise_ns = None;
        self.pending_mark = None;
        self.pulses.clear();
    }

    pub fn push_edge(
        &mut self,
        rising: bool,
        ts_ns: u64,
        rssi_dbm: i16,
        squelch_dbm: i16,
    ) -> Option<Vec<PulsePair>> {
        if self.in_burst && rssi_dbm > self.peak_rssi_dbm {
            self.peak_rssi_dbm = rssi_dbm;
        }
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
                if gap_us >= BURST_GAP_CLOSE_US {
                    self.pulses.push(PulsePair {
                        mark_us: prev_mark_us,
                        gap_us: BURST_GAP_CLOSE_US,
                    });
                    self.pending_mark = None;
                    let out = self.take_burst();
                    if rssi_dbm >= squelch_dbm {
                        self.start_burst(ts_ns, rssi_dbm);
                    }
                    return out;
                }
                self.cur_rise_ns = Some(ts_ns);
                return None;
            }
            if !self.in_burst {
                if rssi_dbm < squelch_dbm {
                    return None;
                }
                self.start_burst(ts_ns, rssi_dbm);
            } else {
                self.cur_rise_ns = Some(ts_ns);
            }
            None
        } else {
            let rise_ns = self.cur_rise_ns.take()?;
            let mark_us = (ts_ns.saturating_sub(rise_ns) / 1_000) as u32;
            if mark_us < MIN_PULSE_US {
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
                    gap_us: BURST_GAP_CLOSE_US,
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
                    gap_us: BURST_GAP_CLOSE_US,
                });
                return self.take_burst();
            }
            return None;
        }
        if let Some((prev_mark_us, prev_fall_ns)) = self.pending_mark {
            let quiet_us = now_ns.saturating_sub(prev_fall_ns) / 1_000;
            if quiet_us >= u64::from(BURST_GAP_CLOSE_US) {
                self.pending_mark = None;
                self.pulses.push(PulsePair {
                    mark_us: prev_mark_us,
                    gap_us: BURST_GAP_CLOSE_US,
                });
                return self.take_burst();
            }
        }
        None
    }

    pub fn peak_rssi_dbm(&self) -> i16 {
        self.peak_rssi_dbm
    }

    fn start_burst(&mut self, ts_ns: u64, rssi_dbm: i16) {
        self.in_burst = true;
        self.burst_start_ns = ts_ns;
        self.peak_rssi_dbm = rssi_dbm;
        self.cur_rise_ns = Some(ts_ns);
        self.pending_mark = None;
        self.pulses.clear();
    }

    fn take_burst(&mut self) -> Option<Vec<PulsePair>> {
        let pulses = std::mem::take(&mut self.pulses);
        self.in_burst = false;
        self.burst_start_ns = 0;
        self.cur_rise_ns = None;
        self.pending_mark = None;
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
            let is_trailing_close = i + 1 == pulse_count && p.gap_us >= BURST_GAP_CLOSE_US;
            if !is_trailing_close {
                total_us += u64::from(p.gap_us);
            }
        }
        let duration_ms = (total_us as f64 / 1_000.0) as f32;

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

    if data_total < 4 {
        return (OokEncoding::RawOok, 1_000_000 / (2 * te_us).max(1));
    }
    if pwm_1_3 * 100 >= data_total * 70 {
        return (OokEncoding::Pwm1To3, 1_000_000 / (4 * te_us).max(1));
    }
    if man_valid * 100 >= data_total * 78
        && man_1_1 * 100 >= data_total * 12
        && man_mark_2 > 0
        && man_gap_2 > 0
    {
        return (OokEncoding::Manchester, 1_000_000 / (2 * te_us).max(1));
    }
    if pwm_1_2 * 100 >= data_total * 70 {
        return (OokEncoding::Pwm1To2, 1_000_000 / (3 * te_us).max(1));
    }
    (OokEncoding::RawOok, 1_000_000 / (2 * te_us).max(1))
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
        if is_last && p.gap_us >= BURST_GAP_CLOSE_US {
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
            ";pulse data\n;version 1\n;timescale 1us\n;created {}\n;ook {} pulses\n;freq1 {}\n;centerfreq {}\n;samplerate 250000\n;range 42.1 dB\n;rssi {}.0 dB\n;snr 24.0 dB\n;noise -85.0 dB\n",
            burst.ts,
            burst.pulses.len(),
            burst.freq_hz,
            burst.freq_hz,
            burst.peak_rssi_dbm,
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
                BURST_GAP_CLOSE_US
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
                last.gap_us = BURST_GAP_CLOSE_US;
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
            .flush_idle(t + u64::from(BURST_GAP_CLOSE_US) * 1_000)
            .expect("burst closed on quiet gap");
        assert_eq!(burst.len(), 8);
        assert_eq!(burst[2].mark_us, 350);
        assert_eq!(burst[4].gap_us, 1_050);
        assert_eq!(seg.peak_rssi_dbm(), -55);
    }

    #[test]
    fn segmenter_enforces_max_window_cap() {
        let mut seg = OokSegmenter::new();
        let mut t = 1_000_000u64;
        let mut emitted = None;
        for _ in 0..600 {
            let _ = seg.push_edge(true, t, -60, -85);
            t += 500_000;
            if let Some(b) = seg.push_edge(false, t, -60, -85) {
                emitted = Some(b);
                break;
            }
            t += 500_000;
        }
        let burst = emitted.expect("400 ms window cap closed continuous stream");
        assert!(burst.len() <= MAX_BURST_PULSES);
        assert!(burst.len() >= 390);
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

}
