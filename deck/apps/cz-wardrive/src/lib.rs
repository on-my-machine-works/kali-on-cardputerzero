use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use cz_cap::gpsd::{parse_gpsd_line, GpsdEvent};
use cz_cap::{
    app_hidden, check_preflight, finish_links, hardware_key, lock_status, loot,
    set_app_background_active, stop_gpsd_service, ExpectedHardware, GnssLink, LinkEvent, LockOwner,
    StorageMode,
};
use cz_hub::posture::Posture;
use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Job, Spec};
use serde::Serialize;
use slint::ComponentHandle;

pub mod bt;
pub mod convert;
pub mod gpx;
pub mod parse;
pub mod state;
pub mod wigle;

use bt::Bt;
use state::{CaptureMode, Effect, Gps, Model, APP, TITLE};

pub use cz_kit::window::*;

static ACTIVE_MON: Mutex<Option<String>> = Mutex::new(None);
/// The helper that gives the adapter back after a capture. It takes a while.
static MON_STOP: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);
static LINK: Mutex<Option<GnssLink>> = Mutex::new(None);
/// The client of the `zmx` session that logs the GPS stream.
static GPS_LOG: Mutex<Option<Child>> = Mutex::new(None);

const ZMX: &str = "/usr/bin/zmx";
const GPS_LOG_SESSION: &str = "cz-wardrive";
const AUTOSAVE: Duration = Duration::from_secs(60);
const BT_SCAN_LIMIT: Duration = Duration::from_secs(15);

fn close_link() {
    let link = LINK.lock().ok().and_then(|mut g| g.take());
    drop(link);
}

/// Ends the `zmx` session as well: it outlives its client, and its `gpspipe` would keep `gpsd`
/// and the serial port busy.
fn stop_gps_log_client(mut client: Child) {
    let kill = Command::new(ZMX)
        .args(["kill", GPS_LOG_SESSION])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut kill) = kill {
        let start = Instant::now();
        while matches!(kill.try_wait(), Ok(None)) {
            if start.elapsed() > Duration::from_secs(1) {
                let _ = kill.kill();
                let _ = kill.wait();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
    let _ = client.kill();
    let _ = client.wait();
}

fn start_gps_log() -> bool {
    let cmd = format!(
        "gpspipe -w 2>&1 | tee -a /run/user/{}/cz-wardrive-gps.jsonl",
        // SAFETY: `getuid` has no preconditions.
        unsafe { libc::getuid() }
    );
    let client = Command::new(ZMX)
        .args(["attach", GPS_LOG_SESSION, "sh", "-c", &cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let ok = client.is_ok();
    if let (Ok(c), Ok(mut g)) = (client, GPS_LOG.lock()) {
        *g = Some(c);
    }
    ok
}

fn stop_gps_log() {
    let client = GPS_LOG.lock().ok().and_then(|mut g| g.take());
    if let Some(client) = client {
        stop_gps_log_client(client);
    }
}

fn stop_gps_log_async() {
    let client = GPS_LOG.lock().ok().and_then(|mut g| g.take());
    if let Some(client) = client {
        thread::spawn(move || {
            stop_gps_log_client(client);
            stop_gpsd_service();
        });
    }
}

/// Ends the capture in the background, after an earlier one that is still ending.
fn stop_active_mon() {
    let Some(iface) = ACTIVE_MON.lock().ok().and_then(|mut g| g.take()) else {
        return;
    };
    let Ok(mut stopping) = MON_STOP.lock() else {
        return;
    };
    let before = stopping.take();
    *stopping = Some(thread::spawn(move || {
        if let Some(before) = before {
            let _ = before.join();
        }
        let _ = Command::new("sudo")
            .args(["-n", "/usr/bin/cz-wardrive-mon", "stop", &iface])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        post(|i| i.tail_ext_tsv());
    }));
}

fn mon_stopping() -> bool {
    MON_STOP
        .lock()
        .is_ok_and(|g| g.as_ref().is_some_and(|t| !t.is_finished()))
}

/// For the end of the app: the adapter must not stay in monitor mode.
fn wait_for_mon_stop() {
    let stopping = MON_STOP.lock().ok().and_then(|mut g| g.take());
    if let Some(stopping) = stopping {
        let _ = stopping.join();
    }
}

pub(crate) const MOCK_GPSD: &str = concat!(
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

const MOCK_BT: &str = include_str!("../../../fixtures/wardrive/bt_objects.json");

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
            "Usage:\n  cz-deck --wardrive [--mock]\n  cz-deck --wardrive --status [--json] [--mock]\n  cz-deck --wardrive --scan-once [--json] [--mock]\n  cz-deck --wardrive --convert [<file.pcapng>] [--json]"
        );
        return Some(0);
    }
    let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
    let as_json = args.iter().any(|a| a == "--json");
    if let Some(pos) = args.iter().position(|a| a == "--convert") {
        let explicit = args
            .get(pos + 1)
            .filter(|a| !a.starts_with('-'))
            .map(PathBuf::from);
        let loot_dir = match loot::resolve(APP) {
            Ok(d) => d,
            Err(e) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::json!({ "ok": false, "error": format!("loot: {e}") })
                    );
                } else {
                    eprintln!("cz-wardrive: loot: {e}");
                }
                return Some(1);
            }
        };
        let target_pcap = match explicit {
            Some(p) => p,
            None => match convert::list_pcapng_captures(&loot_dir.path)
                .into_iter()
                .next()
            {
                Some(c) => c.path,
                None => {
                    if as_json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "ok": false,
                                "storage": convert::storage_label(loot_dir.mode),
                                "error": "no .pcapng captures found",
                            })
                        );
                    } else {
                        eprintln!(
                            "cz-wardrive: no .pcapng captures in {}",
                            loot_dir.path.display()
                        );
                    }
                    return Some(1);
                }
            },
        };
        match convert::convert_pcapng_in_dir(&loot_dir, &target_pcap, mock) {
            Ok(rep) => {
                if let Some(p) = &rep.hc22000_path {
                    let targets = convert::hub_targets_for_hashes(
                        p,
                        rep.pmkid_count,
                        rep.eapol_count,
                        &rep.targets,
                    );
                    if !targets.is_empty() {
                        let _ = Hub::open().push_many(targets);
                    }
                }
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&rep).unwrap());
                } else {
                    println!("{}", rep.status);
                }
                return Some(0);
            }
            Err(e) => {
                if as_json {
                    println!("{}", serde_json::json!({ "ok": false, "error": e }));
                } else {
                    eprintln!("cz-wardrive: {e}");
                }
                return Some(1);
            }
        }
    }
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
        let (aps, devs) = if mock {
            (parse::parse_iw_scan(MOCK_IW), bt::parse_objects(MOCK_BT).1)
        } else {
            // A command that you type is a scan that you asked for.
            let passive = cz_kit::system::passive_enabled();
            let iw_args: &[&str] = if passive {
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
            let devs = if passive {
                Vec::new()
            } else {
                let scan = cz_runner::job::collect_blocking(bt::scan_spec(), BT_SCAN_LIMIT);
                bt::release();
                scan.map(|c| bt::parse_objects(&c.stdout).1)
                    .unwrap_or_default()
            };
            (parse::parse_iw_scan(&iw), devs)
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
    posture: Posture,
    hub: Hub,
    scan_job: Option<Job>,
    bt_job: Option<Job>,
    ext_job: Option<Job>,
    scan_timer: slint::Timer,
    toast_timer: slint::Timer,
    shown_toast: String,
    ext_tsv_path: Option<PathBuf>,
    ext_tsv_offset: usize,
    tick: slint::Timer,
    hide_timer: slint::Timer,
    ticks: u32,
    hidden: bool,
    /// Counts the links, so that an event of an earlier link is not taken for a new one.
    link_no: u32,
    /// What the last failed GNSS check depended on.
    gps_key: String,
    record_stamp: String,
    log_starting: bool,
    recorded_at: Instant,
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
        ui.apply_screen(&screen);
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
                    set_app_background_active(false);
                    if self.model.recording {
                        self.model.recording = false;
                        self.save_recording(true);
                    }
                    self.stop_bt();
                    self.stop_survey();
                    self.stop_link();
                    cz_kit::shutdown::quit();
                }
                Effect::RetryPreflight => {
                    self.check_wifi();
                    if self.model.view() == state::View::Survey {
                        self.start_survey();
                        self.start_link();
                    } else {
                        self.model.toast = "No Wi-Fi adapter".into();
                    }
                }
                Effect::EnterDemo => {
                    self.start_link();
                    self.start_survey();
                }
                Effect::RetryGps => {
                    self.model.toast = "Checking GPS..".into();
                    self.start_link();
                }
                Effect::StartSurvey => self.start_survey(),
                Effect::StartRecording => {
                    self.record_stamp = cz_kit::system::stamp_now();
                    self.recorded_at = Instant::now();
                    set_app_background_active(true);
                    self.sync_hidden();
                }
                Effect::StopRecording => {
                    set_app_background_active(false);
                    self.save_recording(true);
                    self.sync_hidden();
                }
                Effect::SyncUtc(epoch) => self.sync_utc(epoch),
                Effect::SaveCsv => self.save_csv(),
                Effect::SaveGpx => self.save_gpx(),
                Effect::PushHub(target) => match self.hub.push(target) {
                    Ok(_) => self.model.push_log("pushed target to cz-hub"),
                    Err(e) => {
                        self.model.toast = "Hub err".into();
                        self.model.push_log(format!("hub err: {e}"));
                    }
                },
                Effect::PushHubMany(targets) => match self.hub.push_many(targets) {
                    Ok(_) => self.model.push_log("pushed converted hashes to cz-hub"),
                    Err(e) => {
                        self.model.toast = "Hub err".into();
                        self.model.push_log(format!("hub err: {e}"));
                    }
                },
                Effect::RefreshCaptures => self.refresh_captures(),
                Effect::ConvertCapture(path) => self.convert_capture(path),
                Effect::LaunchZmx => self.launch_zmx(),
            }
        }
    }

    fn check_wifi(&mut self) {
        let mock_check = std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
        let demo = mock_enabled() && !mock_check;
        let hw = if demo || mock_check {
            ExpectedHardware::WardriveGnss
        } else {
            ExpectedHardware::WifiBle
        };
        self.model.set_preflight(check_preflight(hw, demo));
    }

    fn stop_link(&mut self) {
        self.link_no = self.link_no.wrapping_add(1);
        close_link();
        stop_gps_log_async();
        self.model.clear_fix();
    }

    /// Looks for the receiver in the background. The link streams only while it owns the Cap
    /// lock; without a receiver the survey goes on without positions.
    fn start_link(&mut self) {
        self.stop_link();
        if self.model.demo {
            self.model.gps = Gps::On;
            self.apply_mock_fix();
            return;
        }
        self.model.gps = Gps::Checking;
        let no = self.link_no;
        let link = GnssLink::start(APP, ExpectedHardware::WardriveGnss, move |ev| {
            post(move |i| {
                if i.link_no == no {
                    i.on_link(ev);
                }
            });
        });
        if let Ok(mut g) = LINK.lock() {
            *g = Some(link);
        }
    }

    fn on_link(&mut self, ev: LinkEvent) {
        match ev {
            LinkEvent::Check(check) => {
                self.model.set_gps(&check);
                if !check.ready {
                    self.gps_key = hardware_key();
                }
            }
            LinkEvent::Update { fix, kind, .. } => {
                if kind == GpsdEvent::Tpv {
                    self.model.record_fix(&fix);
                    self.model
                        .push_log(format!("TPV {} sats={}", fix.mode.label(), fix.sats_used));
                }
                self.model.set_fix(fix);
            }
            LinkEvent::Lost => {
                self.model.push_log("GPS stream lost");
                self.model.clear_fix();
            }
            LinkEvent::RailRestored => self.model.push_log("Cap power restored"),
        }
    }

    fn sync_hidden(&mut self) -> bool {
        if self.model.stack.root() == state::View::Preflight {
            return false;
        }
        // A recording goes on in the background; a survey that nobody looks at does not.
        let hidden = app_hidden() && !self.model.recording;
        if hidden != self.hidden {
            self.hidden = hidden;
            if hidden {
                // czctl freezes the app soon, and the link can take longer than that.
                self.stop_bt();
                self.stop_survey();
                self.stop_link();
            } else {
                self.start_survey();
                self.start_link();
                self.render();
            }
        }
        hidden
    }

    fn on_tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        if let Ok(mut g) = GPS_LOG.lock() {
            // The client ended on its own: collect it, and keep the session for `stop_gps_log`.
            if let Some(c) = g.as_mut() {
                let _ = c.try_wait();
            }
        }
        if self.model.stack.root() == state::View::Preflight {
            return;
        }
        if self.model.recording && self.recorded_at.elapsed() >= AUTOSAVE {
            self.recorded_at = Instant::now();
            self.save_recording(false);
        }
        if self.sync_hidden() {
            return;
        }
        let posture = cz_hub::posture::current();
        if posture != self.posture {
            self.posture = posture;
            let capture = self.model.mode;
            if self.model.set_posture(posture) && !self.model.demo {
                if capture != self.model.mode {
                    self.start_survey();
                } else if self.model.listen_only && capture == CaptureMode::Passive {
                    self.stop_scans();
                }
            }
        }
        if self
            .model
            .set_ext_ifaces(parse::detect_external_wifi_ifaces())
        {
            self.start_survey();
        }
        if self.model.gps == Gps::Off
            && self.ticks.is_multiple_of(3)
            && std::env::var_os("CZ_MOCK_PREFLIGHT").is_none()
            && hardware_key() != self.gps_key
        {
            self.start_link();
        }
        self.render();
    }

    fn sync_utc(&mut self, epoch: i64) {
        if self.model.demo {
            self.model.toast = "Demo clock synced".into();
            return;
        }
        self.model.toast = "Syncing..".into();
        thread::spawn(move || {
            let ok = Command::new("sudo")
                .args([
                    "-n",
                    "/usr/bin/cz-timesync",
                    "--apply-utc",
                    &epoch.to_string(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            post(move |i| {
                i.model.toast = if ok { "UTC clock set" } else { "Sync failed" }.into();
                i.model.push_log(format!("UTC sync ok={ok}"));
            });
        });
    }

    /// Writes everything found so far. The last write also exports the track.
    fn save_recording(&mut self, last: bool) {
        let entries = self.model.all_entries();
        if entries.is_empty() && self.model.track_points().is_empty() {
            if last {
                self.model.toast = "Nothing recorded".into();
            }
            return;
        }
        let dir = match loot::resolve(APP) {
            Ok(dir) => dir,
            Err(e) => {
                self.model.toast = cz_kit::fit(&format!("Loot: {e}"), 24);
                return;
            }
        };
        if last {
            self.model.toast = format!("Recording saved ({})", entries.len());
        }
        if !entries.is_empty() {
            match wigle::write_wigle_csv(&dir.path, &self.record_stamp, &entries) {
                Ok(path) => self.model.push_log(format!("wrote {}", path.display())),
                Err(e) => self.model.toast = cz_kit::fit(&format!("Save: {e}"), 24),
            }
        }
        self.model.loot = Some(dir);
        if last {
            let points = self.model.track_points();
            if !points.is_empty() {
                let name = format!("cz-wardrive {}", self.record_stamp);
                let line = match gpx::write_gpx_track(
                    &self.model.loot.as_ref().unwrap().path,
                    &self.record_stamp,
                    &name,
                    &points,
                ) {
                    Ok(path) => format!("wrote {}", path.display()),
                    Err(e) => format!("gpx err: {e}"),
                };
                self.model.push_log(line);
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

    fn apply_mock_fix(&mut self) {
        let gps_text = cz_runner::fixture::read_fixture("wardrive/gpsd.jsonl")
            .unwrap_or_else(|_| MOCK_GPSD.to_string());
        let mut fix = self.model.fix.clone();
        for line in gps_text.lines() {
            parse_gpsd_line(line, &mut fix);
        }
        self.model.record_fix(&fix);
        self.model.set_fix(fix);
    }

    fn apply_mock_tick(&mut self) {
        self.apply_mock_fix();
        match self.model.mode {
            CaptureMode::Passive => {
                let iw_text = cz_runner::fixture::read_fixture("wardrive/iw_scan.txt")
                    .unwrap_or_else(|_| MOCK_IW.to_string());
                let bt_text = cz_runner::fixture::read_fixture(bt::FIXTURE)
                    .unwrap_or_else(|_| MOCK_BT.to_string());
                let aps = parse::parse_iw_scan(&iw_text);
                let (state, devs) = bt::parse_objects(&bt_text);
                self.model.bt = state;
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
            let iw_args: &[&str] = if self.model.listen_only {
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
        // A Bluetooth scan sends requests, and there is no way to only listen.
        if self.model.listen_only {
            self.hold_bt();
        } else if self.bt_job.is_none() {
            self.bt_job = Some(cz_runner::collect(bt::scan_spec(), |c| {
                let (state, devs) = bt::parse_objects(&c.stdout);
                let n = devs.len();
                post(move |i| {
                    i.bt_job = None;
                    if i.model.bt != state {
                        i.model.bt = state;
                        if let Some(why) = state.note() {
                            i.model.push_log(format!("bt hci0: {why}"));
                        }
                    }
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

    fn stop_bt(&mut self) {
        self.bt_job = None;
        bt::release();
    }

    /// End the scans that transmit. The next round only listens.
    fn stop_scans(&mut self) {
        self.scan_job = None;
        self.hold_bt();
    }

    /// Passive and Stealth keep Bluetooth off the air.
    fn hold_bt(&mut self) {
        self.stop_bt();
        self.model.bt = if self.model.passive {
            Bt::Locked
        } else {
            Bt::Waiting
        };
    }

    fn start_ext_monitor(&mut self) {
        if mon_stopping() {
            // The last capture still has the adapter. `stop_survey` ends this timer.
            self.scan_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(50),
                || {
                    with(|i| {
                        i.start_ext_monitor();
                        i.render();
                    });
                },
            );
            return;
        }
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
            let started = serde_json::from_str::<serde_json::Value>(c.stdout.trim()).ok();
            post(move |i| {
                i.ext_job = None;
                if ok {
                    // The helper picks the folder itself, so its answer is the one to follow.
                    if let Some(tsv) = started
                        .as_ref()
                        .and_then(|started| started["tsv"].as_str())
                        .map(PathBuf::from)
                    {
                        if i.ext_tsv_path.as_ref() != Some(&tsv) {
                            i.ext_tsv_offset = 0;
                            i.ext_tsv_path = Some(tsv);
                        }
                    }
                    i.model
                        .push_log(format!("USB monitor active on {iface_log}"));
                } else {
                    if let Ok(mut g) = ACTIVE_MON.lock() {
                        *g = None;
                    }
                    i.model.push_log(if err.is_empty() {
                        "cz-wardrive-mon start failed".into()
                    } else {
                        err
                    });
                    if i.model.mode == CaptureMode::ExtMonitor {
                        i.model.mode = CaptureMode::Passive;
                        i.start_survey();
                    }
                    i.model.toast = "Capture failed: see Raw".into();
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
        stop_active_mon();
        self.model.running = false;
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
            self.model
                .push_log("gpx export skipped: no valid GNSS fixes");
            return;
        }
        let stamp = cz_kit::system::stamp_now();
        let track_name = format!("cz-wardrive {stamp}");
        match gpx::export_gpx_track(&stamp, &track_name, &points) {
            Ok((path, dir)) => {
                let suffix = if dir.mode == StorageMode::TmpfsFallback {
                    " [TMP]"
                } else {
                    ""
                };
                self.model.loot = Some(dir);
                self.model.toast = format!("Saved GPX ({}){suffix}", points.len());
                self.model.push_log(format!("wrote {}", path.display()));
            }
            Err(e) => {
                self.model.toast = cz_kit::system::save_error("GPX", &e.to_string(), 24);
                self.model.push_log(format!("gpx err: {e}"));
            }
        }
    }

    fn refresh_captures(&mut self) {
        match loot::resolve(APP) {
            Ok(dir) => {
                let list = convert::list_pcapng_captures(&dir.path);
                self.model.loot = Some(dir);
                self.model.set_captures(list);
            }
            Err(e) => {
                self.model.toast = cz_kit::fit(&format!("Loot: {e}"), 24);
                self.model.set_captures(Vec::new());
            }
        }
    }

    fn convert_capture(&mut self, pcap_path: PathBuf) {
        let loot_dir = match loot::resolve(APP) {
            Ok(dir) => {
                self.model.loot = Some(dir.clone());
                dir
            }
            Err(e) => {
                let eff = self
                    .model
                    .apply_convert_result(Err(format!("loot: {e}")), Vec::new());
                self.run_effects(eff);
                return;
            }
        };
        let demo = self.model.demo;
        thread::spawn(move || {
            let res = convert::convert_pcapng_in_dir(&loot_dir, &pcap_path, demo);
            let list = convert::list_pcapng_captures(&loot_dir.path);
            post(move |i| {
                if cz_kit::shutdown::exiting() {
                    return;
                }
                let eff = i.model.apply_convert_result(res, list);
                i.run_effects(eff);
            });
        });
    }

    fn launch_zmx(&mut self) {
        if self.model.demo {
            self.model.toast = "zmx demo ok".into();
            self.model.push_log("zmx session cz-wardrive (demo)");
            return;
        }
        if !std::path::Path::new(ZMX).exists() {
            self.model.toast = "zmx missing".into();
            return;
        }
        if self.log_starting {
            return;
        }
        self.log_starting = true;
        self.model.toast = "Starting zmx..".into();
        let last = GPS_LOG.lock().ok().and_then(|mut g| g.take());
        let no = self.link_no;
        thread::spawn(move || {
            if let Some(last) = last {
                stop_gps_log_client(last);
            }
            let ok = !cz_kit::shutdown::exiting() && start_gps_log();
            post(move |i| {
                i.log_starting = false;
                if i.link_no != no {
                    // The link it belongs to closed in the meantime.
                    stop_gps_log_async();
                    return;
                }
                i.model.toast = if ok { "zmx launched" } else { "zmx failed" }.into();
                i.model.push_log(format!("zmx handoff ok={ok}"));
            });
        });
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

        let mock_check = std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
        let demo = mock_enabled() && !mock_check;
        // Only the Wi-Fi adapter has to be there. It is a look into /sys; the GNSS check runs
        // behind the first screen.
        let hw = if demo || mock_check {
            ExpectedHardware::WardriveGnss
        } else {
            ExpectedHardware::WifiBle
        };
        let preflight = check_preflight(hw, demo);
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
        let posture = cz_hub::posture::current();
        model.set_posture(posture);

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                posture,
                hub: Hub::open(),
                scan_job: None,
                bt_job: None,
                ext_job: None,
                scan_timer: slint::Timer::default(),
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                ext_tsv_path: None,
                ext_tsv_offset: 0,
                tick: slint::Timer::default(),
                hide_timer: slint::Timer::default(),
                ticks: 0,
                hidden: app_hidden(),
                link_no: 0,
                gps_key: String::new(),
                record_stamp: String::new(),
                log_starting: false,
                recorded_at: Instant::now(),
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
            i.hide_timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(20),
                || {
                    with(|i| {
                        i.sync_hidden();
                    });
                },
            );
            i.tick
                .start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
                    with(Inner::on_tick);
                });
            i.render();
            if i.model.view() == state::View::Survey {
                // The scan starts other programs, so the first screen comes before it.
                slint::Timer::single_shot(Duration::from_millis(30), || {
                    with(|i| {
                        if !i.sync_hidden() {
                            i.start_survey();
                            i.start_link();
                            i.render();
                        }
                    });
                });
            }
        });
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        set_app_background_active(false);
        with(|i| {
            i.stop_link();
            i.stop_survey();
            i.stop_bt();
        });
        finish_links();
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
        set_app_background_active(false);
        close_link();
        stop_active_mon();
        stop_gps_log();
        wait_for_mon_stop();
        finish_links();
        cz_runner::shutdown();
        bt::release();
        cz_cap::emergency_teardown();
    });
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
