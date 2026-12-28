//! cz-jack: passive Ethernet port, LLDP/CDP and VLAN profiler.
//!
//! A port with no carrier or no address is isolated before listening. A link
//! that is already in use is only observed, and keeps its addresses and routes
//! until the user picks `Isolate`.
//!
//! The zero-TX guard (`cz-jack-guard on <iface>`, run with `sudo -n` through a
//! narrow sudoers rule) stops the interface from talking:
//! IPv6 off (no router solicitation, DAD or MLD) and NetworkManager hands off
//! (no DHCP client). Then a passive tshark decodes LLDP, CDP, STP, EAPOL,
//! 802.1Q, ARP and DHCP. The `[TX: n PKT]` chip is measured from sysfs, not
//! assumed. Leaving (Esc, Tab -> Kill / SIGTERM, interface switch) undoes the
//! guard.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use cz_cap::{set_app_background_active, BackgroundWork};
use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Event, Job, Spec, Throttle};
use slint::ComponentHandle;

pub mod parse;
pub mod state;

use state::{Counters, Effect, Model, Msg};

slint::include_modules!();

pub use state::{APP, TITLE};

/// The privileged helper (`$CZ_JACK_GUARD` or `/usr/bin/cz-jack-guard`).
pub fn guard_helper() -> String {
    std::env::var("CZ_JACK_GUARD").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/usr/bin/cz-jack-guard".into())
}

/// The interface with the guard or a lease on it, for the exit hook.
static GUARDED: Mutex<Option<String>> = Mutex::new(None);

fn snippet_dir() -> PathBuf {
    std::env::var_os("CZ_JACK_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp/cz-jack"))
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    tshark: Option<Job>,
    dumpcap: Option<Job>,
    jobs: Vec<Job>,
    awake: Option<BackgroundWork>,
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

fn deliver(msg: Msg) {
    with(|i| {
        let effects = i.model.apply(msg);
        i.run(effects);
        i.render();
    });
}

fn tool_error(tool: &str, line: &str) -> Option<String> {
    let l = line.trim();
    if l.is_empty() || l.starts_with("Capturing on") || l.starts_with("File:") || l.contains("packets captured") {
        return None;
    }
    Some(if l.starts_with("cz-runner: fixture") || l.starts_with("cz-runner: no fixture") {
        format!("{tool}: no fixture")
    } else if l.starts_with("cz-runner") && l.contains("No such file") {
        format!("{tool}: not installed")
    } else if l.contains("permission") || l.contains("CAP_NET_RAW") {
        format!("{tool}: no capture permission (setcap dumpcap)")
    } else if l.contains("a password is required") || l.contains("sudo:") {
        format!("{tool}: sudoers rule missing")
    } else {
        cz_kit::fit(l, 52)
    })
}

impl Inner {
    fn stop_capture(&mut self) {
        // Dropping the job kills its process group.
        let _ = self.tshark.take();
        let _ = self.dumpcap.take();
    }

    fn render(&mut self) {
        if self.model.capturing != self.awake.is_some() {
            // Nobody presses a key for a whole minute, so the panel goes to sleep meanwhile.
            self.awake = self.model.capturing.then(BackgroundWork::start);
        }
        let Some(ui) = self.ui.upgrade() else { return };
        self.jobs.retain(Job::is_running);
        if self.tshark.as_ref().is_some_and(|j| !j.is_running()) {
            self.tshark = None;
        }
        if self.dumpcap.as_ref().is_some_and(|j| !j.is_running()) {
            self.dumpcap = None;
        }
        let screen = self.model.render();
        cz_kit::apply_screen!(ui, &screen);
        let live_ip = cz_kit::system::iface_ipv4(&self.model.iface).map(|a| a.addr.to_string());
        let ip = live_ip.or_else(|| self.model.active_lease_ip().map(str::to_string));
        ui.global::<DeckChrome>().set_iface_label(cz_kit::model::iface_label(&self.model.iface, ip.as_deref()).into());
        if !screen.toast.is_empty() && screen.toast != self.shown_toast {
            self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(2500), || {
                with(|i| {
                    i.model.toast.clear();
                    i.render();
                });
            });
        }
        self.shown_toast = screen.toast;
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Guard { iface, on } => self.guard(iface, on),
                Effect::Capture { gen, iface } => self.capture(gen, &iface),
                Effect::CaptureMore { gen, iface } => self.decode(gen, &iface),
                Effect::StopCapture => self.stop_capture(),
                Effect::Lease { iface } => {
                    // The exit hook stops the DHCP client too.
                    if let Ok(mut g) = GUARDED.lock() {
                        *g = Some(iface.clone());
                    }
                    let argv = parse::guard_argv(&guard_helper(), "lease", &iface, None);
                    let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("jack/lease.txt");
                    self.jobs.push(cz_runner::collect(spec, |c| {
                        let r = match (c.ok(), parse::parse_lease_output(&c.stdout)) {
                            (true, Some(info)) => Ok(info.ip),
                            _ => Err(c.stderr.lines().find_map(|l| tool_error("lease", l)).unwrap_or_else(|| "no address".into())),
                        };
                        post(Msg::Lease(r));
                    }));
                }
                Effect::Clone { iface, mac } => {
                    // The exit hook takes the cloned MAC off too.
                    if let Ok(mut g) = GUARDED.lock() {
                        *g = Some(iface.clone());
                    }
                    let argv = parse::guard_argv(&guard_helper(), "clone", &iface, Some(&mac));
                    let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("jack/lease.txt");
                    self.jobs.push(cz_runner::collect(spec, |c| {
                        let r = match (c.ok(), parse::parse_lease_output(&c.stdout)) {
                            (true, Some(info)) => Ok(info),
                            _ => Err(c.stderr.lines().find_map(|l| tool_error("clone", l)).unwrap_or_else(|| "no address".into())),
                        };
                        post(Msg::CloneLease(r));
                    }));
                }
                Effect::Restore { iface, .. } => {
                    if let Ok(mut g) = GUARDED.lock() {
                        *g = Some(iface.clone());
                    }
                    let argv = parse::guard_argv(&guard_helper(), "restore", &iface, None);
                    let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("jack/guard.txt");
                    self.jobs.push(cz_runner::collect(spec, move |c| {
                        let wireless = c.stdout.lines().next().map(str::trim) == Some("wireless");
                        if let Some(pm) = parse::parse_guard_permaddr(&c.stdout) {
                            post(Msg::Permaddr(pm));
                        }
                        if let Ok(mut g) = GUARDED.lock() {
                            if c.ok() && !wireless {
                                *g = Some(iface.clone());
                            }
                        }
                        let r = if c.ok() {
                            Ok(!wireless)
                        } else {
                            Err(c.stderr.lines().find_map(|l| tool_error("restore", l)).unwrap_or_else(|| "helper failed".into()))
                        };
                        post(Msg::Guard(r));
                    }));
                }
                Effect::Publish(ts) => {
                    if let Err(e) = self.hub.push_many(ts) {
                        self.model.toast = cz_kit::fit(&format!("Hub: {e}"), 17);
                    }
                }
                Effect::ActiveIface(i) => {
                    let _ = self.hub.set_active_interface(&i);
                }
                Effect::Save { name, json } => {
                    let r = save(&name, &json, &self.model.iface);
                    let follow = self.model.apply(Msg::Saved(r));
                    self.run(follow);
                }
                Effect::Quit => cz_kit::shutdown::quit(),
            }
        }
    }

    fn guard(&mut self, iface: String, on: bool) {
        if on {
            if let Ok(mut g) = GUARDED.lock() {
                *g = Some(iface.clone());
            }
        }
        let argv = parse::guard_argv(&guard_helper(), if on { "on" } else { "off" }, &iface, None);
        let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("jack/guard.txt");
        self.jobs.push(cz_runner::collect(spec, move |c| {
            let wireless = c.stdout.lines().next().map(str::trim) == Some("wireless");
            if on {
                if let Some(pm) = parse::parse_guard_permaddr(&c.stdout) {
                    post(Msg::Permaddr(pm));
                }
            }
            if let Ok(mut g) = GUARDED.lock() {
                if c.ok() && on && !wireless {
                    *g = Some(iface.clone());
                } else if c.ok() && g.as_deref() == Some(iface.as_str()) {
                    *g = None;
                }
            }
            if on {
                let r = if c.ok() {
                    Ok(!wireless)
                } else {
                    Err(c.stderr.lines().find_map(|l| tool_error("guard", l)).unwrap_or_else(|| "helper failed".into()))
                };
                post(Msg::Guard(r));
            }
        }));
    }

    fn capture(&mut self, gen: u64, iface: &str) {
        self.stop_capture();
        let link = Spec::new("ip").args(["-j", "link", "show", "dev", iface]).fixture(format!("jack/ip_link_{iface}.json"));
        self.jobs.push(cz_runner::collect(link, |c| {
            if let Some(l) = parse::parse_ip_link(&c.stdout) {
                post(Msg::Link(l));
            }
        }));

        let dir = snippet_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            cz_runner::register_temp(dir.clone());
        }
        let snip = dir.join(format!("{iface}.pcapng"));
        let _ = std::fs::remove_file(&snip);
        let a = parse::dumpcap_argv(iface, &snip.display().to_string());
        self.dumpcap = Some(cz_runner::spawn(Spec::new(&a[0]).args(a[1..].iter().cloned()).fixture("jack/dumpcap.txt"), |_| {}));
        self.decode(gen, iface);
    }

    fn decode(&mut self, gen: u64, iface: &str) {
        #[allow(clippy::large_enum_variant)]
        enum Ev {
            Frame(parse::Frame),
            Exit(Option<String>),
        }
        let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
            let mut frames = Vec::new();
            let mut exit = None;
            for ev in batch {
                match ev {
                    Ev::Frame(f) => frames.push(f),
                    Ev::Exit(e) => exit = Some(e),
                }
            }
            if !frames.is_empty() {
                deliver(Msg::Frames { gen, frames });
            }
            if let Some(error) = exit {
                deliver(Msg::CaptureExited { gen, error });
            }
        });
        let argv = parse::tshark_argv(iface);
        let mut err: Option<String> = None;
        self.tshark = Some(cz_runner::spawn(
            Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("jack/tshark_ek_passive.jsonl"),
            move |ev| match ev {
                Event::Line(l) => {
                    if let Some(f) = parse::parse_frame(&l) {
                        thr.push(Ev::Frame(f));
                    }
                }
                Event::Stderr(l) => {
                    if err.is_none() {
                        err = tool_error("tshark", &l);
                    }
                }
                Event::Exit(code) => {
                    let e = if code == Some(0) { None } else { err.take().or(Some(format!("tshark exited {code:?}"))) };
                    thr.push(Ev::Exit(e));
                }
                Event::Started { .. } => {}
            },
        ));
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop_capture();
        self.jobs.clear();
        release_guard();
    }
}

/// `~/captures/jack/<name>.json` (+ `.pcapng` snippet when there is one).
fn save(name: &str, json: &str, iface: &str) -> Result<String, String> {
    let dir = cz_kit::system::captures_dir("jack").map_err(|e| e.to_string())?;
    let p = dir.join(format!("{name}.json"));
    std::fs::write(&p, json).map_err(|e| e.to_string())?;
    let snip = snippet_dir().join(format!("{iface}.pcapng"));
    if snip.exists() {
        std::fs::copy(&snip, dir.join(format!("{name}.pcapng"))).map_err(|e| e.to_string())?;
    }
    Ok(p.display().to_string())
}

/// Undo the guard synchronously (exit hook: the runner is being torn down).
fn release_guard() {
    let iface = GUARDED.lock().ok().and_then(|mut g| g.take());
    if let (Some(iface), false) = (iface, cz_runner::fixture_mode()) {
        let _ = std::process::Command::new("sudo")
            .args(["-n", &guard_helper(), "off", &iface])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

fn read_counters(iface: &str) -> Option<Counters> {
    let c = |n: &str| cz_kit::system::iface_counter(iface, n);
    Some(Counters { tx_packets: c("tx_packets")?, rx_packets: c("rx_packets")?, rx_multicast: c("multicast").unwrap_or(0) })
}

pub struct App {
    pub ui: AppWindow,
    /// Keeps the shell status bar and palette live.
    _panel: slint::Timer,
}

impl App {
    pub fn new() -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
        ui.global::<DeckChrome>().set_app_title(TITLE.into());
        let present = cz_kit::system::interfaces();
        let ifaces = cz_kit::system::wired_first(present);
        let iface = std::env::var("CZ_JACK_IFACE").ok().or_else(|| ifaces.first().cloned()).unwrap_or_else(|| cz_kit::system::LAN.into());
        let mut model = Model::new(iface, ifaces, cz_kit::system::passive_enabled(), cz_hub::time::now_unix());
        model.assess();
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                tshark: None,
                dumpcap: None,
                jobs: Vec::new(),
                awake: None,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
            })
        });
        ui.global::<DeckChrome>().on_deck_key(|text, ctrl, _shift, input_focused| {
            let Some(key) = keys::map(&text, ctrl, KeyCtx { input_focused, search_view: false }) else { return false };
            with(|i| {
                let mut out = Vec::new();
                let handled = i.model.key(key, &mut out);
                i.run(out);
                i.render();
                handled
            })
            .unwrap_or(false)
        });
        with(Inner::render);
        Ok(Self { ui, _panel: panel })
    }

    pub fn start(&self) {
        with(|i| {
            let mut out = Vec::new();
            i.model.start(&mut out);
            i.run(out);
            i.render();
        });
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }

    /// Once a second: sysfs counters, link speed, Passive.
    pub fn tick() {
        with(|i| {
            let iface = i.model.iface.clone();
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let mut effects = Vec::new();
            if let Some(c) = read_counters(&iface) {
                effects.extend(i.model.apply(Msg::Counters { t, c }));
            }
            let l = cz_kit::system::link(&iface);
            effects.extend(i.model.apply(Msg::Carrier(l.carrier)));
            if l.carrier {
                effects.extend(i.model.apply(Msg::Speed(l.summary())));
            }
            i.run(effects);
            i.model.passive = cz_kit::system::passive_enabled();
            i.model.now_unix = t as u64;
            i.render();
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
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
    // Restore the interface first, then reap tools: both within the budget.
    cz_kit::shutdown::on_exit(release_guard);
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    cz_kit::shutdown::on_exit(|| set_app_background_active(false));
    let app = App::new()?;
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_secs(1), App::tick);
    let w = app.ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if w.upgrade().is_some() {
            with(|i| {
                let mut out = Vec::new();
                i.model.start(&mut out);
                i.run(out);
                i.render();
            });
            App::tick();
        }
    });
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
