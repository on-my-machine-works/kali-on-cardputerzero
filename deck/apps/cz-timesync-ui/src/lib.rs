pub mod state;

use std::cell::RefCell;
use std::process::Command;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use cz_cap::gpsd::{ConstellationStat, ConstellationSummary, FixMode, GnssFix};
use cz_cap::{app_hidden, check_preflight, finish_links, ExpectedHardware, GnssLink, LinkEvent};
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

/// Out of the UI thread's reach, because the exit hook may run on another thread.
static LINK: Mutex<Option<GnssLink>> = Mutex::new(None);

fn close_link() {
    let link = LINK.lock().ok().and_then(|mut g| g.take());
    drop(link);
}

fn link_running() -> bool {
    LINK.lock()
        .is_ok_and(|g| g.as_ref().is_some_and(GnssLink::running))
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    tick: slint::Timer,
    hide_timer: slint::Timer,
    toast_timer: slint::Timer,
    shown_toast: String,
    hidden: bool,
    /// Counts the links, so that an event of an earlier link is not taken for a new one.
    link_no: u32,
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
            ui.set_position(cv.position.into());
            ui.set_altitude(cv.altitude.into());
            ui.set_sats(cv.sats.into());
            ui.set_hdop(cv.hdop.into());
            ui.set_note(cv.note.into());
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

    fn stop_link(&mut self) {
        self.link_no = self.link_no.wrapping_add(1);
        close_link();
        self.model.clear_fix();
    }

    /// Checks the receiver and streams from it. The link runs only while it owns the Cap lock.
    fn start_link(&mut self) {
        self.stop_link();
        if self.model.demo {
            self.model.sys_epoch_ms = 1_797_848_096_200;
            self.model.apply_fix(
                mock_fix(),
                Some(r#"{"class":"TPV","mode":3,"time":"2026-12-21T10:15:00Z"}"#.into()),
            );
            return;
        }
        let no = self.link_no;
        let link = GnssLink::start("cz-timesync-ui", ExpectedHardware::GnssUart, move |ev| {
            let _ = slint::invoke_from_event_loop(move || {
                with(|i| {
                    if i.link_no == no {
                        i.on_link(ev);
                        i.render();
                    }
                });
            });
        });
        if let Ok(mut g) = LINK.lock() {
            *g = Some(link);
        }
    }

    fn on_link(&mut self, ev: LinkEvent) {
        match ev {
            LinkEvent::Check(check) => self.model.set_preflight(check),
            LinkEvent::Update { fix, line, .. } => {
                let sample = line.chars().take(state::SAMPLE_CHARS).collect();
                self.model.apply_fix(fix, Some(sample));
            }
            LinkEvent::Lost => self.model.clear_fix(),
            LinkEvent::RailRestored => self.model.toast = "Cap power restored".into(),
        }
    }

    fn check_again(&mut self) {
        if mock_enabled() || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() {
            let chk = check_preflight(ExpectedHardware::GnssUart, mock_enabled());
            self.model.set_preflight(chk);
        } else {
            self.model.toast = "Checking GPS..".into();
            // The check that runs now answers this press too.
            if !link_running() {
                self.start_link();
            }
        }
    }

    fn sync_hidden(&mut self) -> bool {
        let hidden = app_hidden();
        if hidden != self.hidden {
            self.hidden = hidden;
            if self.model.demo {
                // Nothing to give back.
            } else if hidden {
                self.stop_link();
            } else {
                self.start_link();
                self.render();
            }
        }
        hidden
    }

    fn on_tick(&mut self) {
        if self.sync_hidden() {
            return;
        }
        self.model.stealth = cz_kit::system::stealth_enabled();
        if !self.model.demo {
            self.model.sys_epoch_ms = cz_cap::gpsd::system_epoch_ms();
        }
        self.render();
    }

    fn run_effects(&mut self, effects: Vec<Effect>) {
        for eff in effects {
            match eff {
                Effect::Quit => {
                    self.stop_link();
                    cz_kit::shutdown::quit();
                }
                Effect::RetryPreflight => self.check_again(),
                Effect::EnterDemo => {
                    self.model.demo = true;
                    self.start_link();
                }
                Effect::StartPoll if self.model.demo && !mock_enabled() => {
                    self.model.leave_demo();
                    self.check_again();
                }
                Effect::StartPoll => self.start_link(),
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
                                i.model.syncing = false;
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
        let stealth = cz_kit::system::stealth_enabled();
        let sync_preflight = demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
        let preflight = if sync_preflight {
            check_preflight(ExpectedHardware::GnssUart, demo)
        } else {
            cz_cap::PreflightCheck::checking(ExpectedHardware::GnssUart)
        };
        let ready = preflight.ready;
        let model = Model::new(demo, stealth, preflight);

        let initial_hidden = app_hidden();
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                tick: slint::Timer::default(),
                hide_timer: slint::Timer::default(),
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                hidden: initial_hidden,
                link_no: 0,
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
                    i.model.stealth = cz_kit::system::stealth_enabled();
                    let eff = i.model.on_key(key);
                    i.run_effects(eff);
                    i.render();
                    true
                })
                .unwrap_or(false)
            });

        with(|i| {
            if (ready || !sync_preflight) && !i.hidden {
                i.start_link();
            }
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
        });
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        with(Inner::stop_link);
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
        close_link();
        finish_links();
        cz_cap::emergency_teardown();
    });
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
