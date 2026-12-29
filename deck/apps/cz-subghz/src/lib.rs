pub mod bands;
pub mod cc1101;
mod listen;
pub mod ook;
pub mod replay;
pub mod saved;
#[cfg(feature = "gui")]
pub mod state;

#[cfg(feature = "gui")]
use std::cell::RefCell;
#[cfg(feature = "gui")]
use std::path::{Path, PathBuf};
#[cfg(feature = "gui")]
use std::sync::atomic::Ordering;
#[cfg(feature = "gui")]
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::exit_code_for_msg;
#[cfg(feature = "gui")]
use cz_cap::{
    atomic_write_private, check_preflight, check_preflight_until, loot, passive_preflight,
    BusFault, ExpectedHardware, PreflightCheck, Worker, EXIT_WAIT,
};
#[cfg(feature = "gui")]
use cz_hub::Hub;
#[cfg(feature = "gui")]
use cz_kit::keys::{self, KeyCtx};
use serde::Serialize;
#[cfg(feature = "gui")]
use slint::{ComponentHandle, ModelRc, VecModel};

pub use bands::{encode_hex, BandPreset, FifoPacket, FifoPreset, SweepSample, SWEEP_BINS};
#[cfg(feature = "gui")]
use cc1101::TxPermit;
use cc1101::{utc_hms, Cc1101Radio};
pub use ook::{OokBurst, OokEncoding, OokProfile, PulsePair, Rtl433Decode};
#[cfg(feature = "gui")]
use replay::{check_tx, Capture, TxError};
#[cfg(feature = "gui")]
use state::{Effect, Model, View, TITLE};

pub const APP: &str = "cz-subghz";

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Clone, Debug, Serialize)]
pub struct ProbeReport {
    pub ok: bool,
    pub mock: bool,
    pub cc1101_version: Option<u8>,
    pub uart_conflict: bool,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SweepReport {
    pub ok: bool,
    pub mock: bool,
    pub sample: Option<SweepSample>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct FifoReport {
    pub ok: bool,
    pub mock: bool,
    pub packets: Vec<FifoPacket>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct OokReport {
    pub ok: bool,
    pub mock: bool,
    pub bursts: Vec<OokBurst>,
    pub message: String,
}

pub fn mock_enabled() -> bool {
    if std::env::var("CZ_MOCK_HW").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) {
        return true;
    }
    if std::env::var("CZ_MOCK_CAP").is_ok_and(|v| !v.trim().is_empty()) {
        return true;
    }
    #[cfg(feature = "gui")]
    if cz_runner::fixture_mode() {
        return true;
    }
    false
}

pub fn mock_sweep(band: BandPreset, tick: u32) -> SweepSample {
    let mut bins = Vec::with_capacity(SWEEP_BINS);
    let mut peak_bin = 0usize;
    let mut peak_dbm = i16::MIN;
    let peaks: &[(usize, i16)] = match band {
        BandPreset::Mhz315 => &[(24, -52), (10, -78)],
        BandPreset::Mhz433 => &[(23, -44), (35, -69), (12, -82)],
        BandPreset::Mhz868 => &[(22, -57), (31, -74)],
        BandPreset::Mhz915 => &[(18, -48), (30, -61), (40, -76)],
    };
    for i in 0..SWEEP_BINS {
        let wave = ((i as i32 * 7 + tick as i32 * 3) % 7) as i16;
        let mut v = -104 + wave;
        for &(center, level) in peaks {
            let dist = i.abs_diff(center) as i16;
            if dist <= 3 {
                let jitter = ((tick as i16 + dist) % 4) - 1;
                let lobe = level - dist * 11 + jitter;
                if lobe > v {
                    v = lobe;
                }
            }
        }
        v = v.clamp(-115, -30);
        bins.push(v);
        if v > peak_dbm {
            peak_dbm = v;
            peak_bin = i;
        }
    }
    SweepSample {
        band,
        bins_dbm: bins,
        peak_bin,
        peak_freq_hz: band.bin_freq_hz(peak_bin),
        peak_dbm,
        switch_path: band.switch_path(),
    }
}

pub fn mock_packets(band: BandPreset, preset: FifoPreset) -> Vec<FifoPacket> {
    let p1 = b"SENS:22.4C H:48%".to_vec();
    let p2 = vec![0xAA, 0x55, 0x01, 0x43, 0x5A, 0x20, 0x4F, 0x4B];
    vec![
        FifoPacket {
            freq_hz: band.center_hz(),
            band,
            preset,
            rssi_dbm: -54,
            lqi: 18,
            crc_ok: true,
            payload_hex: encode_hex(&p1),
            payload: p1,
            ts: utc_hms(),
        },
        FifoPacket {
            freq_hz: band.center_hz(),
            band,
            preset,
            rssi_dbm: -68,
            lqi: 24,
            crc_ok: true,
            payload_hex: encode_hex(&p2),
            payload: p2,
            ts: utc_hms(),
        },
    ]
}

pub fn probe_hardware(mock: bool) -> ProbeReport {
    if mock {
        return ProbeReport {
            ok: true,
            mock: true,
            cc1101_version: Some(0x14),
            uart_conflict: false,
            message: "CC1101 version=0x14 (mock)".into(),
        };
    }
    match Cc1101Radio::open() {
        Ok(radio) => ProbeReport {
            ok: true,
            mock: false,
            cc1101_version: Some(radio.version),
            uart_conflict: radio.uart_conflict,
            message: format!(
                "CC1101 version=0x{:02x} uart_conflict={}",
                radio.version, radio.uart_conflict
            ),
        },
        Err(e) => ProbeReport {
            ok: false,
            mock: false,
            cc1101_version: None,
            uart_conflict: false,
            message: e.to_string(),
        },
    }
}

pub fn sweep_once(band: BandPreset, mock: bool) -> SweepReport {
    if mock {
        let sample = mock_sweep(band, 1);
        return SweepReport {
            ok: true,
            mock: true,
            message: format!(
                "{} peak {} MHz @ {} dBm (mock)",
                band.antenna_label(),
                bands::format_mhz(sample.peak_freq_hz),
                sample.peak_dbm
            ),
            sample: Some(sample),
        };
    }
    let opened = Cc1101Radio::open().map_err(|e| e.to_string());
    match opened.and_then(|mut r| r.sweep_band(band)) {
        Ok(sample) => SweepReport {
            ok: true,
            mock: false,
            message: format!(
                "{} peak {} MHz @ {} dBm SW({},{})",
                band.antenna_label(),
                bands::format_mhz(sample.peak_freq_hz),
                sample.peak_dbm,
                u8::from(sample.switch_path.rf_sw0_gpio14),
                u8::from(sample.switch_path.rf_sw1),
            ),
            sample: Some(sample),
        },
        Err(e) => SweepReport {
            ok: false,
            mock: false,
            sample: None,
            message: e,
        },
    }
}

pub fn fifo_once(band: BandPreset, preset: FifoPreset, mock: bool, timeout_ms: u64) -> FifoReport {
    if mock {
        let packets = mock_packets(band, preset);
        return FifoReport {
            ok: true,
            mock: true,
            message: format!("{} mock FIFO frame(s)", packets.len()),
            packets,
        };
    }
    let mut radio = match Cc1101Radio::open() {
        Ok(r) => r,
        Err(e) => {
            return FifoReport {
                ok: false,
                mock: false,
                packets: Vec::new(),
                message: e.to_string(),
            };
        }
    };
    if let Err(e) = radio.enter_fifo_rx(band, preset) {
        return FifoReport {
            ok: false,
            mock: false,
            packets: Vec::new(),
            message: e,
        };
    }
    let mut packets = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        if let Some(pkt) = radio.poll_fifo_packet(band, preset) {
            packets.push(pkt);
            if packets.len() >= 8 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    FifoReport {
        ok: true,
        mock: false,
        message: format!(
            "{} frame(s) captured on {} {}",
            packets.len(),
            band.antenna_label(),
            preset.label()
        ),
        packets,
    }
}

/// `raw` also reports the bursts that look like receiver noise.
pub fn ook_once(
    band: BandPreset,
    squelch_dbm: i16,
    raw: bool,
    mock: bool,
    timeout_ms: u64,
) -> OokReport {
    if mock {
        let mut bursts = ook::demo_ook_bursts(band);
        for b in &mut bursts {
            b.rtl433 = ook::decode_with_rtl433(b);
        }
        return OokReport {
            ok: true,
            mock: true,
            message: format!("{} mock OOK burst(s)", bursts.len()),
            bursts,
        };
    }
    let mut radio = match Cc1101Radio::open() {
        Ok(r) => r,
        Err(e) => {
            return OokReport {
                ok: false,
                mock: false,
                bursts: Vec::new(),
                message: e.to_string(),
            };
        }
    };
    if let Err(e) = radio.enter_ook_rx(band) {
        return OokReport {
            ok: false,
            mock: false,
            bursts: Vec::new(),
            message: e,
        };
    }
    let mut seg = ook::OokSegmenter::new();
    let mut ev_buf = Vec::with_capacity(64);
    let mut bursts = Vec::new();
    let mut noise = 0u32;
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        match radio.poll_ook_bursts(band, squelch_dbm, &mut seg, &mut ev_buf) {
            Ok(batch) => {
                for mut b in batch {
                    if !raw && !b.is_coherent() {
                        noise += 1;
                        continue;
                    }
                    b.rtl433 = ook::decode_with_rtl433(&b);
                    bursts.push(b);
                }
                if bursts.len() >= 8 {
                    break;
                }
            }
            Err(e) => {
                return OokReport {
                    ok: false,
                    mock: false,
                    bursts,
                    message: e,
                };
            }
        }
    }
    OokReport {
        ok: true,
        mock: false,
        message: format!(
            "{} OOK burst(s) captured on {}, {noise} noise burst(s) ignored",
            bursts.len(),
            band.antenna_label()
        ),
        bursts,
    }
}

fn parse_band(args: &[String]) -> BandPreset {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--band" {
            if let Some(val) = it.next().and_then(|s| BandPreset::parse(s)) {
                return val;
            }
        } else if let Some(val) = a.strip_prefix("--band=") {
            if let Some(b) = BandPreset::parse(val) {
                return b;
            }
        }
    }
    BandPreset::default()
}

pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:\n  cz-deck --subghz [--mock]\n  cz-deck --subghz --probe [--json] [--mock]\n  cz-deck --subghz --sweep-once [--band 315|433|868|915] [--json] [--mock]\n  cz-deck --subghz --fifo-once  [--band 315|433|868|915] [--json] [--mock]\n  cz-deck --subghz --ook-once   [--band 315|433|868|915] [--raw] [--json] [--mock]"
        );
        return Some(0);
    }
    let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
    let as_json = args.iter().any(|a| a == "--json");
    let band = parse_band(args);
    if args.iter().any(|a| a == "--probe") {
        let rep = probe_hardware(mock);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    if args.iter().any(|a| a == "--sweep-once") {
        let rep = sweep_once(band, mock);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    if args.iter().any(|a| a == "--fifo-once") {
        let rep = fifo_once(band, FifoPreset::default(), mock, 1200);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    if args.iter().any(|a| a == "--ook-once") {
        let raw = args.iter().any(|a| a == "--raw");
        let rep = ook_once(band, bands::DEFAULT_SQUELCH_DBM, raw, mock, 1500);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(if rep.ok {
            0
        } else {
            exit_code_for_msg(&rep.message)
        });
    }
    None
}

#[cfg(feature = "gui")]
mod gui {
    use super::*;

    fn save_snapshot(model: &Model) -> Result<(PathBuf, loot::LootDir), String> {
        let dir = loot::resolve(APP).map_err(|e| e.to_string())?;
        let stamp = utc_hms().replace(':', "");
        let filename = format!("subghz_{}_{stamp}.json", model.band.short_label());
        #[derive(Serialize)]
        struct Snapshot<'a> {
            band: BandPreset,
            preset: FifoPreset,
            squelch_dbm: i16,
            peak_freq_hz: u32,
            peak_hold_dbm: i16,
            live_dbm: &'a [i16],
            peak_dbm: &'a [i16],
            packets: &'a [FifoPacket],
        }
        let bytes = serde_json::to_vec_pretty(&Snapshot {
            band: model.band,
            preset: model.preset,
            squelch_dbm: model.squelch_dbm,
            peak_freq_hz: model.peak_freq_hz,
            peak_hold_dbm: model.peak_hold_dbm,
            live_dbm: &model.live_dbm,
            peak_dbm: &model.peak_dbm,
            packets: &model.packets,
        })
        .map_err(|e| e.to_string())?;
        let path = atomic_write_private(&dir.path, &filename, &bytes).map_err(|e| e.to_string())?;
        Ok((path, dir))
    }

    fn save_ook_burst(burst: &OokBurst) -> Result<(PathBuf, PathBuf, loot::LootDir), String> {
        let dir = loot::resolve(APP).map_err(|e| e.to_string())?;
        let stamp = format!("{}_{}", burst.ts.replace(':', ""), burst.id % 10_000);
        let base = format!("subghz_ook_{}_{stamp}", burst.band.short_label());
        let ook_text = ook::format_rtl433_ook(burst);
        let sub_text = ook::format_subghz_raw_sub(burst);
        let ook_path = atomic_write_private(&dir.path, &format!("{base}.ook"), ook_text.as_bytes())
            .map_err(|e| e.to_string())?;
        let sub_path = atomic_write_private(&dir.path, &format!("{base}.sub"), sub_text.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok((ook_path, sub_path, dir))
    }

    static WORKER: Worker = Worker::new();

    struct Inner {
        ui: slint::Weak<AppWindow>,
        model: Model,
        hub: Hub,
        toast_timer: slint::Timer,
        mock_timer: slint::Timer,
        mock_tick: u32,
        shown_toast: String,
        tick: slint::Timer,
        /// Counts the workers, so that a late result of an earlier one is not taken for the new.
        rx_no: u32,
        decode_tx: Option<SyncSender<OokBurst>>,
        decode_join: Option<thread::JoinHandle<()>>,
    }

    thread_local! {
        static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
    }

    fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
        INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
    }

    /// Hands a result of worker `no` to the screen, unless another worker took its place.
    fn post(no: u32, f: impl FnOnce(&mut Inner) + Send + 'static) {
        let _ = slint::invoke_from_event_loop(move || {
            with(|i| {
                if i.rx_no == no {
                    f(i);
                    i.render();
                }
            });
        });
    }

    impl Inner {
        fn render(&mut self) {
            let Some(ui) = self.ui.upgrade() else {
                return;
            };
            let screen = self.model.render();
            cz_kit::apply_screen!(&ui, &screen);
            let is_plot = self.model.view() == View::BandActivity;
            let is_ook_wave = self.model.view() == View::OokDetail;
            ui.set_show_spectrum(is_plot);
            ui.set_show_ook_wave(is_ook_wave);
            if is_ook_wave {
                let (caption, bars) = self.model.ook_wave_view();
                ui.set_wave_caption(caption.into());
                let segs: Vec<WaveSegment> = bars
                    .into_iter()
                    .map(|b| WaveSegment {
                        x_px: b.x_px,
                        w_px: b.w_px,
                        high: b.high,
                        sync: b.sync,
                    })
                    .collect();
                ui.set_wave_bars(ModelRc::new(VecModel::from(segs)));
            }
            if is_plot {
                let sp = self.model.spectrum_view();
                ui.set_callout(sp.callout.into());
                ui.set_callout_tone(sp.callout_tone);
                ui.set_status_tag(sp.status_tag.into());
                ui.set_status_tone(sp.status_tone);
                ui.set_sql_pct(sp.sql_pct);
                ui.set_axis_start(sp.axis_start.into());
                ui.set_axis_mid(sp.axis_mid.into());
                ui.set_axis_stop(sp.axis_stop.into());
                let rows: Vec<SpectrumBin> = (0..sp.live_pct.len())
                    .map(|i| SpectrumBin {
                        live_pct: sp.live_pct[i],
                        peak_pct: sp.peak_pct[i],
                        above_sql: sp.above_sql[i],
                    })
                    .collect();
                ui.set_bins(ModelRc::new(VecModel::from(rows)));
            }
            // The display shares the bus with the radio, so nothing changes while it sends.
            let settled = !self.model.transmitting;
            if settled && !screen.toast.is_empty() && screen.toast != self.shown_toast {
                self.toast_timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_secs(2),
                    || {
                        with(|i| {
                            i.model.toast.clear();
                            i.render();
                        });
                    },
                );
            }
            self.shown_toast = screen.toast;
        }

        fn ingest_ook_burst(&mut self, mut burst: OokBurst) {
            if !self.model.admits_ook(&burst) {
                return;
            }
            self.queue_decode(&mut burst);
            self.model.record_ook_burst(burst);
        }

        fn queue_decode(&self, burst: &mut OokBurst) {
            if let Some(tx) = &self.decode_tx {
                burst.decode_pending = tx.try_send(burst.clone()).is_ok();
            }
        }

        fn list_saved(&mut self) {
            match loot::resolve(APP) {
                Ok(dir) => {
                    let shared = loot::outside_session(APP, &dir);
                    let dirs: Vec<&Path> =
                        [Some(dir.path.as_path()), shared.as_deref()].into_iter().flatten().collect();
                    let files = saved::list(&dirs);
                    self.model.loot = Some(dir);
                    self.model.show_saved(files);
                }
                Err(e) => {
                    self.model.toast = "Cannot open captures".into();
                    self.model.push_log(e.to_string());
                }
            }
        }

        fn load_saved(&mut self, path: &Path) {
            let mut found = saved::load(path);
            for c in found.iter_mut().flatten() {
                if let Capture::Burst(b) = c {
                    self.queue_decode(b);
                }
            }
            self.model.show_loaded(found);
        }

        /// Gives the radio to one transmission. The receiver starts again after it.
        fn transmit(
            &mut self,
            freq_hz: u32,
            toast: &str,
            send: impl FnOnce(&mut Cc1101Radio, &TxPermit) -> Result<String, TxError> + Send + 'static,
        ) {
            let interlock = self.model.interlock.clone();
            let passive = cz_kit::system::passive_enabled();
            self.model.passive = passive;
            if self.model.demo {
                self.model.toast = match check_tx(freq_hz, &interlock, passive, false) {
                    Ok(()) => "Sent (demo)".into(),
                    Err(e) => e.toast().into(),
                };
                return;
            }
            let was_run = self.model.running;
            self.stop_worker();
            self.toast_timer.stop();
            self.model.transmitting = true;
            self.model.toast = toast.into();
            let no = self.rx_no;
            WORKER.start(move |stop| {
                let opened = Cc1101Radio::open();
                let fault = opened.as_ref().err().and_then(BusFault::of);
                let sent = opened.map_err(|e| TxError::Radio(e.to_string())).and_then(|mut radio| {
                    send(&mut radio, &TxPermit { interlock: &interlock, passive, stop })
                });
                let _ = slint::invoke_from_event_loop(move || {
                    with(|i| {
                        if let Some(fault) = fault {
                            i.model.set_preflight(PreflightCheck::bus_conflict(fault));
                        }
                        match sent {
                            Ok(done) => {
                                i.model.push_log(done.as_str());
                                i.model.toast = done;
                            }
                            Err(e) => {
                                i.model.toast = e.toast().into();
                                i.model.push_log(e.to_string());
                            }
                        }
                        if i.rx_no == no {
                            i.model.transmitting = false;
                            if was_run && fault.is_none() {
                                i.start_worker();
                            }
                        }
                        i.render();
                    });
                });
            });
        }

        fn replay(&mut self, capture: Capture) {
            let rx = (self.model.band, self.model.preset);
            self.transmit(capture.freq_hz(), "Replaying..", move |radio, permit| match capture {
                Capture::Frame(p) => radio
                    .tx_fifo_packet(&p, permit, rx)
                    .map(|()| format!("Replayed {} bytes", p.payload.len())),
                Capture::Burst(b) => {
                    radio.tx_ook_burst(b.freq_hz, &b.pulses, permit, rx).map(|whole| {
                        if whole {
                            format!("Replayed {} pulses", b.pulses.len())
                        } else {
                            "Replayed only 1.5 s".into()
                        }
                    })
                }
            });
        }

        /// Does not wait: the radio is free when the worker has seen its flag.
        fn stop_worker(&mut self) {
            self.rx_no = self.rx_no.wrapping_add(1);
            self.mock_timer.stop();
            WORKER.stop();
            self.model.running = false;
            self.model.transmitting = false;
        }

        fn start_worker(&mut self) {
            self.stop_worker();
            self.model.running = true;
            if self.model.demo {
                let band = self.model.band;
                self.model.apply_sweep(mock_sweep(band, self.mock_tick));
                if self.model.packets.is_empty() {
                    for p in mock_packets(band, self.model.last_fsk_preset) {
                        self.model.record_packet(p);
                    }
                }
                if !self.model.ook_bursts.iter().any(|b| b.band == band) {
                    for b in ook::demo_ook_bursts(band).into_iter().rev() {
                        self.ingest_ook_burst(b);
                    }
                }
                self.mock_timer.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(250),
                    || {
                        with(|i| {
                            i.mock_tick = i.mock_tick.wrapping_add(1);
                            let s = mock_sweep(i.model.band, i.mock_tick);
                            i.model.apply_sweep(s);
                            i.render();
                        });
                    },
                );
                return;
            }
            let band = self.model.band;
            let preset = self.model.preset;
            let squelch_dbm = self.model.squelch_dbm;
            let want_rx = self.model.stack.contains(View::Packets);
            let want_ook = want_rx && preset.is_ook();
            let no = self.rx_no;
            WORKER.start(move |stop| {
                // The full check powers and probes the Cap, so it runs only to explain a failure.
                let hw = ExpectedHardware::Cc1101Subghz;
                let fail = |e: String, check: PreflightCheck| {
                    post(no, move |i| {
                        i.model.running = false;
                        i.model.toast = if check.ready {
                            "Radio stopped"
                        } else {
                            "Cap unavailable"
                        }
                        .into();
                        i.model.push_log(e);
                        i.model.set_preflight(check);
                    });
                };
                let explain = || check_preflight_until(hw, false, Some(stop));
                if let Some(blocked) = passive_preflight(hw) {
                    return fail(blocked.detected.clone(), blocked);
                }
                let mut radio = match Cc1101Radio::open() {
                    Ok(r) => r,
                    Err(e) => {
                        // After a bus fault the Cap must not get power again.
                        let check =
                            BusFault::of(&e).map_or_else(explain, PreflightCheck::bus_conflict);
                        return fail(e.to_string(), check);
                    }
                };
                post(no, move |i| i.model.set_preflight(PreflightCheck::ok(hw)));
                if want_ook {
                    if let Err(e) = radio.enter_ook_rx(band) {
                        drop(radio);
                        return fail(e, explain());
                    }
                } else if want_rx {
                    if let Err(e) = radio.enter_fifo_rx(band, preset) {
                        drop(radio);
                        return fail(e, explain());
                    }
                }
                let mut seg = ook::OokSegmenter::new();
                let mut ev_buf = Vec::with_capacity(64);
                let mut answered = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    if want_ook {
                        match radio.poll_ook_bursts(band, squelch_dbm, &mut seg, &mut ev_buf) {
                            Ok(bursts) => {
                                for b in bursts {
                                    post(no, move |i| i.ingest_ook_burst(b));
                                }
                            }
                            Err(e) => {
                                drop(radio);
                                return fail(e, explain());
                            }
                        }
                        if answered.elapsed() >= Duration::from_secs(1) {
                            if !radio.answers() {
                                drop(radio);
                                return fail("CC1101 stopped answering".into(), explain());
                            }
                            answered = Instant::now();
                        }
                        continue;
                    }
                    if want_rx {
                        if let Some(pkt) = radio.poll_fifo_packet(band, preset) {
                            post(no, move |i| i.model.record_packet(pkt));
                        }
                        // An empty FIFO looks the same as a radio that is gone.
                        if answered.elapsed() >= Duration::from_secs(1) {
                            if !radio.answers() {
                                drop(radio);
                                return fail("CC1101 stopped answering".into(), explain());
                            }
                            answered = Instant::now();
                        }
                        thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    match radio.sweep_band(band) {
                        Ok(sample) => post(no, move |i| i.model.apply_sweep(sample)),
                        Err(e) => {
                            // The check needs the lock that the radio holds.
                            drop(radio);
                            return fail(e, explain());
                        }
                    }
                }
            });
        }

        fn run_effects(&mut self, effects: Vec<Effect>) {
            for eff in effects {
                match eff {
                    Effect::Quit => {
                        self.stop_worker();
                        cz_kit::shutdown::quit();
                    }
                    Effect::RetryPreflight => {
                        let demo = mock_enabled();
                        if demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() {
                            let chk = check_preflight(ExpectedHardware::Cc1101Subghz, demo);
                            self.model.set_preflight(chk);
                        } else {
                            self.start_worker();
                        }
                    }
                    Effect::EnterDemo => {
                        self.model.demo = true;
                        self.start_worker();
                    }
                    Effect::StartWorker => self.start_worker(),
                    Effect::StopWorker => self.stop_worker(),
                    Effect::BandChanged(_) | Effect::PresetChanged(_) => {
                        if self.model.running {
                            self.start_worker();
                        }
                    }
                    Effect::SendTestPing(band, preset) => {
                        self.transmit(band.center_hz(), "Sending ping..", move |radio, permit| {
                            radio.tx_test_ping(permit, (band, preset)).map(|()| "Ping sent".into())
                        });
                    }
                    Effect::Replay(capture) => self.replay(capture),
                    Effect::ListSaved => self.list_saved(),
                    Effect::LoadSaved(path) => self.load_saved(&path),
                    Effect::SaveSnapshot => match save_snapshot(&self.model) {
                        Ok((path, dir)) => {
                            self.model.toast = dir.mode.saved().into();
                            self.model.loot = Some(dir);
                            self.model.push_log(format!("saved {}", path.display()));
                        }
                        Err(e) => {
                            self.model.toast = "Save failed".into();
                            self.model.push_log(e);
                        }
                    },
                    Effect::SaveSinglePacket(pkt) => {
                        let res = loot::resolve(APP)
                            .map_err(|e| e.to_string())
                            .and_then(|dir| {
                                let stamp = utc_hms().replace(':', "");
                                let name =
                                    format!("subghz_pkt_{}_{stamp}.json", pkt.band.short_label());
                                let bytes =
                                    serde_json::to_vec_pretty(&pkt).map_err(|e| e.to_string())?;
                                let path = atomic_write_private(&dir.path, &name, &bytes)
                                    .map_err(|e| e.to_string())?;
                                Ok((path, dir))
                            });
                        match res {
                            Ok((path, dir)) => {
                                self.model.toast = dir.mode.saved().into();
                                self.model.loot = Some(dir);
                                self.model.push_log(format!("saved {}", path.display()));
                            }
                            Err(e) => {
                                self.model.toast = "Save failed".into();
                                self.model.push_log(e);
                            }
                        }
                    }
                    Effect::SaveOokBurst(burst) => match save_ook_burst(&burst) {
                        Ok((ook_path, sub_path, dir)) => {
                            self.model.toast = format!("{} (.ook/.sub)", dir.mode.saved());
                            self.model.loot = Some(dir);
                            self.model.push_log(format!(
                                "saved {} + {}",
                                ook_path.display(),
                                sub_path.display()
                            ));
                        }
                        Err(e) => {
                            self.model.toast = "Save failed".into();
                            self.model.push_log(e);
                        }
                    },
                    Effect::PushHub(target) => match self.hub.push(target) {
                        Ok(_) => self.model.toast = "Sent to Hub".into(),
                        Err(e) => {
                            self.model.toast = "Could not send to Hub".into();
                            self.model.push_log(e.to_string());
                        }
                    },
                }
            }
        }
    }

    pub struct App {
        pub ui: AppWindow,
        _panel: slint::Timer,
    }

    impl App {
        pub fn new() -> Result<Self, slint::PlatformError> {
            let ui = AppWindow::new()?;
            let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
            let chrome = ui.global::<DeckChrome>();
            chrome.set_app_title(TITLE.into());

            let demo = mock_enabled();
            let sync_preflight = demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
            // The radio opens behind the first screen. When that fails, the setup view says why.
            let preflight = if sync_preflight {
                check_preflight(ExpectedHardware::Cc1101Subghz, demo)
            } else {
                cz_cap::PreflightCheck::ok(ExpectedHardware::Cc1101Subghz)
            };
            let passive = cz_kit::system::passive_enabled();
            let loot = loot::resolve(APP).ok();
            let model = Model::new(demo, preflight, passive, loot);

            let (decode_tx, decode_join) = if Path::new(ook::RTL433_BIN).exists() {
                let (tx, rx) = mpsc::sync_channel::<OokBurst>(16);
                let handle = thread::spawn(move || {
                    while let Ok(burst) = rx.recv() {
                        let id = burst.id;
                        let decoded = ook::decode_with_rtl433(&burst);
                        let _ = slint::invoke_from_event_loop(move || {
                            with(|i| {
                                i.model.apply_ook_decode(id, decoded);
                                i.render();
                            });
                        });
                    }
                });
                (Some(tx), Some(handle))
            } else {
                (None, None)
            };

            INNER.with(|c| {
                *c.borrow_mut() = Some(Inner {
                    ui: ui.as_weak(),
                    model,
                    hub: Hub::open(),
                    toast_timer: slint::Timer::default(),
                    mock_timer: slint::Timer::default(),
                    mock_tick: 0,
                    shown_toast: String::new(),
                    tick: slint::Timer::default(),
                    rx_no: 0,
                    decode_tx,
                    decode_join,
                });
            });

            ui.global::<DeckChrome>()
                .on_deck_key(|text, ctrl, _shift, input_focused| {
                    let ctx = KeyCtx {
                        input_focused,
                        search_view: false,
                    };
                    let Some(key) = keys::map(&text, ctrl, ctx) else {
                        return false;
                    };
                    with(|i| {
                        i.model.passive = cz_kit::system::passive_enabled();
                        let eff = i.model.on_key(key);
                        i.run_effects(eff);
                        i.render();
                        true
                    })
                    .unwrap_or(false)
                });

            with(|i| {
                if i.model.demo || !sync_preflight {
                    i.start_worker();
                }
                i.tick
                    .start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
                        with(|i| {
                            let passive = cz_kit::system::passive_enabled();
                            if passive != i.model.passive {
                                i.model.passive = passive;
                                i.render();
                            }
                        });
                    });
                i.render();
            });
            Ok(Self { ui, _panel: panel })
        }

        pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
            with(|i| f(&i.model))
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            let join = with(|i| {
                i.stop_worker();
                i.decode_tx = None;
                i.decode_join.take()
            })
            .flatten();
            if let Some(h) = join {
                let _ = h.join();
            }
            WORKER.finish(EXIT_WAIT);
            INNER.with(|c| {
                if let Ok(mut g) = c.try_borrow_mut() {
                    *g = None;
                }
            });
        }
    }

    pub fn run() -> Result<(), slint::PlatformError> {
        cz_kit::init_backend_env();
        cz_kit::shutdown::install();
        cz_kit::shutdown::on_exit(|| {
            WORKER.finish(EXIT_WAIT);
            cz_cap::emergency_teardown();
        });
        let app = App::new()?;
        app.ui.run()?;
        cz_kit::shutdown::cleanup();
        Ok(())
    }
}

#[cfg(feature = "gui")]
pub use gui::{run, App};
