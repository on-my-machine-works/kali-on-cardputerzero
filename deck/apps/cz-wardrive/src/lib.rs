use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cz_cap::gpsd::{parse_gpsd_line, GnssFix};
use cz_cap::{
    check_preflight, exit_code_for_io, lock_status, loot, CapSession, ExpectedHardware, LockOwner,
    StorageMode,
};
use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Job, Spec};
use serde::Serialize;
use slint::ComponentHandle;

pub mod gpx;
pub mod parse;
pub mod state;
pub mod wigle;

use state::{CaptureMode, Effect, Model, APP, TITLE};

slint::include_modules!();

static ACTIVE_MON: Mutex<Option<String>> = Mutex::new(None);
static CAP_SESSION: Mutex<Option<CapSession>> = Mutex::new(None);
static GPS_WORKER: Mutex<Option<(Arc<AtomicBool>, thread::JoinHandle<()>)>> = Mutex::new(None);

fn stop_gps_worker() {
    let active = GPS_WORKER.lock().ok().and_then(|mut g| g.take());
    if let Some((flag, handle)) = active {
        flag.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}

fn stop_active_mon() {
    if let Ok(mut g) = ACTIVE_MON.lock() {
        if let Some(iface) = g.take() {
            let _ = Command::new("sudo")
                .args(["-n", "/usr/bin/cz-wardrive-mon", "stop", &iface])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn release_cap_session() {
    if let Ok(mut g) = CAP_SESSION.lock() {
        if let Some(mut s) = g.take() {
            s.restore();
        }
    }
}

const MOCK_GPSD: &str = concat!(
    r#"{"class":"SKY","hdop":1.1,"satellites":[{"PRN":1,"used":true},{"PRN":3,"used":true},{"PRN":5,"used":true},{"PRN":8,"used":true},{"PRN":11,"used":true},{"PRN":14,"used":true},{"PRN":17,"used":true},{"PRN":22,"used":true},{"PRN":24,"used":true},{"PRN":29,"used":false}]}"#,
    "\n",
    r#"{"class":"TPV","mode":3,"time":"2026-12-21T10:15:00.000Z","lat":37.774929,"lon":-122.419416,"altMSL":18.4,"speed":1.5}"#,
    "\n"
);

const MOCK_IW: &str = "\
BSS aa:bb:cc:11:22:01(on wlan0)
\tfreq: 2437
\tsignal: -54.00 dBm
\tSSID: CorpNet-Guest
\tDS Parameter set: channel 6
\tRSN: * Version: 1
\t\t * Authentication suites: PSK
BSS aa:bb:cc:11:22:02(on wlan0)
\tfreq: 2412
\tsignal: -67.00 dBm
\tSSID: 5G-IoT-Backhaul
\tDS Parameter set: channel 1
\tRSN: * Version: 1
\t\t * Authentication suites: SAE PSK
BSS aa:bb:cc:11:22:03(on wlan0)
\tfreq: 2462
\tsignal: -79.00 dBm
\tSSID:
\tDS Parameter set: channel 11
\tRSN: * Version: 1
\t\t * Authentication suites: IEEE 802.1X
";

const MOCK_BT: &str = "\
[NEW] Device 10:20:30:40:50:01 WatchTag-01
[CHG] Device 10:20:30:40:50:01 RSSI: 0xffffffc6 (-58)
[NEW] Device 10:20:30:40:50:02 Earbuds-LE
[CHG] Device 10:20:30:40:50:02 RSSI: 0xffffffb6 (-74)
";

fn mock_enabled() -> bool {
    if std::env::args().any(|a| a == "--mock") {
        return true;
    }
    if matches!(
        std::env::var("CZ_MOCK_HW").ok().as_deref().map(str::trim),
        Some("1" | "true" | "yes" | "on")
    ) {
        return true;
    }
    cz_runner::fixture_mode()
}

#[derive(Serialize)]
struct WardriveStatusJson {
    ok: bool,
    mock: bool,
    wifi_ready: bool,
    gps_ready: bool,
    gps_status: String,
    uart_live: bool,
    ext_ifaces: Vec<String>,
    locked: bool,
    lock_owner: Option<LockOwner>,
    storage: String,
    message: String,
}

#[derive(Serialize)]
struct WardriveScanJson {
    ok: bool,
    mock: bool,
    wifi_count: usize,
    ble_count: usize,
    sightings: Vec<parse::Sighting>,
    message: String,
}

pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage:\n  cz-deck --wardrive [--mock]\n  cz-deck --wardrive --status [--json] [--mock]\n  cz-deck --wardrive --scan-once [--json] [--mock]"
        );
        return Some(0);
    }
    let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
    let as_json = args.iter().any(|a| a == "--json");
    if args.iter().any(|a| a == "--status") {
        let chk = check_preflight(ExpectedHardware::WardriveGnss, mock);
        let lk = lock_status();
        let ext_ifaces = parse::detect_external_wifi_ifaces();
        let uart_live = std::path::Path::new(cz_cap::pins::UART_DEV).exists();
        let storage = match loot::resolve(APP) {
            Ok(d) if d.mode == StorageMode::TmpfsFallback => "tmpfs".into(),
            Ok(d) if d.mode == StorageMode::Vault => "vault".into(),
            Ok(_) => "local".into(),
            Err(_) => "error".into(),
        };
        let message = if chk.ready {
            "Cap LoRa-1262 (GPS) + Wi-Fi ready".into()
        } else if chk.wifi_ready {
            format!("Wi-Fi ready; {}", chk.detected)
        } else {
            chk.detected.clone()
        };
        let st = WardriveStatusJson {
            ok: chk.ready,
            mock,
            wifi_ready: chk.wifi_ready,
            gps_ready: chk.ready,
            gps_status: chk.detected,
            uart_live,
            ext_ifaces,
            locked: lk.locked,
            lock_owner: lk.owner,
            storage,
            message,
        };
        if as_json {
            println!("{}", serde_json::to_string_pretty(&st).unwrap());
        } else {
            println!("{}", st.message);
        }
        return Some(if st.ok {
            0
        } else {
            cz_cap::exit_code_for_msg(&st.gps_status)
        });
    }
    if args.iter().any(|a| a == "--scan-once") {
        let mut _session = None;
        let gnss_ok = !mock
            && !cz_cap::spidev_nfc_present()
            && std::path::Path::new(cz_cap::pins::UART_DEV).exists()
            && check_preflight(ExpectedHardware::GnssUart, false).ready;
        if gnss_ok {
            match CapSession::acquire_for(APP, "lora1262-gnss") {
                Ok(mut s) => {
                    let _ = s.enable_ext_5v(true);
                    _session = Some(s);
                }
                Err(e) => {
                    let code = exit_code_for_io(&e);
                    let rep = WardriveScanJson {
                        ok: false,
                        mock: false,
                        wifi_count: 0,
                        ble_count: 0,
                        sightings: Vec::new(),
                        message: e.to_string(),
                    };
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                    } else {
                        eprintln!("cz-wardrive: {}", rep.message);
                    }
                    return Some(code);
                }
            }
        }
        let (aps, devs) = if mock {
            (
                parse::parse_iw_scan(MOCK_IW),
                parse::parse_bt_devices(MOCK_BT),
            )
        } else {
            let iw_args: &[&str] = if cz_kit::system::stealth_active() {
                &["-n", "/usr/sbin/iw", "dev", "wlan0", "scan", "passive"]
            } else {
                &["-n", "/usr/sbin/iw", "dev", "wlan0", "scan"]
            };
            let iw = Command::new("sudo")
                .args(iw_args)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let bt = Command::new("bluetoothctl")
                .args(["devices"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            (parse::parse_iw_scan(&iw), parse::parse_bt_devices(&bt))
        };
        let wifi_count = aps.len();
        let ble_count = devs.len();
        let mut sightings = aps;
        sightings.extend(devs);
        let rep = WardriveScanJson {
            ok: true,
            mock,
            wifi_count,
            ble_count,
            sightings,
            message: format!("{wifi_count} Wi-Fi, {ble_count} BLE"),
        };
        if as_json {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap());
        } else {
            println!("{}", rep.message);
        }
        return Some(0);
    }
    None
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    scan_job: Option<Job>,
    bt_job: Option<Job>,
    ext_job: Option<Job>,
    scan_timer: slint::Timer,
    toast_timer: slint::Timer,
    shown_toast: String,
    ext_tsv_path: Option<PathBuf>,
    ext_tsv_offset: usize,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post(f: impl FnOnce(&mut Inner) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with(|i| {
            f(i);
            i.render();
        });
    });
}

impl Inner {
    fn render(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let screen = self.model.render();
        cz_kit::apply_screen!(ui, &screen);
        if !self.model.toast.is_empty() && self.model.toast != self.shown_toast {
            self.toast_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(2500),
                || {
                    with(|i| {
                        i.model.toast.clear();
                        i.render();
                    });
                },
            );
        }
        self.shown_toast = self.model.toast.clone();
    }

    fn run_effects(&mut self, effects: Vec<Effect>) {
        for eff in effects {
            match eff {
                Effect::Quit => {
                    self.stop_survey();
                    cz_kit::shutdown::quit();
                }
                Effect::RetryPreflight => {
                    let demo = mock_enabled();
                    if demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() {
                        let chk = check_preflight(ExpectedHardware::WardriveGnss, demo);
                        self.model.set_preflight(chk);
                    } else {
                        self.model.toast = "Checking GPS..".into();
                        thread::spawn(move || {
                            let chk = check_preflight(ExpectedHardware::WardriveGnss, false);
                            post(move |i| {
                                i.model.set_preflight(chk);
                            });
                        });
                    }
                }
                Effect::EnterDemo => {
                    self.model.demo = true;
                    self.model.no_gps = false;
                    self.apply_mock_tick();
                }
                Effect::ContinueNoGps => {
                    self.model.no_gps = true;
                    self.model.toast = "Wi-Fi + BLE (no GPS)".into();
                    self.model
                        .push_log("continuing survey without GPS hardware");
                }
                Effect::StartSurvey => self.start_survey(),
                Effect::StopSurvey => self.stop_survey(),
                Effect::SaveCsv => self.save_csv(),
                Effect::SaveGpx => self.save_gpx(),
                Effect::PushHub(target) => match self.hub.push(target) {
                    Ok(_) => self.model.push_log("pushed target to cz-hub"),
                    Err(e) => {
                        self.model.toast = "Hub err".into();
                        self.model.push_log(format!("hub err: {e}"));
                    }
                },
                Effect::LaunchZmx => self.launch_zmx(),
            }
        }
    }

    fn start_survey(&mut self) {
        self.stop_survey();
        self.model.running = true;
        self.model.uart_live = std::path::Path::new(cz_cap::pins::UART_DEV).exists();
        self.model.loot = loot::resolve(APP).ok();

        if self.model.demo {
            self.apply_mock_tick();
            self.scan_timer
                .start(slint::TimerMode::Repeated, Duration::from_secs(5), || {
                    with(|i| {
                        if i.model.running && i.model.demo {
                            i.apply_mock_tick();
                            i.render();
                        }
                    });
                });
            return;
        }

        if !self.model.no_gps {
            if self.model.uart_live && !cz_cap::spidev_nfc_present() {
                if let Ok(mut g) = CAP_SESSION.lock() {
                    if g.is_none() {
                        match CapSession::acquire_for(APP, "lora1262-gnss") {
                            Ok(mut s) => {
                                if let Err(e) = s.enable_ext_5v(true) {
                                    self.model.push_log(format!("ext_5v err: {e}"));
                                }
                                *g = Some(s);
                            }
                            Err(e) => {
                                self.model.toast = "Cap lock busy".into();
                                self.model.push_log(format!("cap lock: {e}"));
                            }
                        }
                    }
                }
            }

            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                let mut fix = GnssFix::default();
                let mut logged_down = false;
                while !flag.load(Ordering::Relaxed) {
                    let Ok(mut stream) = TcpStream::connect_timeout(
                        &"127.0.0.1:2947".parse().unwrap(),
                        Duration::from_millis(600),
                    ) else {
                        if !logged_down {
                            logged_down = true;
                            post(|i| i.model.push_log("gpsd 127.0.0.1:2947 unreachable"));
                        }
                        for _ in 0..10 {
                            if flag.load(Ordering::Relaxed) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    };
                    logged_down = false;
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                    let _ = stream.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n");
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    while !flag.load(Ordering::Relaxed) {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                if let Some(ev) = parse_gpsd_line(&line, &mut fix) {
                                    let snap = fix.clone();
                                    let log_line =
                                        matches!(ev, cz_cap::gpsd::GpsdEvent::Tpv).then(|| {
                                            format!(
                                                "TPV {} sats={}",
                                                snap.mode.label(),
                                                snap.sats_used
                                            )
                                        });
                                    post(move |i| {
                                        let is_tpv = matches!(ev, cz_cap::gpsd::GpsdEvent::Tpv);
                                        if is_tpv {
                                            i.model.record_fix(&snap);
                                        }
                                        i.model.fix = snap;
                                        if let Some(l) = log_line {
                                            i.model.push_log(l);
                                        }
                                    });
                                }
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut => {}
                            Err(_) => break,
                        }
                    }
                    for _ in 0..10 {
                        if flag.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            });
            if let Ok(mut g) = GPS_WORKER.lock() {
                *g = Some((stop, handle));
            }
        }

        match self.model.mode {
            CaptureMode::Passive => {
                self.trigger_passive_scans();
                self.scan_timer
                    .start(slint::TimerMode::Repeated, Duration::from_secs(6), || {
                        with(|i| {
                            if i.model.running && i.model.mode == CaptureMode::Passive {
                                i.trigger_passive_scans();
                            }
                        });
                    });
            }
            CaptureMode::ExtMonitor => {
                self.start_ext_monitor();
            }
        }
    }

    fn apply_mock_tick(&mut self) {
        let gps_text = cz_runner::fixture::read_fixture("wardrive/gpsd.jsonl")
            .unwrap_or_else(|_| MOCK_GPSD.to_string());
        for line in gps_text.lines() {
            parse_gpsd_line(line, &mut self.model.fix);
        }
        let fix_snap = self.model.fix.clone();
        self.model.record_fix(&fix_snap);
        match self.model.mode {
            CaptureMode::Passive => {
                let iw_text = cz_runner::fixture::read_fixture("wardrive/iw_scan.txt")
                    .unwrap_or_else(|_| MOCK_IW.to_string());
                let bt_text = cz_runner::fixture::read_fixture("wardrive/bt_devices.txt")
                    .unwrap_or_else(|_| MOCK_BT.to_string());
                let aps = parse::parse_iw_scan(&iw_text);
                let devs = parse::parse_bt_devices(&bt_text);
                self.model
                    .push_log(format!("demo scan: {} APs, {} BLE", aps.len(), devs.len()));
                let hits = self.model.record_sightings(aps) + self.model.record_sightings(devs);
                if hits > 0 {
                    self.model.toast = format!("Watchlist hit x{hits}");
                    self.model.push_log(format!("WATCHLIST HIT x{hits}"));
                }
            }
            CaptureMode::ExtMonitor => {
                let tsv =
                    cz_runner::fixture::read_fixture("wardrive/hcxnmealog.tsv").unwrap_or_default();
                let rows: Vec<_> = tsv
                    .lines()
                    .filter_map(parse::parse_hcxnmealog_tsv)
                    .collect();
                self.model
                    .push_log(format!("demo hcxnmealog: {} rows", rows.len()));
                let hits = self.model.record_sightings(rows);
                if hits > 0 {
                    self.model.toast = format!("Watchlist hit x{hits}");
                }
            }
        }
    }

    fn trigger_passive_scans(&mut self) {
        if self.scan_job.is_none() {
            let iw_args: &[&str] = if cz_kit::system::stealth_active() {
                &["-n", "/usr/sbin/iw", "dev", "wlan0", "scan", "passive"]
            } else {
                &["-n", "/usr/sbin/iw", "dev", "wlan0", "scan"]
            };
            let spec = Spec::new("sudo")
                .args(iw_args.iter().copied())
                .fixture("wardrive/iw_scan.txt");
            self.scan_job = Some(cz_runner::collect(spec, |c| {
                let aps = parse::parse_iw_scan(&c.stdout);
                let n = aps.len();
                let err = (!c.ok() && n == 0).then(|| "iw scan failed".to_string());
                post(move |i| {
                    i.scan_job = None;
                    if let Some(e) = err {
                        i.model.push_log(e);
                    } else {
                        let hits = i.model.record_sightings(aps);
                        i.model.push_log(format!("iw wlan0: {n} APs"));
                        if hits > 0 {
                            i.model.toast = format!("Watchlist hit x{hits}");
                        }
                    }
                });
            }));
        }
        if self.bt_job.is_none() {
            let spec = Spec::new("bluetoothctl")
                .args(["devices"])
                .fixture("wardrive/bt_devices.txt");
            self.bt_job = Some(cz_runner::collect(spec, |c| {
                let devs = parse::parse_bt_devices(&c.stdout);
                let n = devs.len();
                post(move |i| {
                    i.bt_job = None;
                    if n > 0 {
                        let hits = i.model.record_sightings(devs);
                        i.model.push_log(format!("bt hci0: {n} devs"));
                        if hits > 0 {
                            i.model.toast = format!("Watchlist hit x{hits}");
                        }
                    }
                });
            }));
        }
    }

    fn start_ext_monitor(&mut self) {
        let Some(iface) = self.model.ext_iface().map(String::from) else {
            self.model.toast = "No USB Wi-Fi".into();
            self.model.mode = CaptureMode::Passive;
            return;
        };
        let Ok(loot_dir) = loot::resolve(APP) else {
            self.model.toast = "Storage error".into();
            return;
        };
        self.model.loot = Some(loot_dir.clone());
        let stamp = cz_kit::system::stamp_now();
        let tsv_path = loot_dir.path.join(format!("ext_{stamp}.tsv"));
        let pcap_path = loot_dir.path.join(format!("hs_{stamp}.pcapng"));
        self.ext_tsv_path = Some(tsv_path.clone());
        self.ext_tsv_offset = 0;

        if let Ok(mut g) = ACTIVE_MON.lock() {
            *g = Some(iface.clone());
        }
        let spec = Spec::new("sudo")
            .no_scope()
            .args(["-n", "/usr/bin/cz-wardrive-mon", "start", &iface, &stamp])
            .fixture("wardrive/hcxnmealog.tsv");
        self.model.push_log(format!(
            "cz-wardrive-mon start {iface} -> {}",
            pcap_path.display()
        ));
        let iface_log = iface.clone();
        self.ext_job = Some(cz_runner::collect(spec, move |c| {
            let ok = c.ok();
            let err = c.stderr.trim().to_string();
            post(move |i| {
                i.ext_job = None;
                if ok {
                    i.model
                        .push_log(format!("USB monitor active on {iface_log}"));
                } else {
                    if let Ok(mut g) = ACTIVE_MON.lock() {
                        *g = None;
                    }
                    i.model.toast = "USB mon failed".into();
                    i.model.push_log(if err.is_empty() {
                        "cz-wardrive-mon start failed".into()
                    } else {
                        err
                    });
                }
            });
        }));

        self.scan_timer
            .start(slint::TimerMode::Repeated, Duration::from_secs(2), || {
                with(|i| {
                    i.tail_ext_tsv();
                    i.render();
                });
            });
    }

    fn tail_ext_tsv(&mut self) {
        let Some(path) = self.ext_tsv_path.clone() else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() <= self.ext_tsv_offset {
            return;
        }
        let parsed: Vec<_> = lines[self.ext_tsv_offset..]
            .iter()
            .filter_map(|l| parse::parse_hcxnmealog_tsv(l))
            .collect();
        self.ext_tsv_offset = lines.len();
        if !parsed.is_empty() {
            let n = parsed.len();
            let hits = self.model.record_sightings(parsed);
            self.model.push_log(format!("ext +{n} rows"));
            if hits > 0 {
                self.model.toast = format!("Watchlist hit x{hits}");
            }
        }
    }

    fn stop_survey(&mut self) {
        self.scan_timer.stop();
        self.scan_job = None;
        self.bt_job = None;
        self.ext_job = None;
        let had_mon = ACTIVE_MON.lock().ok().is_some_and(|g| g.is_some());
        if had_mon {
            thread::spawn(|| {
                stop_active_mon();
            });
        }
        stop_gps_worker();
        release_cap_session();
    }

    fn save_csv(&mut self) {
        let entries = self.model.all_entries();
        match loot::resolve(APP) {
            Ok(dir) => {
                self.model.loot = Some(dir.clone());
                let stamp = cz_kit::system::stamp_now();
                match wigle::write_wigle_csv(&dir.path, &stamp, &entries) {
                    Ok(path) => {
                        if dir.mode == StorageMode::TmpfsFallback {
                            self.model.toast = format!("Saved temp RAM ({})", entries.len());
                            self.model.push_log(
                                "Vault locked: saved in temporary RAM (clears on power-off)",
                            );
                        } else {
                            self.model.toast = format!("Saved CSV ({})", entries.len());
                        }
                        self.model.push_log(format!("wrote {}", path.display()));
                    }
                    Err(e) => {
                        self.model.toast = cz_kit::fit(&format!("Save: {e}"), 24);
                        self.model.push_log(format!("save err: {e}"));
                    }
                }
            }
            Err(e) => {
                self.model.toast = cz_kit::fit(&format!("Loot: {e}"), 24);
            }
        }
    }

    fn save_gpx(&mut self) {
        let points = self.model.track_points();
        if points.is_empty() {
            self.model.toast = "No GPS fixes".into();
            self.model.push_log("gpx export skipped: no valid GNSS fixes");
            return;
        }
        let stamp = cz_kit::system::stamp_now();
        let track_name = format!("cz-wardrive {stamp}");
        match gpx::export_gpx_track(&stamp, &track_name, &points) {
            Ok(path) => {
                self.model.toast = format!("Saved GPX ({})", points.len());
                self.model.push_log(format!("wrote {}", path.display()));
            }
            Err(e) => {
                self.model.toast = cz_kit::system::save_error("GPX", &e.to_string(), 24);
                self.model.push_log(format!("gpx err: {e}"));
            }
        }
    }

    fn launch_zmx(&mut self) {
        if self.model.demo {
            self.model.toast = "zmx demo ok".into();
            self.model.push_log("zmx session cz-wardrive (demo)");
            return;
        }
        let zmx = "/usr/bin/zmx";
        if !std::path::Path::new(zmx).exists() {
            self.model.toast = "zmx missing".into();
            return;
        }
        let cmd = format!(
            "gpspipe -w 2>&1 | tee -a /run/user/{}/cz-wardrive-gps.jsonl",
            // SAFETY: `getuid` has no preconditions.
            unsafe { libc::getuid() }
        );
        let ok = Command::new(zmx)
            .args(["attach", "cz-wardrive", "sh", "-c", &cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        self.model.toast = if ok {
            "zmx launched".into()
        } else {
            "zmx failed".into()
        };
        self.model.push_log(format!("zmx handoff ok={ok}"));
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
        let sync_preflight =
            demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() || cz_runner::fixture_mode();
        let preflight = if sync_preflight {
            check_preflight(ExpectedHardware::WardriveGnss, demo)
        } else {
            cz_cap::PreflightCheck::checking(ExpectedHardware::WardriveGnss)
        };
        let ext_ifaces = parse::detect_external_wifi_ifaces();
        if !demo && !cz_runner::fixture_mode() && !ext_ifaces.is_empty() {
            let to_sweep = ext_ifaces.clone();
            thread::spawn(move || {
                for iface in to_sweep {
                    let _ = Command::new("sudo")
                        .args(["-n", "/usr/bin/cz-wardrive-mon", "stop", &iface])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            });
        }
        let loot = loot::resolve(APP).ok();
        let watchlist = wigle::load_watchlist(None);
        let mut model = Model::new(demo, preflight, ext_ifaces, loot, watchlist);
        model.uart_live = std::path::Path::new(cz_cap::pins::UART_DEV).exists();
        if demo && model.preflight.ready {
            let gps_text = cz_runner::fixture::read_fixture("wardrive/gpsd.jsonl")
                .unwrap_or_else(|_| MOCK_GPSD.to_string());
            for line in gps_text.lines() {
                parse_gpsd_line(line, &mut model.fix);
            }
        }

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                scan_job: None,
                bt_job: None,
                ext_job: None,
                scan_timer: slint::Timer::default(),
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                ext_tsv_path: None,
                ext_tsv_offset: 0,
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
                    let eff = i.model.on_key(key);
                    i.run_effects(eff);
                    i.render();
                    true
                })
                .unwrap_or(false)
            });

        with(|i| {
            if !sync_preflight {
                i.run_effects(vec![Effect::RetryPreflight]);
            }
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
        with(Inner::stop_survey);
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
        stop_gps_worker();
        stop_active_mon();
        release_cap_session();
        cz_runner::shutdown();
        cz_cap::emergency_teardown();
    });
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
