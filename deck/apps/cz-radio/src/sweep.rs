//! `rtl_power` CSV parser, and the histogram of a sweep.

use std::collections::VecDeque;

use cz_hub::{Kind, Target};
use cz_kit::Kv;
use cz_runner::Spec;

pub const HIST_BARS: usize = 48;
pub const MAX_SWEEP_LINE_BYTES: usize = 16_384;
pub const MAX_SWEEP_CSV_LINES: usize = 128;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SweepBand {
    pub range: &'static str,
    pub step: &'static str,
    pub label: &'static str,
    pub start_hz: u64,
    pub stop_hz: u64,
    pub axis: (&'static str, &'static str, &'static str),
    pub slug: &'static str,
}

pub const SWEEP_BANDS: &[SweepBand] = &[
    SweepBand {
        range: "433M:435M",
        step: "50k",
        label: "433 ISM",
        start_hz: 433_000_000,
        stop_hz: 435_000_000,
        axis: ("433.0M", "434.0M", "435.0M"),
        slug: "433m",
    },
    SweepBand {
        range: "314M:316M",
        step: "50k",
        label: "315 ISM",
        start_hz: 314_000_000,
        stop_hz: 316_000_000,
        axis: ("314.0M", "315.0M", "316.0M"),
        slug: "315m",
    },
    SweepBand {
        range: "863M:870M",
        step: "100k",
        label: "868 SRD",
        start_hz: 863_000_000,
        stop_hz: 870_000_000,
        axis: ("863.0M", "866.5M", "870.0M"),
        slug: "868m",
    },
    SweepBand {
        range: "902M:928M",
        step: "250k",
        label: "915 ISM",
        start_hz: 902_000_000,
        stop_hz: 928_000_000,
        axis: ("902.0M", "915.0M", "928.0M"),
        slug: "915m",
    },
    SweepBand {
        range: "88M:108M",
        step: "250k",
        label: "FM Bcast",
        start_hz: 88_000_000,
        stop_hz: 108_000_000,
        axis: ("88.0M", "98.0M", "108.0M"),
        slug: "fmbcast",
    },
    SweepBand {
        range: "118M:137M",
        step: "250k",
        label: "Airband",
        start_hz: 118_000_000,
        stop_hz: 137_000_000,
        axis: ("118.0M", "127.5M", "137.0M"),
        slug: "airband",
    },
];

pub fn sweep_spec(dev_idx: usize, band: SweepBand) -> Spec {
    Spec::new("rtl_power")
        .args([
            "-d",
            &dev_idx.to_string(),
            "-f",
            &format!("{}:{}", band.range, band.step),
            "-i",
            "1",
            "-e",
            "30s",
            "-",
        ])
        .fixture(format!("radio/rtl_power_{}.csv", band.slug))
}

#[derive(Clone, Debug, PartialEq)]
pub struct SweepRow {
    pub stamp: String,
    pub hz_low: f64,
    pub hz_high: f64,
    pub hz_step: f64,
    pub bins: Vec<f32>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct HistogramBar {
    pub live_pct: f32,
    pub peak_pct: f32,
    pub is_peak: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SweepSnapshot {
    pub bars: [HistogramBar; HIST_BARS],
    pub has_bins: bool,
    pub db_top: String,
    pub db_mid: String,
    pub db_bot: String,
    pub peak_freq_hz: Option<f64>,
    pub peak_db: Option<f32>,
    pub floor_db: Option<f32>,
    pub peak_bar_idx: Option<usize>,
}

pub fn format_freq_mhz(hz: f64) -> String {
    format!("{:.3}M", hz / 1_000_000.0)
}

/// `date, time, hz_low, hz_high, hz_step, samples, db...`
pub fn parse_rtl_power_row(line: &str) -> Option<SweepRow> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SWEEP_LINE_BYTES || trimmed.starts_with('#') {
        return None;
    }
    let mut parts = trimmed.split(',').map(str::trim);
    let date = parts.next()?;
    let time = parts.next()?;
    if date.is_empty() || time.is_empty() {
        return None;
    }
    let hz_low = parts.next()?.parse::<f64>().ok().filter(|f| f.is_finite())?;
    let hz_high = parts.next()?.parse::<f64>().ok().filter(|f| f.is_finite())?;
    let hz_step = parts.next()?.parse::<f64>().ok().filter(|f| f.is_finite())?;
    let _samples = parts.next()?.parse::<u64>().ok()?;
    if hz_high <= hz_low {
        return None;
    }
    let mut bins = Vec::new();
    for raw in parts {
        if raw.is_empty() {
            continue;
        }
        let val = raw.parse::<f32>().ok().filter(|f| f.is_finite())?;
        bins.push(val);
    }
    if bins.is_empty() {
        return None;
    }
    let step = if hz_step > 0.0 {
        hz_step
    } else {
        (hz_high - hz_low) / (bins.len() as f64)
    };
    Some(SweepRow {
        stamp: format!("{date} {time}"),
        hz_low,
        hz_high,
        hz_step: step,
        bins,
    })
}

fn bar_index_for_freq(band: SweepBand, freq_hz: f64) -> Option<usize> {
    let start = band.start_hz as f64;
    let stop = band.stop_hz as f64;
    let span = stop - start;
    if span <= 0.0 || freq_hz < start || freq_hz > stop {
        return None;
    }
    let norm = ((freq_hz - start) / span).clamp(0.0, 0.999_999);
    Some((norm * HIST_BARS as f64) as usize)
}

#[derive(Clone, Debug)]
pub struct SweepAccumulator {
    pub band: SweepBand,
    current_stamp: String,
    current_pass_bars: [Option<f32>; HIST_BARS],
    live_bars: [Option<f32>; HIST_BARS],
    peak_hold_bars: [Option<f32>; HIST_BARS],
    pub sweep_count: u64,
    pub rows_parsed: u64,
    pub skipped_lines: u64,
    pub peak_freq_hz: Option<f64>,
    pub peak_db: Option<f32>,
    pub pass_peak_freq_hz: Option<f64>,
    pub pass_peak_db: Option<f32>,
    pub raw_csv: VecDeque<String>,
}

impl SweepAccumulator {
    pub fn new(band: SweepBand) -> Self {
        Self {
            band,
            current_stamp: String::new(),
            current_pass_bars: [None; HIST_BARS],
            live_bars: [None; HIST_BARS],
            peak_hold_bars: [None; HIST_BARS],
            sweep_count: 0,
            rows_parsed: 0,
            skipped_lines: 0,
            peak_freq_hz: None,
            peak_db: None,
            pass_peak_freq_hz: None,
            pass_peak_db: None,
            raw_csv: VecDeque::new(),
        }
    }

    pub fn reset(&mut self, band: SweepBand) {
        *self = Self::new(band);
    }

    pub fn feed_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(row) = parse_rtl_power_row(trimmed) else {
            self.skipped_lines = self.skipped_lines.saturating_add(1);
            return false;
        };
        if self.current_stamp != row.stamp {
            self.current_stamp = row.stamp.clone();
            self.sweep_count = self.sweep_count.saturating_add(1);
            self.current_pass_bars = [None; HIST_BARS];
            self.pass_peak_freq_hz = None;
            self.pass_peak_db = None;
        }

        let mut touched = false;
        for (i, &db) in row.bins.iter().enumerate() {
            let bin_hz = row.hz_low + (i as f64 + 0.5) * row.hz_step;
            let Some(idx) = bar_index_for_freq(self.band, bin_hz) else {
                continue;
            };
            touched = true;
            self.current_pass_bars[idx] = Some(match self.current_pass_bars[idx] {
                Some(prev) => prev.max(db),
                None => db,
            });
            self.live_bars[idx] = self.current_pass_bars[idx];
            self.peak_hold_bars[idx] = Some(match self.peak_hold_bars[idx] {
                Some(prev) => prev.max(db),
                None => db,
            });
            if self.pass_peak_db.is_none_or(|p| db > p) {
                self.pass_peak_db = Some(db);
                self.pass_peak_freq_hz = Some(bin_hz);
            }
            if self.peak_db.is_none_or(|p| db > p) {
                self.peak_db = Some(db);
                self.peak_freq_hz = Some(bin_hz);
            }
        }

        if touched {
            self.rows_parsed = self.rows_parsed.saturating_add(1);
            if self.raw_csv.len() >= MAX_SWEEP_CSV_LINES {
                self.raw_csv.pop_front();
            }
            self.raw_csv.push_back(trimmed.to_string());
        }
        touched
    }

    pub fn floor_db(&self) -> Option<f32> {
        let mut vals: Vec<f32> = self.live_bars.iter().filter_map(|v| *v).collect();
        if vals.is_empty() {
            return None;
        }
        vals.sort_by(f32::total_cmp);
        Some(vals[vals.len() / 2])
    }

    pub fn bar_center_hz(&self, bar_idx: usize) -> u64 {
        let start = self.band.start_hz as f64;
        let step = (self.band.stop_hz - self.band.start_hz) as f64 / HIST_BARS as f64;
        (start + (bar_idx.min(HIST_BARS - 1) as f64 + 0.5) * step).round() as u64
    }

    pub fn bar_db(&self, bar_idx: usize) -> Option<f32> {
        let i = bar_idx.min(HIST_BARS - 1);
        self.live_bars[i].or(self.peak_hold_bars[i])
    }

    pub fn snapshot(&self) -> SweepSnapshot {
        let has_bins = self.live_bars.iter().any(Option::is_some);
        if !has_bins {
            return SweepSnapshot {
                bars: [HistogramBar::default(); HIST_BARS],
                has_bins: false,
                db_top: "-20".into(),
                db_mid: "-60".into(),
                db_bot: "-100".into(),
                peak_freq_hz: None,
                peak_db: None,
                floor_db: None,
                peak_bar_idx: None,
            };
        }

        let floor = self.floor_db().unwrap_or(-90.0);
        let max_db = self
            .peak_hold_bars
            .iter()
            .filter_map(|v| *v)
            .fold(floor, f32::max);
        let db_min = (floor - 6.0).clamp(-110.0, -30.0).floor();
        let db_max = (max_db + 6.0).max(db_min + 34.0).clamp(-70.0, 0.0).ceil();
        let span = (db_max - db_min).max(1.0);
        let norm = |db: f32| -> f32 { ((db - db_min) / span).clamp(0.0, 1.0) };

        let peak_bar_idx = self
            .peak_hold_bars
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.map(|db| (i, db)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);

        let mut bars = [HistogramBar::default(); HIST_BARS];
        for (i, bar) in bars.iter_mut().enumerate() {
            if let Some(live) = self.live_bars[i] {
                let hold = self.peak_hold_bars[i].unwrap_or(live);
                bar.live_pct = norm(live);
                bar.peak_pct = norm(hold);
                bar.is_peak = peak_bar_idx == Some(i);
                bar.active = true;
            }
        }

        let mid = (db_min + db_max) / 2.0;
        SweepSnapshot {
            bars,
            has_bins: true,
            db_top: format!("{db_max:.0}"),
            db_mid: format!("{mid:.0}"),
            db_bot: format!("{db_min:.0}"),
            peak_freq_hz: self.peak_freq_hz,
            peak_db: self.peak_db,
            floor_db: Some(floor),
            peak_bar_idx,
        }
    }

    pub fn peak_hub_target(&self) -> Option<Target> {
        let freq = self.peak_freq_hz?;
        let db = self.peak_db?;
        let val = format!("{} {:.1}dB", format_freq_mhz(freq), db);
        let label = format!("Sweep {} peak", self.band.range);
        Some(Target::new(Kind::Serial, val, crate::APP, label))
    }

    pub fn csv_export(&self) -> String {
        if !self.raw_csv.is_empty() {
            let mut out = String::new();
            for line in &self.raw_csv {
                out.push_str(line);
                out.push('\n');
            }
            return out;
        }
        let mut out = String::from("bar,freq_hz,live_db,peak_db\n");
        let start = self.band.start_hz as f64;
        let step = (self.band.stop_hz - self.band.start_hz) as f64 / HIST_BARS as f64;
        for i in 0..HIST_BARS {
            if let Some(live) = self.live_bars[i] {
                let hz = start + (i as f64 + 0.5) * step;
                let peak = self.peak_hold_bars[i].unwrap_or(live);
                out.push_str(&format!("{i},{hz:.0},{live:.2},{peak:.2}\n"));
            }
        }
        out
    }

    pub fn detail_items(&self) -> Vec<Kv> {
        let peak = match (self.peak_freq_hz, self.peak_db) {
            (Some(hz), Some(db)) => format!("{} @ {db:.1} dB", format_freq_mhz(hz)),
            _ => "None yet".into(),
        };
        let floor = self
            .floor_db()
            .map(|f| format!("{f:.1} dB"))
            .unwrap_or_else(|| "--".into());
        let span_mhz = (self.band.stop_hz - self.band.start_hz) as f64 / 1_000_000.0;
        vec![
            Kv::new("Band", format!("{} ({})", self.band.range, self.band.label)),
            Kv::new("Step", format!("{} Hz/bin (span {span_mhz:.1}M)", self.band.step)),
            Kv::new("Peak", peak),
            Kv::new("Floor", floor),
            Kv::new(
                "Sweeps",
                format!("{} passes | {} rows", self.sweep_count, self.rows_parsed),
            ),
            Kv::new("Skipped", format!("{} malformed lines", self.skipped_lines)),
            Kv::new("Bars", format!("{HIST_BARS} wireframe max-pool bins")),
            Kv::new("Bounds", "rtl_power -i 1 -e 30s -"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_multi_hop_csv_with_max_pool_and_peak_marker() {
        let band = SWEEP_BANDS[0]; // 433M:435M
        let mut acc = SweepAccumulator::new(band);

        // Two hops with one timestamp are one sweep.
        let hop1 = "2026-12-22, 10:20:00, 433000000, 434000000, 100000, 100, -88.0, -86.5, -87.2, -85.0, -84.0, -86.0, -87.0, -88.0, -82.0, -39.5";
        let hop2 = "2026-12-22, 10:20:00, 434000000, 435000000, 100000, 100, -83.0, -86.0, -87.0, -88.0, -85.5, -86.2, -87.1, -88.4, -87.9, -86.8";
        assert!(acc.feed_line(hop1));
        assert!(acc.feed_line(hop2));
        assert_eq!(acc.sweep_count, 1);
        assert_eq!(acc.rows_parsed, 2);

        let snap = acc.snapshot();
        assert!(snap.has_bins);
        let peak_idx = snap.peak_bar_idx.unwrap();
        assert!(snap.bars[peak_idx].is_peak);
        assert_eq!(snap.peak_db, Some(-39.5));
        assert!((snap.peak_freq_hz.unwrap() - 433_950_000.0).abs() < 1.0);
        assert!(snap.bars[peak_idx].peak_pct >= 0.8);

        // A weaker sweep leaves the peak marker where it was.
        let pass2 = "2026-12-22, 10:20:01, 433000000, 434000000, 100000, 100, -88.0, -87.0, -86.0, -87.0, -85.0, -86.0, -87.0, -88.0, -87.0, -70.0";
        assert!(acc.feed_line(pass2));
        assert_eq!(acc.sweep_count, 2);
        let snap2 = acc.snapshot();
        assert_eq!(snap2.peak_db, Some(-39.5));
        assert!(snap2.bars[peak_idx].live_pct < snap2.bars[peak_idx].peak_pct);

        let csv = acc.csv_export();
        assert!(csv.lines().count() == 3);
    }

    #[test]
    fn tolerates_malformed_and_out_of_band_csv_lines() {
        let mut acc = SweepAccumulator::new(SWEEP_BANDS[0]);
        assert!(!acc.feed_line("# comment"));
        assert!(!acc.feed_line("not,enough,fields"));
        assert!(!acc.feed_line("2026-12-22, 10:20:00, 435000000, 433000000, 50000, 10, -80"));
        assert!(!acc.feed_line("2026-12-22, 10:20:00, 433000000, 434000000, 100000, 10, nan"));
        assert!(!acc.feed_line("2026-12-22, 10:20:00, 100000000, 101000000, 100000, 10, -50"));
        assert_eq!(acc.rows_parsed, 0);
        assert!(acc.skipped_lines >= 4);
        assert!(!acc.snapshot().has_bins);
    }
}
