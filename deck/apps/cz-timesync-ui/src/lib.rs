pub mod state;

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cz_cap::gpsd::{parse_gpsd_line, ConstellationStat, ConstellationSummary, FixMode, GnssFix};
use cz_cap::{check_preflight, CapSession, ExpectedHardware};
use cz_kit::keys::{self, KeyCtx};
use slint::ComponentHandle;

use state::{Effect, Model, View, TITLE};

slint::include_modules!();

pub fn mock_enabled() -> bool {
    if std::env::var("CZ_MOCK_HW").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) {
        return true;
    }
    cz_runner::fixture_mode()
}

pub fn mock_fix() -> GnssFix {
    GnssFix {
        mode: FixMode::Fix3D,
        lat: Some(37.7749),
        lon: Some(-122.4194),
        alt_m: Some(18.0),
        speed_mps: Some(0.0),
        utc_time: Some("2026-12-21T10:15:00.000Z".into()),
        epoch_secs: Some(1_797_848_100),
        epoch_ms: Some(1_797_848_100_000),
        hdop: Some(0.95),
        sats_used: 9,
        sats_visible: 14,
        constellations: ConstellationSummary {
            gps: ConstellationStat {
                used: 4,
                visible: 6,
                avg_snr: 38,
            },
            beidou: ConstellationStat {
                used: 3,
                visible: 4,
                avg_snr: 34,
            },
            galileo: ConstellationStat {
                used: 1,
                visible: 2,
                avg_snr: 29,
            },
            glonass: ConstellationStat {
                used: 1,
                visible: 2,
                avg_snr: 25,
            },
        },
    }
}

static SESSION: Mutex<Option<CapSession>> = Mutex::new(None);
static WORKER: Mutex<Option<(Arc<AtomicBool>, thread::JoinHandle<()>)>> = Mutex::new(None);

fn stop_worker_blocking() {
    let active = WORKER.lock().ok().and_then(|mut g| g.take());
    if let Some((flag, handle)) = active {
        flag.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}

fn release_session() {
    if let Ok(mut g) = SESSION.lock() {
        if let Some(mut s) = g.take() {
            s.restore();
        }
    }
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    clock_timer: slint::Timer,
    toast_timer: slint::Timer,
    shown_toast: String,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl Inner {
    fn render(&mut self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let screen = self.model.render();
        cz_kit::apply_screen!(&ui, &screen);
        let show_clock = self.model.view() == View::Clock;
        ui.set_show_clock(show_clock);
        if show_clock {
            let cv = self.model.clock_view();
            ui.set_fix_headline(cv.fix_headline.into());
            ui.set_fix_tone(cv.fix_tone);
            ui.set_gps_clock(cv.gps_clock.into());
            ui.set_sys_clock(cv.sys_clock.into());
            ui.set_drift_text(cv.drift_text.into());
            ui.set_drift_tone(cv.drift_tone);
            ui.set_context_note(cv.context_note.into());
            ui.set_action_hint(cv.action_hint.into());
        }
        if !screen.toast.is_empty() && screen.toast != self.shown_toast {
            self.toast_timer
                .start(slint::TimerMode::SingleShot, Duration::from_secs(2), || {
                    with(|i| {
                        i.model.toast.clear();
                        i.render();
                    });
                });
        }
        self.shown_toast = screen.toast;
    }

    fn stop_worker(&mut self) {
        self.clock_timer.stop();
        stop_worker_blocking();
        release_session();
    }

    fn start_poll(&mut self) {
        stop_worker_blocking();
        release_session();
        if self.model.demo {
            let mut fix = mock_fix();
            fix.epoch_ms = Some(1_797_848_100_000);
            fix.epoch_secs = Some(1_797_848_100);
            self.model.sys_epoch_ms = 1_797_848_096_200;
            self.model.apply_fix(
                fix,
                Some(r#"{"class":"TPV","mode":3,"time":"2026-12-21T10:15:00Z"}"#.into()),
            );
            return;
        }
        self.clock_timer
            .start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
                with(|i| {
                    if !i.model.demo {
                        i.model.sys_epoch_ms = cz_cap::gpsd::system_epoch_ms();
                        i.render();
                    }
                });
            });
        if let Ok(mut g) = SESSION.lock() {
            if g.is_none() {
                match CapSession::acquire_for("cz-timesync-ui", "lora1262-gnss") {
                    Ok(mut s) => {
                        let _ = s.enable_ext_5v(true);
                        *g = Some(s);
                    }
                    Err(e) => {
                        self.model.toast = "Cap lock busy".into();
                        self.model.last_sync_msg = e.to_string();
                    }
                }
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let addr: SocketAddr = "127.0.0.1:2947".parse().unwrap();
            let mut fix = GnssFix::default();
            while !flag.load(Ordering::Relaxed) {
                let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
                else {
                    for _ in 0..10 {
                        if flag.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                let mut writer = match stream.try_clone() {
                    Ok(w) => w,
                    Err(_) => continue,
                };
                let _ = writer.write_all(b"?WATCH={\"enable\":true,\"json\":true};\n");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while !flag.load(Ordering::Relaxed) {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if parse_gpsd_line(&line, &mut fix).is_some() {
                                let snap = fix.clone();
                                let sample = line.trim().chars().take(72).collect::<String>();
                                let _ = slint::invoke_from_event_loop(move || {
                                    with(|i| {
                                        i.model.apply_fix(snap, Some(sample));
                                        i.render();
                                    });
                                });
                            }
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                || e.kind() == std::io::ErrorKind::TimedOut => {}
                        Err(_) => break,
                    }
                }
                for _ in 0..5 {
                    if flag.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        if let Ok(mut g) = WORKER.lock() {
            *g = Some((stop, handle));
        }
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
                        let chk = check_preflight(ExpectedHardware::GnssUart, demo);
                        self.model.set_preflight(chk);
                        if self.model.preflight.ready {
                            self.start_poll();
                        }
                    } else {
                        self.model.toast = "Checking GPS..".into();
                        thread::spawn(move || {
                            let chk = check_preflight(ExpectedHardware::GnssUart, false);
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    i.model.set_preflight(chk);
                                    if i.model.preflight.ready {
                                        i.start_poll();
                                    }
                                    i.render();
                                });
                            });
                        });
                    }
                }
                Effect::EnterDemo => {
                    self.model.demo = true;
                    self.start_poll();
                }
                Effect::StartPoll => self.start_poll(),
                Effect::SyncClock(epoch) => {
                    self.model.toast = "Syncing UTC..".into();
                    thread::spawn(move || {
                        let out = Command::new("sudo")
                            .args([
                                "-n",
                                "/usr/bin/cz-timesync",
                                "--apply-utc",
                                &epoch.to_string(),
                            ])
                            .output();
                        let _ = slint::invoke_from_event_loop(move || {
                            with(|i| {
                                match out {
                                    Ok(o) if o.status.success() => {
                                        i.model.synced_ok = true;
                                        i.model.sys_epoch_ms = cz_cap::gpsd::system_epoch_ms();
                                        i.model.last_sync_msg =
                                            "System clock synced from GPS".into();
                                        i.model.toast = "Clock synced!".into();
                                    }
                                    Ok(o) => {
                                        i.model.toast = "Sync failed".into();
                                        i.model.last_sync_msg =
                                            String::from_utf8_lossy(&o.stderr).trim().into();
                                    }
                                    Err(e) => {
                                        i.model.toast = "Sync error".into();
                                        i.model.last_sync_msg = e.to_string();
                                    }
                                }
                                i.render();
                            });
                        });
                    });
                }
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
        let stealth = cz_kit::system::stealth_active();
        let sync_preflight = demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
        let preflight = if sync_preflight {
            check_preflight(ExpectedHardware::GnssUart, demo)
        } else {
            cz_cap::PreflightCheck::checking(ExpectedHardware::GnssUart)
        };
        let ready = preflight.ready;
        let model = Model::new(demo, stealth, preflight);

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                clock_timer: slint::Timer::default(),
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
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
            if ready {
                i.start_poll();
            } else if !sync_preflight {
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
        with(Inner::stop_worker);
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
        stop_worker_blocking();
        release_session();
        cz_cap::emergency_teardown();
    });
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
