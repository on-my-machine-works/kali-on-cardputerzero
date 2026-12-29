pub mod decoder;
pub mod pcap;
#[cfg(feature = "gui")]
pub mod state;
pub mod sx1262;

#[cfg(feature = "gui")]
use std::cell::RefCell;
#[cfg(feature = "gui")]
use std::os::unix::process::CommandExt;
#[cfg(feature = "gui")]
use std::path::PathBuf;
#[cfg(feature = "gui")]
use std::process::{Command, Stdio};
#[cfg(feature = "gui")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(feature = "gui")]
use cz_cap::{
    atomic_write_private, check_preflight, check_preflight_until, loot, passive_preflight,
    ExpectedHardware, StorageMode, TxInterlock, Worker, EXIT_WAIT,
};
use cz_cap::{exit_code_for_msg, passive_enabled};
#[cfg(feature = "gui")]
use cz_hub::Hub;
#[cfg(feature = "gui")]
use cz_kit::keys::{self, KeyCtx};
use serde::Serialize;
#[cfg(feature = "gui")]
use slint::{ComponentHandle, ModelRc, VecModel};

pub use decoder::{decode_payload, encode_hex, LoraPacket};
#[cfg(feature = "gui")]
use state::{Effect, Model, View, TITLE};
use sx1262::utc_hms;
pub use sx1262::{HardwareStatus, HopPlan, RadioConfig, Sx1262Radio};

pub const APP: &str = "cz-loramon";

#[cfg(feature = "gui")]
slint::include_modules!();

#[derive(Clone, Debug, Serialize)]
pub struct ProbeReport {
    pub ok: bool,
    pub mock: bool,
    pub hardware: Option<HardwareStatus>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RxReport {
    pub ok: bool,
    pub mock: bool,
    pub hardware: Option<HardwareStatus>,
    pub packets: Vec<LoraPacket>,
    pub message: String,
}

pub fn mock_enabled() -> bool {
    if std::env::args().any(|a| a == "--mock") {
        return true;
    }
    if std::env::var("CZ_MOCK_HW")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
    {
        return true;
    }
    if std::env::var("CZ_MOCK_CAP")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    #[cfg(feature = "gui")]
    if cz_runner::fixture_mode() {
        return true;
    }
    false
}

pub fn mock_frames(cfg: RadioConfig) -> Vec<LoraPacket> {
    let mut join = vec![0x00u8];
    join.extend_from_slice(&[0x70, 0xB3, 0xD5, 0x7E, 0xD0, 0x05, 0x00, 0x01]);
    join.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0xA8]);
    join.extend_from_slice(&[0x42, 0x00, 0xAA, 0xBB, 0xCC, 0xDD]);

    let conf_up = vec![
        0x80, 0xEF, 0xBE, 0xAD, 0xDE, 0x00, 0x2A, 0x00, 0x01, 0x48, 0x49, 0x11, 0x22, 0x33, 0x44,
    ];
    let mut mesh = vec![
        0xFF, 0xFF, 0xFF, 0xFF, 0x44, 0x33, 0x22, 0x11, 0x55, 0x66, 0x77, 0x88,
    ];
    mesh.extend_from_slice(b"MESH");

    // MeshCore v1 Flood Advert (hdr=0x11: Flood + Advert, path_len=1)
    let mut mcore = vec![0x11, 0x01, 0x7A];
    mcore.extend_from_slice(&[0x4D, 0x43, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);

    let items = if cfg.sync_word == 0x12 && cfg.bw_khz < 90.0 {
        vec![
            (0x12u8, mcore, -69i16, 8.2f32),
            (0x2Bu8, mesh, -86i16, 2.0f32),
            (0x34u8, conf_up, -94i16, -1.5f32),
        ]
    } else {
        vec![
            (0x34u8, join, -72i16, 7.5f32),
            (0x34u8, conf_up, -84i16, 3.2f32),
            (0x12u8, mcore, -91i16, 1.8f32),
            (0x2Bu8, mesh, -96i16, -2.5f32),
        ]
    };
    items
        .into_iter()
        .map(|(sw, payload, rssi, snr)| {
            let payload_hex = encode_hex(&payload);
            let decoded = decode_payload(&payload, sw);
            LoraPacket {
                ts: utc_hms(),
                freq_hz: cfg.freq_hz(),
                freq_mhz: cfg.freq_mhz,
                sf: cfg.sf,
                bw_khz: cfg.bw_khz,
                sync_word: sw,
                rssi_dbm: rssi,
                snr_db: snr,
                crc_ok: true,
                payload,
                payload_hex,
                decoded,
            }
        })
        .collect()
}

pub fn probe_hardware(cfg: RadioConfig, mock: bool) -> ProbeReport {
    if mock {
        return ProbeReport {
            ok: true,
            mock: true,
            hardware: Some(HardwareStatus {
                legacy_no_expander: false,
                pi4ioe_before: Some(cz_cap::ExpanderRegs {
                    chip_id: 0xA0,
                    io_dir: 0x00,
                    out_state: 0x00,
                    out_hiz: 0xFF,
                }),
                pi4ioe_enabled: Some(cz_cap::ExpanderRegs {
                    chip_id: 0xA0,
                    io_dir: 0x01,
                    out_state: 0x01,
                    out_hiz: 0xFE,
                }),
                p0_only_preserved: true,
                status_byte: 0x52,
                mode: "RX".into(),
                device_errors: 0,
                rssi_inst_dbm: -108,
            }),
            message: "SX1262 mode=RX errs=0 rssi=-108dBm (mock)".into(),
        };
    }
    match Sx1262Radio::open(cfg).and_then(|r| r.inspect()) {
        Ok(hw) => ProbeReport {
            ok: hw.device_errors == 0 && hw.mode == "RX",
            mock: false,
            message: format!(
                "SX1262 mode={} errs=0x{:04x} rssi={}dBm p0_ok={}",
                hw.mode, hw.device_errors, hw.rssi_inst_dbm, hw.p0_only_preserved
            ),
            hardware: Some(hw),
        },
        Err(e) => ProbeReport {
            ok: false,
            mock: false,
            hardware: None,
            message: e,
        },
    }
}

pub fn rx_once(cfg: RadioConfig, hop: HopPlan, timeout_ms: u64, mock: bool) -> RxReport {
    if mock {
        let packets = mock_frames(cfg);
        return RxReport {
            ok: true,
            mock: true,
            hardware: probe_hardware(cfg, true).hardware,
            message: format!("{} mock LoRa frame(s)", packets.len()),
            packets,
        };
    }
    let failed = |message| RxReport {
        ok: false,
        mock: false,
        hardware: None,
        packets: Vec::new(),
        message,
    };
    let radio = match Sx1262Radio::open(cfg) {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    let hw = radio.inspect().ok();
    let mut packets = Vec::new();
    let (mut stops, mut holds) = (0usize, 0u32);
    let start = Instant::now();
    let over = || start.elapsed() >= Duration::from_millis(timeout_ms) || passive_enabled();
    while !over() {
        if hop != HopPlan::Off {
            match radio.hop_visit(hop.config_at(stops, cfg), &over) {
                Ok(visit) => {
                    stops += 1;
                    holds += u32::from(visit.held);
                    packets.extend(visit.packet);
                }
                Err(e) => return failed(e),
            }
            continue;
        }
        if let Some(pkt) = radio.poll_rx(cfg) {
            packets.push(pkt);
            if packets.len() >= 8 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    let ok = hw
        .as_ref()
        .is_some_and(|h| h.device_errors == 0 && h.mode == "RX");
    RxReport {
        ok,
        mock: false,
        hardware: hw,
        message: if hop == HopPlan::Off {
            format!(
                "{} frame(s) captured @ {:.3} MHz SF{} {} SW:0x{:02X}",
                packets.len(),
                cfg.freq_mhz,
                cfg.sf,
                cfg.bw_label(),
                cfg.sync_word
            )
        } else {
            format!(
                "{} frame(s) captured on {} {}: {stops} stop(s) in {} ms, {holds} hold(s)",
                packets.len(),
                hop.label(),
                cfg.modem_label(hop.has_own_sf()),
                start.elapsed().as_millis()
            )
        },
        packets,
    }
}

fn flag_val(args: &[String], name: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

fn parse_sync(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u8>().ok()
    }
}

fn parse_preset_cli(raw: &str) -> Option<RadioConfig> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "meshtastic" => Some(RadioConfig {
            freq_mhz: 906.875,
            sf: 11,
            bw_khz: 250.0,
            sync_word: 0x2B,
        }),
        "meshcore-us" | "mc-us" => Some(RadioConfig {
            freq_mhz: 910.525,
            sf: 8,
            bw_khz: 62.5,
            sync_word: 0x12,
        }),
        "meshcore-eu" | "mc-eu" | "meshcore" => Some(RadioConfig {
            freq_mhz: 869.618,
            sf: 8,
            bw_khz: 62.5,
            sync_word: 0x12,
        }),
        "lorawan" => Some(RadioConfig {
            freq_mhz: 903.9,
            sf: 7,
            bw_khz: 125.0,
            sync_word: 0x34,
        }),
        "ping" => Some(RadioConfig::default()),
        _ => None,
    }
}

pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:\n  cz-deck --loramon [--mock]\n  cz-deck --loramon --probe [--preset NAME] [--freq MHZ] [--sf N] [--bw KHZ] [--sync 0x12] [--json] [--mock]\n  cz-deck --loramon --rx-once [--hop mesh-us|mesh-eu|lorawan-us|lorawan-eu] [--preset NAME] [--freq MHZ] [--sf N] [--bw KHZ] [--sync 0x12] [--timeout-ms N] [--json] [--mock]"
        );
        return Some(0);
    }

    let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
    let as_json = args.iter().any(|a| a == "--json");
    let hop = match flag_val(args, "--hop") {
        Some(name) => match HopPlan::parse(&name) {
            Some(plan) => plan,
            None => {
                eprintln!("unknown hop plan: {name}");
                return Some(2);
            }
        },
        None => HopPlan::Off,
    };
    let mut cfg = flag_val(args, "--preset")
        .and_then(|s| parse_preset_cli(&s))
        .or_else(|| hop.base_config())
        .unwrap_or_default();
    if let Some(f) = flag_val(args, "--freq").and_then(|s| s.parse::<f32>().ok()) {
        cfg.freq_mhz = f;
    }
    if let Some(sf) = flag_val(args, "--sf").and_then(|s| s.parse::<u8>().ok()) {
        cfg.sf = sf;
    }
    if let Some(bw) = flag_val(args, "--bw").and_then(|s| s.parse::<f32>().ok()) {
        cfg.bw_khz = bw;
    }
    if let Some(sw) = flag_val(args, "--sync").and_then(|s| parse_sync(&s)) {
        cfg.sync_word = sw;
    }
    let timeout_ms = flag_val(args, "--timeout-ms")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1200);

    if args.iter().any(|a| a == "--probe") {
        let rep = probe_hardware(cfg, mock);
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
    if args.iter().any(|a| a == "--rx-once") {
        let rep = rx_once(cfg, hop, timeout_ms, mock);
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
            for p in &rep.packets {
                println!(
                    "  {} {} {}dBm SNR:{:+.1}",
                    p.decoded.kind.short_tag(),
                    p.decoded.summary,
                    p.rssi_dbm,
                    p.snr_db
                );
            }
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

    /// The service starts again when the app ends.
    static PAUSED_MESH: AtomicBool = AtomicBool::new(false);
    static WORKER: Worker = Worker::new();

    /// For the end of the app. The service needs the radio, so it starts after the worker ended.
    fn resume_mesh_if_paused() {
        WORKER.finish(EXIT_WAIT);
        // Passive may have come on since. The node transmits on its own, so it stays stopped.
        if PAUSED_MESH.swap(false, Ordering::AcqRel) && !cz_kit::system::passive_enabled() {
            // Not waited for, and in its own group, so that it goes on when the app is gone.
            let _ = Command::new("sudo")
                .args(["-n", "/usr/bin/systemctl", "start", "meshtasticd.service"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
        }
    }

    fn save_loot(model: &Model) -> Result<(PathBuf, PathBuf, loot::LootDir), String> {
        let dir = loot::resolve(APP).map_err(|e| e.to_string())?;
        let stamp = utc_hms().replace(':', "");
        let epoch_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(1_735_390_000);
        let pcap_bytes = pcap::build_loratap_pcap(&model.frames, epoch_s);
        let jsonl_text = pcap::build_loramon_jsonl(&model.frames);
        let pcap_path =
            atomic_write_private(&dir.path, &format!("loramon_{stamp}.pcap"), &pcap_bytes)
                .map_err(|e| e.to_string())?;
        let jsonl_path = atomic_write_private(
            &dir.path,
            &format!("loramon_{stamp}.jsonl"),
            jsonl_text.as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        Ok((pcap_path, jsonl_path, dir))
    }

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
            let is_mon = self.model.view() == View::Stream;
            ui.set_show_monitor(is_mon);
            if is_mon {
                let mv = self.model.monitor_view();
                ui.set_kpi_left(mv.kpi_left.into());
                ui.set_kpi_right(mv.kpi_right.into());
                ui.set_kpi_tone(mv.kpi_tone);
                ui.set_selected_row(mv.selected_row);
                ui.set_spark_left(mv.spark_left.into());
                ui.set_spark_right(mv.spark_right.into());
                let rows: Vec<LoraFrameRow> = mv
                    .rows
                    .into_iter()
                    .map(|r| LoraFrameRow {
                        tag: r.tag.into(),
                        summary: r.summary.into(),
                        meta: r.meta.into(),
                        tone: r.tone,
                    })
                    .collect();
                ui.set_frames(ModelRc::new(VecModel::from(rows)));
                let spark: Vec<SparkBar> = mv
                    .spark_pct
                    .into_iter()
                    .zip(mv.spark_good)
                    .map(|(pct, good)| SparkBar { pct, good })
                    .collect();
                ui.set_spark(ModelRc::new(VecModel::from(spark)));
            }
            if self.model.toast != self.shown_toast {
                self.shown_toast = self.model.toast.clone();
                if !self.shown_toast.is_empty() {
                    self.toast_timer.start(
                        slint::TimerMode::SingleShot,
                        Duration::from_secs(2),
                        || {
                            with(|i| {
                                i.model.toast.clear();
                                i.shown_toast.clear();
                                i.render();
                            });
                        },
                    );
                }
            }
        }

        /// Does not wait: the radio is free when the worker has seen its flag.
        fn stop_worker(&mut self) {
            self.rx_no = self.rx_no.wrapping_add(1);
            self.mock_timer.stop();
            WORKER.stop();
            self.model.running = false;
        }

        fn seed_demo_frames(&mut self) {
            if self.model.frames.is_empty() {
                let mut pkts = mock_frames(self.model.cfg);
                for (idx, p) in pkts.iter_mut().enumerate() {
                    let at = self.model.hop.config_at(idx, self.model.cfg);
                    p.freq_hz = at.freq_hz();
                    p.freq_mhz = at.freq_mhz;
                    p.sf = at.sf;
                }
                for p in pkts {
                    self.model.record_frame(p);
                }
            }
            if self.model.spark_rssi.is_empty() {
                for k in 0..24i16 {
                    let r = -106 + ((k * 7) % 30);
                    let s = -4.0 + ((k * 3) % 14) as f32;
                    self.model.push_spark(r, s);
                }
            }
        }

        fn start_rx(&mut self) {
            self.stop_worker();
            self.model.running = true;
            if self.model.demo {
                self.seed_demo_frames();
                self.mock_timer.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(600),
                    || {
                        with(|i| {
                            i.mock_tick = i.mock_tick.wrapping_add(1);
                            let r = -102 + ((i.mock_tick as i16 * 5) % 24);
                            let s = -3.0 + ((i.mock_tick * 3) % 12) as f32;
                            i.model.push_spark(r, s);
                            i.render();
                        });
                    },
                );
                return;
            }

            let no = self.rx_no;
            let cfg = self.model.cfg;
            let hop = self.model.hop;
            WORKER.start(move |stop| {
                // The full check powers and probes the Cap, so it runs only to explain a failure.
                let hw = ExpectedHardware::Lora1262;
                let opened = match passive_preflight(hw) {
                    Some(blocked) => Err((blocked.detected.clone(), blocked)),
                    None => Sx1262Radio::open(cfg)
                        .map_err(|e| (e, check_preflight_until(hw, false, Some(stop)))),
                };
                let radio = match opened {
                    Ok(r) => r,
                    Err((e, check)) => {
                        return post(no, move |i| {
                            i.model.running = false;
                            i.model.toast = "Radio unavailable".into();
                            i.model.push_log(format!("open err: {e}"));
                            i.model.set_preflight(check);
                        });
                    }
                };
                post(no, move |i| {
                    i.model.set_preflight(cz_cap::PreflightCheck::ok(hw));
                });
                let mut ticks = 0u32;
                let mut stops = 0usize;
                let mut rssi_at = Instant::now();
                let quit = || stop.load(Ordering::Relaxed) || passive_enabled();
                while !stop.load(Ordering::Relaxed) {
                    if let Some(blocked) =
                        passive_enabled().then(|| passive_preflight(hw)).flatten()
                    {
                        drop(radio);
                        return post(no, move |i| {
                            i.model.running = false;
                            i.model.passive = true;
                            i.model.toast = "Stopped by Passive".into();
                            i.model.set_preflight(blocked);
                        });
                    }
                    if hop != HopPlan::Off {
                        match radio.hop_visit(hop.config_at(stops, cfg), &quit) {
                            Ok(visit) => {
                                stops = stops.wrapping_add(1);
                                if let Some(pkt) = visit.packet {
                                    post(no, move |i| i.model.record_frame(pkt));
                                }
                            }
                            Err(e) => {
                                drop(radio);
                                let check = check_preflight_until(hw, false, Some(stop));
                                return post(no, move |i| {
                                    i.model.running = false;
                                    i.model.toast = "Hop failed".into();
                                    i.model.push_log(e);
                                    i.model.set_preflight(check);
                                });
                            }
                        }
                        if rssi_at.elapsed() >= Duration::from_millis(500) {
                            rssi_at = Instant::now();
                            if let Ok(rssi) = radio.hop_rssi_dbm() {
                                post(no, move |i| i.model.push_spark(rssi, -1.0));
                            }
                        }
                        continue;
                    }
                    if let Some(pkt) = radio.poll_rx(cfg) {
                        post(no, move |i| i.model.record_frame(pkt));
                    } else if ticks.is_multiple_of(8) {
                        if let Ok(rssi) = radio.rssi_inst_dbm() {
                            post(no, move |i| i.model.push_spark(rssi, -1.0));
                        }
                    }
                    ticks = ticks.wrapping_add(1);
                    thread::sleep(Duration::from_millis(40));
                }
            });
        }

        fn stop_mesh(&mut self, takeover: bool) {
            if self.model.demo {
                self.model.mesh_stopped(takeover);
                self.model
                    .set_preflight(cz_cap::PreflightCheck::ok(ExpectedHardware::Lora1262));
                self.start_rx();
                return;
            }
            self.model.toast = "Stopping mesh..".into();
            self.stop_worker();
            let no = self.rx_no;
            WORKER.start(move |_| {
                let ok = Command::new("sudo")
                    .args(["-n", "/usr/bin/systemctl", "stop", "meshtasticd.service"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if ok {
                    PAUSED_MESH.store(takeover, Ordering::Release);
                }
                post(no, move |i| {
                    if ok {
                        i.model.mesh_stopped(takeover);
                    } else {
                        i.model.toast = "Could not stop mesh".into();
                    }
                    i.start_rx();
                });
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
                            let chk = check_preflight(ExpectedHardware::Lora1262, demo);
                            self.model.set_preflight(chk);
                        } else {
                            self.model.toast = "Checking Cap..".into();
                            // The check that runs now answers this press too.
                            if !self.model.running {
                                self.start_rx();
                            }
                        }
                    }
                    Effect::Takeover => self.stop_mesh(true),
                    Effect::StopMesh => self.stop_mesh(false),
                    Effect::EnterDemo => {
                        self.model.demo = true;
                        self.start_rx();
                    }
                    Effect::StartRx => self.start_rx(),
                    Effect::StopRx => self.stop_worker(),
                    Effect::Reconfigure(_) => {
                        if self.model.running {
                            self.start_rx();
                        }
                    }
                    Effect::SendPing(cfg) => {
                        let mut lock = TxInterlock::new();
                        if self.model.tx_armed() {
                            lock.confirm_antenna("868/915 MHz");
                        }
                        if self.model.demo {
                            self.model.toast = "Demo ping sent".into();
                            self.model
                                .push_log(format!("DEMO TX ping @ {:.1}M", cfg.freq_mhz));
                        } else {
                            let passive = cz_kit::system::passive_enabled();
                            self.model.passive = passive;
                            let was_rx = self.model.running;
                            self.stop_worker();
                            let no = self.rx_no;
                            self.model.toast = "Sending ping..".into();
                            WORKER.start(move |_| {
                                let res = Sx1262Radio::open(cfg)
                                    .and_then(|mut r| r.tx_ping(cfg, &lock, passive));
                                let _ = slint::invoke_from_event_loop(move || {
                                    with(|i| {
                                        match res {
                                            Ok(()) => {
                                                i.model.toast = "Ping sent".into();
                                                i.model.push_log("TX CZ-LORA-PING ok");
                                            }
                                            Err(e) => {
                                                i.model.toast = "TX blocked".into();
                                                i.model.push_log(format!("TX err: {e}"));
                                            }
                                        }
                                        if was_rx && i.rx_no == no {
                                            i.start_rx();
                                        }
                                        i.render();
                                    });
                                });
                            });
                        }
                    }
                    Effect::SaveLoot => match save_loot(&self.model) {
                        Ok((pcap_path, jsonl_path, dir)) => {
                            self.model.toast = dir.mode.saved().into();
                            if dir.mode == StorageMode::TmpfsFallback {
                                self.model.push_log(
                                    "Vault locked: saved in temporary RAM (clears on power-off)",
                                );
                            }
                            self.model.loot = Some(dir);
                            self.model.push_log(format!(
                                "saved {} + {}",
                                pcap_path.display(),
                                jsonl_path.display()
                            ));
                        }
                        Err(e) => {
                            self.model.toast = "Save failed".into();
                            self.model.push_log(format!("save err: {e}"));
                        }
                    },
                    Effect::SaveSingleFrame(pkt) => {
                        let res = loot::resolve(APP)
                            .map_err(|e| e.to_string())
                            .and_then(|dir| {
                                let stamp = utc_hms().replace(':', "");
                                let name = format!("loramon_pkt_{stamp}.json");
                                let bytes = serde_json::to_vec_pretty(&pkt).map_err(|e| e.to_string())?;
                                let path = atomic_write_private(&dir.path, &name, &bytes)
                                    .map_err(|e| e.to_string())?;
                                Ok((path, dir))
                            });
                        match res {
                            Ok((path, dir)) => {
                                self.model.toast = dir.mode.saved().into();
                                self.model.loot = Some(dir);
                                self.model.push_log(format!("wrote {}", path.display()));
                            }
                            Err(e) => {
                                self.model.toast = "Save failed".into();
                                self.model.push_log(format!("save err: {e}"));
                            }
                        }
                    }
                    Effect::PushHub(target) => match self.hub.push(target) {
                        Ok(_) => self.model.toast = "Sent to Hub".into(),
                        Err(e) => {
                            self.model.toast = "Could not send to Hub".into();
                            self.model.push_log(format!("hub err: {e}"));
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
                check_preflight(ExpectedHardware::Lora1262, demo)
            } else {
                cz_cap::PreflightCheck::ok(ExpectedHardware::Lora1262)
            };
            let passive = cz_kit::system::passive_enabled();
            let loot = loot::resolve(APP).ok();
            let model = Model::new(demo, passive, preflight, loot);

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
                    i.start_rx();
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
            with(Inner::stop_worker);
            resume_mesh_if_paused();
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
            resume_mesh_if_paused();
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
