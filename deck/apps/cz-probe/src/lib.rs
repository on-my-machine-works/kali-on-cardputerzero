//! cz-probe: I2C address matrix and RX-only auto-baud UART monitor.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cz_cap::Worker;
use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Job, Spec};
use slint::ComponentHandle;

pub mod arb;
pub mod i2c;
pub mod ioe;
pub mod rails;
pub mod save;
pub mod state;
pub mod uart;

use rails::{Poll, RailWorker};
use state::{Effect, Model, Msg};
pub use state::{APP, TITLE};
use uart::UartSession;

pub use cz_kit::window::*;

/// `cz-deck --probe [args...]`
pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("Usage: cz-deck --probe");
        return Some(0);
    }
    None
}

static SCAN: Worker = Worker::new();
static ACTIVE_UART_CLOSE: Mutex<Option<UartSession>> = Mutex::new(None);

fn take_and_close_active_uart() {
    if let Ok(mut guard) = ACTIVE_UART_CLOSE.lock() {
        if let Some(mut sess) = guard.take() {
            sess.close_now();
        }
    }
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    i2c_job: Option<Job>,
    rails: RailWorker,
    rail_poll: Poll,
    /// Counts the UART sessions, as the last events of a closed one still arrive.
    uart_run: u64,
    toast_timer: slint::Timer,
    shown_toast: String,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post(msg: Msg) {
    let _ = slint::invoke_from_event_loop(move || deliver(msg));
}

fn post_uart(run: u64, ev: uart::UartEvent) {
    let _ = slint::invoke_from_event_loop(move || {
        if with(|i| i.uart_run == run).unwrap_or(false) {
            deliver(Msg::Uart(ev));
        }
    });
}

fn deliver(msg: Msg) {
    with(|i| {
        if let Msg::Rails { fault, .. } = &msg {
            i.rail_poll.answered(fault.is_some(), Instant::now());
        }
        let mut out = Vec::new();
        i.model.apply(msg, &mut out);
        i.run(out);
        i.render();
    });
}

impl Inner {
    fn stop_i2c(&mut self) {
        let _ = self.i2c_job.take();
        SCAN.stop();
    }

    fn stop_uart(&mut self) {
        self.uart_run += 1;
        take_and_close_active_uart();
    }

    fn release_all_hardware(&mut self) {
        self.stop_i2c();
        self.stop_uart();
    }

    fn render(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.i2c_job.as_ref().is_some_and(|j| !j.is_running()) {
            let _ = self.i2c_job.take();
        }
        let screen = self.model.render();
        ui.apply_screen(&screen);
        let label = match self.model.view {
            state::View::I2c | state::View::I2cDetail => {
                format!("[i2c-{}]", self.model.current_bus_num())
            }
            state::View::Uart | state::View::UartDetail => self
                .model
                .current_uart()
                .map(|p| format!("[{}]", cz_kit::fit(&p.name, 12)))
                .unwrap_or_else(|| "[uart --]".into()),
            state::View::Rails => String::new(),
            state::View::Chip => "[i2c-1]".into(),
        };
        ui.global::<DeckChrome>().set_iface_label(label.into());
        if !screen.toast.is_empty() && screen.toast != self.shown_toast {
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
        self.shown_toast = screen.toast;
    }

    fn read_rails(&mut self) {
        // An I2C scan of this app holds the lock too, but never while the rails show, and its own
        // switch does not count.
        let shown = self.model.view == state::View::Rails && self.model.rail_busy.is_none();
        self.model.rail_holder = shown.then(arb::cap_lock_holder).flatten();
        self.rails.read(self.model.view == state::View::Chip);
    }

    /// `i2cdetect` and its recorded output, for the tests.
    fn replay_i2c_scan(&mut self, bus: u32) {
        let spec = Spec::new("i2cdetect")
            .args(["-y", &bus.to_string()])
            .fixture(format!("probe/i2cdetect_{bus}.txt"));
        self.i2c_job = Some(cz_runner::collect(spec, move |c| {
            let result = i2c::parse_i2cdetect(bus, &c.stdout);
            post(Msg::I2cFinished { bus, result });
        }));
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::ReadRails => self.read_rails(),
                Effect::SetRail { rail, on } => self.rails.set(rail, on),
                Effect::RefreshArb => {
                    let buses = arb::enumerate_i2c_buses();
                    let bus_num = self
                        .model
                        .current_bus()
                        .map(|b| b.bus)
                        .or_else(|| buses.first().map(|b| b.bus))
                        .unwrap_or(1);
                    let i2c_lock = arb::check_i2c_bus_arbitration(bus_num).err();
                    let uart_disc = arb::discover_uart_ports(false);
                    let mut out = Vec::new();
                    self.model.apply(
                        Msg::ArbRefreshed {
                            buses,
                            i2c_lock,
                            uart: uart_disc,
                            passive: cz_kit::system::passive_enabled(),
                            now_unix: cz_hub::time::now_unix(),
                        },
                        &mut out,
                    );
                    if !out.is_empty() {
                        self.run(out);
                    }
                }
                Effect::StartI2cScan { bus } => {
                    self.stop_i2c();
                    if cz_runner::fixture_mode() {
                        self.replay_i2c_scan(bus);
                        continue;
                    }
                    // The lock is free again when the scan before this one has ended.
                    SCAN.start(move |stop| {
                        let _guard = match arb::try_acquire_i2c_guard(bus) {
                            Ok(guard) => guard,
                            Err(reason) => return post(Msg::I2cBlocked { bus, reason }),
                        };
                        let result = i2c::scan(bus, stop);
                        if let Some(result) = result.filter(|_| !stop.load(Ordering::Acquire)) {
                            post(Msg::I2cFinished { bus, result });
                        }
                    });
                }
                Effect::StopI2cScan => {
                    self.stop_i2c();
                }
                Effect::StartUart { dev, fixed_baud } => {
                    self.stop_uart();
                    let run = self.uart_run;
                    match UartSession::start(dev.clone(), fixed_baud, move |ev| post_uart(run, ev))
                    {
                        Ok(session) => {
                            if let Ok(mut guard) = ACTIVE_UART_CLOSE.lock() {
                                *guard = Some(session);
                            }
                        }
                        Err(err) => {
                            let mut out = Vec::new();
                            self.model.apply(
                                Msg::Uart(uart::UartEvent::Error {
                                    dev,
                                    message: format!("start failed: {err}"),
                                }),
                                &mut out,
                            );
                        }
                    }
                }
                Effect::StopUart => {
                    self.stop_uart();
                }
                Effect::LaunchTio { dev, baud } => {
                    // tio needs the port to itself.
                    self.stop_uart();
                    let result = uart::launch_tio_in_cz_term(&dev, baud);
                    let mut out = Vec::new();
                    self.model.apply(Msg::TioResult { result }, &mut out);
                }
                Effect::Publish(target) => {
                    if let Err(e) = self.hub.push(target) {
                        self.model.toast = format!("Hub: {e}");
                    }
                }
                Effect::SaveReport { prefix, json } => {
                    let result = save::save_probe_report(&prefix, self.model.now_unix, &json)
                        .map(|p| p.display().to_string())
                        .map_err(|e| e.user_message());
                    let mut out = Vec::new();
                    self.model.apply(Msg::Saved { result }, &mut out);
                }
                Effect::Quit => {
                    self.release_all_hardware();
                    cz_kit::shutdown::quit();
                }
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.release_all_hardware();
    }
}

pub struct App {
    pub ui: AppWindow,
    _panel: slint::Timer,
}

impl App {
    /// Probes no bus and opens no tty: that waits for a key.
    pub fn new() -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
        ui.global::<DeckChrome>().set_app_title(TITLE.into());

        let buses = arb::enumerate_i2c_buses();
        let initial_bus = buses.first().map(|b| b.bus).unwrap_or(1);
        let i2c_lock = arb::check_i2c_bus_arbitration(initial_bus).err();
        let uart_disc = arb::discover_uart_ports(false);
        let model = Model::new(
            buses,
            i2c_lock,
            uart_disc,
            cz_kit::system::passive_enabled(),
            cz_hub::time::now_unix(),
        );

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                i2c_job: None,
                rails: RailWorker::start(post),
                rail_poll: Poll::default(),
                uart_run: 0,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
            })
        });
        ui.global::<DeckChrome>()
            .on_deck_key(|text, ctrl, _shift, input_focused| {
                let Some(key) = keys::map(
                    &text,
                    ctrl,
                    KeyCtx {
                        input_focused,
                        search_view: false,
                    },
                ) else {
                    return false;
                };
                with(|i| {
                    let mut out = Vec::new();
                    let handled = i.model.key(key, &mut out);
                    i.run(out);
                    i.render();
                    handled
                })
                .unwrap_or(false)
            });
        with(|i| {
            i.read_rails();
            i.render();
        });
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }

    pub fn tick() {
        with(|i| {
            i.model.passive = cz_kit::system::passive_enabled();
            i.model.now_unix = cz_hub::time::now_unix();
            if i.rail_poll.due(Instant::now()) {
                i.read_rails();
            }
            i.render();
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        take_and_close_active_uart();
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
    cz_kit::shutdown::on_exit(take_and_close_active_uart);
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    let app = App::new()?;
    let t = slint::Timer::default();
    t.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        App::tick,
    );
    app.ui.run()?;
    take_and_close_active_uart();
    cz_kit::shutdown::cleanup();
    Ok(())
}
