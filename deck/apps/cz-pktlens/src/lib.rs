//! cz-pktlens: passive conversation and broadcast protocol monitor.
//!
//! Two capture jobs run per session, both read-only on the wire:
//! * `dumpcap` keeps a 2 x 15 MiB `.pcapng` ring in `/tmp/cz-pktlens/` for
//!   later Wireshark inspection (`[8] Freeze` copies it to ~/captures/pcap);
//! * `tshark -T ek -e ...` decodes the fields the lenses aggregate. Lines are
//!   parsed on the runner thread and reach the UI as 15 Hz batches.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Event, Job, Spec, Throttle};
use slint::ComponentHandle;

pub mod parse;
pub mod state;

use state::{Effect, Model, Msg};

slint::include_modules!();

pub use state::{APP, TITLE};

/// Ring-buffer directory: `$CZ_PKTLENS_DIR` or `/tmp/cz-pktlens`.
pub fn ring_dir() -> PathBuf {
    std::env::var_os("CZ_PKTLENS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp/cz-pktlens"))
}

/// The ring's files, oldest first (dumpcap names them `ring_NNNNN_<time>.pcapng`).
pub fn ring_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ring") && n.ends_with(".pcapng"))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    tshark: Option<Job>,
    dumpcap: Option<Job>,
    toast_timer: slint::Timer,
    shown_toast: String,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn deliver(msg: Msg) {
    with(|i| {
        i.model.apply(msg);
        i.render();
    });
}

fn first_error(tool: &str, line: &str) -> Option<String> {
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
    } else {
        cz_kit::fit(l, 52)
    })
}

impl Inner {
    fn render(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let screen = self.model.render();
        cz_kit::apply_screen!(ui, &screen);
        let talkers = self.model.lens == state::Lens::Talkers && self.model.error.is_none();
        ui.set_show_spark(talkers);
        if talkers {
            let (rx, tx) = self.model.spark();
            ui.set_spark_rx(cz_kit::model::floats(&rx));
            ui.set_spark_tx(cz_kit::model::floats(&tx));
        }
        let ip = cz_kit::system::iface_ipv4(&self.model.iface).map(|a| a.addr.to_string());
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
                Effect::Start { gen, iface, bpf } => self.start(gen, &iface, &bpf),
                Effect::Stop => {
                    self.tshark = None;
                    self.dumpcap = None;
                }
                Effect::Publish(ts) => {
                    if let Err(e) = self.hub.push_many(ts) {
                        self.model.toast = cz_kit::fit(&format!("Hub: {e}"), 17);
                    }
                }
                Effect::Freeze => {
                    let r = freeze();
                    self.model.apply(Msg::Frozen(r));
                }
                Effect::Quit => cz_kit::shutdown::quit(),
            }
        }
    }

    fn start(&mut self, gen: u64, iface: &str, bpf: &str) {
        // Drop (kill) the old pair before the new one touches the ring.
        self.tshark = None;
        self.dumpcap = None;
        let dir = ring_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            for f in ring_files(&dir) {
                let _ = std::fs::remove_file(f);
            }
            cz_runner::register_temp(dir.clone());
        }

        let ring = parse::dumpcap_argv(iface, bpf, &dir.display().to_string());
        let ring = Spec::new(&ring[0]).args(ring[1..].iter().cloned()).fixture("pktlens/dumpcap_ring.txt");
        let mut ring_err: Option<String> = None;
        self.dumpcap = Some(cz_runner::spawn(ring, move |ev| match ev {
            Event::Stderr(l) | Event::Line(l) => {
                if ring_err.is_none() {
                    ring_err = first_error("dumpcap", &l);
                }
            }
            Event::Exit(code) => {
                if code != Some(0) && !cz_kit::shutdown::exiting() {
                    let e = ring_err.take().unwrap_or_else(|| format!("dumpcap exited {code:?}"));
                    let _ = slint::invoke_from_event_loop(move || deliver(Msg::RingFailed(e)));
                }
            }
            Event::Started { .. } => {}
        }));

        #[allow(clippy::large_enum_variant)]
        enum Ev {
            Pkt(parse::Pkt),
            Exit(Option<String>),
        }
        let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
            let mut pkts = Vec::new();
            let mut exit = None;
            for ev in batch {
                match ev {
                    Ev::Pkt(p) => pkts.push(p),
                    Ev::Exit(e) => exit = Some(e),
                }
            }
            if !pkts.is_empty() {
                deliver(Msg::Packets { gen, pkts });
            }
            if let Some(error) = exit {
                deliver(Msg::Exited { gen, error });
            }
        });
        let argv = parse::tshark_argv(iface, bpf);
        let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("pktlens/tshark_ek_fields_ext.jsonl");
        let mut err: Option<String> = None;
        self.tshark = Some(cz_runner::spawn(spec, move |ev| match ev {
            Event::Line(l) => {
                if let Some(p) = parse::parse_ek(&l) {
                    thr.push(Ev::Pkt(p));
                }
            }
            Event::Stderr(l) => {
                if err.is_none() {
                    err = first_error("tshark", &l);
                }
            }
            Event::Exit(code) => {
                // A clean end (fixture replay) keeps the tables; errors are shown.
                let e = if code == Some(0) { None } else { err.take().or(Some(format!("tshark exited {code:?}"))) };
                thr.push(Ev::Exit(e));
            }
            Event::Started { .. } => {}
        }));
    }
}

/// Copy the ring's files to `~/captures/pcap/` -> (files copied, directory).
fn freeze() -> Result<(usize, String), String> {
    cz_hub::vault::check().map_err(|e| e.to_string())?;
    let files = ring_files(&ring_dir());
    if files.is_empty() {
        return Ok((0, String::new()));
    }
    let out = cz_kit::system::captures_dir("pcap").map_err(|e| e.to_string())?;
    let stamp = cz_kit::system::stamp_now();
    for (n, f) in files.iter().enumerate() {
        std::fs::copy(f, out.join(format!("pktlens_{stamp}_{}.pcapng", n + 1))).map_err(|e| e.to_string())?;
    }
    Ok((files.len(), out.display().to_string()))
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
        let ifaces = cz_kit::system::wired_first(cz_kit::system::interfaces());
        let iface = std::env::var("CZ_PKTLENS_IFACE")
            .ok()
            .or_else(|| cz_kit::system::default_route().map(|(i, _)| i))
            .or_else(|| ifaces.first().cloned())
            .unwrap_or_else(|| cz_kit::system::LAN.into());
        let local: Vec<String> = cz_kit::system::ipv4_addrs().into_iter().map(|a| a.addr.to_string()).collect();
        let model = Model::new(iface, ifaces, local, cz_kit::system::remote_viewers().any());
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                tshark: None,
                dumpcap: None,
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

    /// Start capturing (called after the first frame).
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

    /// Once a second: let rates decay on a quiet link (live capture only).
    pub fn tick() {
        if cz_runner::fixture_mode() {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        with(|i| {
            i.model.tick(now);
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
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    let app = App::new()?;
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_secs(1), App::tick);
    slint::Timer::single_shot(Duration::ZERO, || {
        with(|i| {
            let mut out = Vec::new();
            i.model.start(&mut out);
            i.run(out);
            i.render();
        });
    });
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
