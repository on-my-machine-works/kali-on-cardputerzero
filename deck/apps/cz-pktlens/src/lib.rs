//! cz-pktlens: passive conversation and broadcast protocol monitor.
//!
//! Every job is read-only on the wire, and lines reach the UI as 15 Hz batches:
//! * the raw view streams `dumpcap | tcpdump`, one line a packet. It is the
//!   first view, so the app starts without tshark and without a ring buffer;
//! * the decoding lenses run `tshark -T ek -e ...` for the fields they
//!   aggregate, and `dumpcap` keeps a 2 x 15 MiB `.pcapng` ring in
//!   `/tmp/cz-pktlens/` that `Freeze` copies to ~/captures/pcap;
//! * `Record` writes a `.pcap` straight to ~/captures/pktlens.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Event, Job, Spec, Throttle};
use slint::ComponentHandle;

pub mod parse;
pub mod state;

use state::{Effect, Model, Msg};

pub use cz_kit::window::*;

pub use state::{APP, TITLE};

/// Ring-buffer directory: `$CZ_PKTLENS_DIR` or `/tmp/cz-pktlens`.
pub fn ring_dir() -> PathBuf {
    std::env::var_os("CZ_PKTLENS_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp/cz-pktlens"))
}

/// The ring's files, oldest first (dumpcap names them `ring_NNNNN_<time>.pcapng`, and each
/// dumpcap counts from 1).
pub fn ring_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("ring") && n.ends_with(".pcapng")))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_cached_key(|p| {
        let name = p.file_stem().and_then(|n| n.to_str()).unwrap_or_default();
        name.rsplit_once('_').map(|(ring, time)| (time.to_string(), ring.to_string()))
    });
    v
}

/// The two files that dumpcap writes fit. The ring is in RAM, so those from before a pause
/// share this.
const RING_BYTES: u64 = 32 << 20;

fn trim_ring(dir: &std::path::Path, bytes: u64) {
    let mut left = Some(bytes);
    for f in ring_files(dir).iter().rev() {
        let size = std::fs::metadata(f).map_or(0, |m| m.len());
        left = left.and_then(|l| l.checked_sub(size.max(1)));
        if left.is_none() {
            let _ = std::fs::remove_file(f);
        }
    }
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    tshark: Option<Job>,
    dumpcap: Option<Job>,
    /// The interface and the filter of the ring's files.
    ring_of: Option<(String, String)>,
    raw: Option<Job>,
    recording: Option<Recording>,
    toast_timer: slint::Timer,
    shown_toast: String,
}

/// dumpcap finishes its file on this one.
const SIGTERM: i32 = 15;

struct Recording {
    job: Job,
    /// Set before we stop it: any other end is a lock or a failure.
    asked: Arc<AtomicBool>,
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
    let chatter = ["Capturing on", "File:", "Packets captured:", "Packets received/dropped", "reading from file", "Warning:"];
    if l.is_empty() || l.contains("packets captured") || l.contains("is deprecated") || chatter.iter().any(|c| l.starts_with(c)) {
        return None;
    }
    Some(if l.starts_with("cz-runner: fixture") || l.starts_with("cz-runner: no fixture") {
        format!("{tool}: no fixture")
    } else if (l.starts_with("cz-runner") && l.contains("No such file")) || (l.contains(": not found") && !l.starts_with("cz-runner")) {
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
        ui.apply_screen(&screen);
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
                Effect::Start { gen, iface, bpf, ring } => {
                    // Kill the old tshark before the new one starts.
                    self.tshark = None;
                    if ring {
                        self.ring(gen, &iface, &bpf);
                    }
                    self.decode(gen, &iface, &bpf);
                }
                Effect::StopDecode => self.tshark = None,
                Effect::Raw { gen, iface, bpf } => self.raw(gen, &iface, &bpf),
                Effect::StopRaw => self.raw = None,
                Effect::Stop => {
                    self.tshark = None;
                    self.dumpcap = None;
                    self.raw = None;
                }
                Effect::Record { iface } => {
                    let r = self.record(&iface);
                    self.model.apply(Msg::Recording(r));
                }
                Effect::StopRecord => {
                    if let Some(r) = &self.recording {
                        r.asked.store(true, Ordering::SeqCst);
                        r.job.signal(SIGTERM);
                    }
                }
                Effect::Publish(ts) => {
                    if let Err(e) = self.hub.push_many(ts) {
                        self.model.toast = format!("Hub: {e}");
                    }
                }
                Effect::DropRing => {
                    self.dumpcap = None;
                    self.ring_of = None;
                    trim_ring(&ring_dir(), 0);
                }
                Effect::Freeze => {
                    let r = freeze();
                    self.model.apply(Msg::Frozen(r));
                }
                Effect::FocusInput { prompt, initial } => {
                    if let Some(ui) = self.ui.upgrade() {
                        let c = ui.global::<DeckChrome>();
                        c.set_input_prompt(prompt.into());
                        c.set_input_text(initial.into());
                        c.set_input_active(true);
                    }
                }
                Effect::Quit => cz_kit::shutdown::quit(),
            }
        }
    }

    fn raw(&mut self, gen: u64, iface: &str, bpf: &str) {
        self.raw = None;
        enum Ev {
            Line(String),
            Exit(Option<String>),
        }
        let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
            let mut lines = Vec::new();
            let mut exit = None;
            for ev in batch {
                match ev {
                    Ev::Line(l) => lines.push(l),
                    Ev::Exit(e) => exit = Some(e),
                }
            }
            if !lines.is_empty() {
                deliver(Msg::RawLines { gen, lines });
            }
            if let Some(error) = exit {
                deliver(Msg::Exited { gen, error });
            }
        });
        let argv = parse::raw_argv(iface, bpf);
        let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("pktlens/tcpdump_raw.txt");
        let mut err: Option<String> = None;
        self.raw = Some(cz_runner::spawn(spec, move |ev| match ev {
            Event::Line(l) => thr.push(Ev::Line(l)),
            Event::Stderr(l) => {
                if err.is_none() {
                    err = first_error(if l.contains("tcpdump") { "tcpdump" } else { "dumpcap" }, &l);
                }
            }
            Event::Exit(code) => {
                thr.push(Ev::Exit(if code == Some(0) { None } else { err.take().or(Some(format!("capture exited {code:?}"))) }));
            }
            Event::Started { .. } => {}
        }));
    }

    /// Record everything on `iface` until asked to stop -> the file's path.
    fn record(&mut self, iface: &str) -> Result<String, String> {
        let dir = cz_kit::system::try_captures_dir("pktlens").map_err(|e| e.to_string())?;
        let path = dir.join(format!("raw_{iface}_{}.pcap", cz_kit::system::stamp_now())).display().to_string();
        let argv = parse::record_argv(iface, &path);
        let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture("pktlens/dumpcap_ring.txt");
        let asked = Arc::new(AtomicBool::new(false));
        let (stopping, file) = (asked.clone(), path.clone());
        let mut err: Option<String> = None;
        let job = cz_runner::spawn(spec, move |ev| match ev {
            Event::Stderr(l) if err.is_none() => err = first_error("dumpcap", &l),
            Event::Exit(code) if !cz_kit::shutdown::exiting() => {
                let (asked, file, err) = (stopping.load(Ordering::SeqCst), file.clone(), err.take());
                // Not on the runner's thread: this may wait for the vault.
                std::thread::spawn(move || {
                    // A lock stops the recording first, then closes the vault.
                    for _ in 0..20 {
                        if asked || cz_runner::fixture_mode() || cz_hub::vault::state() != cz_hub::vault::State::Open {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let ok = code == Some(0);
                    let said = recording_end(&file, ok, cz_hub::vault::state(), err);
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|i| i.recording = None);
                        deliver(Msg::Recorded { said, ok });
                    });
                });
            }
            _ => {}
        });
        self.recording = Some(Recording { job, asked });
        Ok(path)
    }

    /// Start a ring buffer. The one from before a pause stays, one for anything else goes.
    fn ring(&mut self, gen: u64, iface: &str, bpf: &str) {
        self.dumpcap = None;
        let of = Some((iface.to_string(), bpf.to_string()));
        let keep = if self.ring_of == of { RING_BYTES } else { 0 };
        self.ring_of = of;
        let dir = ring_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            trim_ring(&dir, keep);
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
                    let _ = slint::invoke_from_event_loop(move || deliver(Msg::RingFailed { gen, error: e }));
                }
            }
            Event::Started { .. } => {}
        }));
    }

    fn decode(&mut self, gen: u64, iface: &str, bpf: &str) {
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

/// What became of a recording that ended.
fn recording_end(file: &str, saved: bool, vault: cz_hub::vault::State, err: Option<String>) -> String {
    match (saved, vault == cz_hub::vault::State::Locked) {
        (true, true) => "Vault locked; capture stopped and saved".into(),
        (false, true) => "Vault locked; capture cut short".into(),
        (true, false) => format!("Saved {file}"),
        (false, false) => err.unwrap_or_else(|| "Recording stopped".into()),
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
        let mut ifaces = cz_kit::system::wired_first(cz_kit::system::interfaces());
        let iface = std::env::var("CZ_PKTLENS_IFACE")
            .ok()
            .or_else(|| cz_kit::system::default_route().map(|(i, _)| i))
            .or_else(|| ifaces.first().cloned())
            .unwrap_or_else(|| cz_kit::system::LAN.into());
        ifaces.push("any".into());
        let local: Vec<String> = cz_kit::system::ipv4_addrs().into_iter().map(|a| a.addr.to_string()).collect();
        let model = Model::new(iface, ifaces, local, cz_kit::system::remote_viewers().any());
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub: Hub::open(),
                tshark: None,
                dumpcap: None,
                ring_of: None,
                raw: None,
                recording: None,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
            })
        });
        cz_kit::attach_recent!(ui, DeckChrome);
        let chrome = ui.global::<DeckChrome>();
        chrome.on_deck_key(|text, ctrl, _shift, input_focused| {
            let Some(key) = keys::map(&text, ctrl, KeyCtx { input_focused, search_view: false }) else {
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
        let weak = ui.as_weak();
        chrome.on_input_accepted(move |text| {
            if let Some(ui) = weak.upgrade() {
                ui.global::<DeckChrome>().set_input_active(false);
            }
            with(|i| {
                let mut out = Vec::new();
                i.model.input_accepted(&text, &mut out);
                i.run(out);
                i.render();
            });
        });
        let weak = ui.as_weak();
        chrome.on_input_cancelled(move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<DeckChrome>().set_input_active(false);
            }
            with(|i| {
                i.model.input_cancelled();
                i.render();
            });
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
            if i.dumpcap.is_some() {
                trim_ring(&ring_dir(), RING_BYTES);
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use cz_hub::vault::State;

    #[test]
    fn a_lock_during_a_recording_says_what_happened_to_it() {
        let said = |saved, vault| recording_end("/x.pcap", saved, vault, None);
        assert_eq!(said(true, State::Locked), "Vault locked; capture stopped and saved");
        assert_eq!(said(false, State::Locked), "Vault locked; capture cut short");
        assert_eq!(said(true, State::Open), "Saved /x.pcap");
        assert_eq!(said(true, State::Off), "Saved /x.pcap");
        assert_eq!(said(false, State::Off), "Recording stopped");
        assert_eq!(recording_end("/x.pcap", false, State::Off, Some("dumpcap: not installed".into())), "dumpcap: not installed");
    }

    #[test]
    fn a_ring_from_before_a_pause_is_kept_in_order_and_small() {
        let dir = std::env::temp_dir().join(format!("cz-pktlens-ring-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = ["ring_00004_20261204012000.pcapng", "ring_00005_20261204012100.pcapng"];
        let new = ["ring_00001_20261204012500.pcapng", "ring_00002_20261204012600.pcapng"];
        for f in new.iter().chain(&old).chain(&["other.pcapng"]) {
            std::fs::write(dir.join(f), [0; 10]).unwrap();
        }
        let names = || -> Vec<String> { ring_files(&dir).iter().map(|p| p.file_name().unwrap().to_str().unwrap().into()).collect() };
        assert_eq!(names(), [old[0], old[1], new[0], new[1]]);
        trim_ring(&dir, 40);
        assert_eq!(names().len(), 4);
        // The new dumpcap writes on, so the oldest goes.
        std::fs::write(dir.join(new[1]), [0; 15]).unwrap();
        trim_ring(&dir, 40);
        assert_eq!(names(), [old[1], new[0], new[1]]);
        std::fs::write(dir.join(new[0]), [0; 20]).unwrap();
        trim_ring(&dir, 40);
        assert_eq!(names(), new);
        trim_ring(&dir, 0);
        assert!(names().is_empty() && dir.join("other.pcapng").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tool_chatter_is_not_an_error() {
        for l in [
            "Capturing on 'lan0'",
            "File: -",
            "dumpcap: '-P' is deprecated; use '-F pcap' to set the output format to pcap instead.",
            "Packets captured: 9",
            "reading from file -, link-type EN10MB (Ethernet)",
        ] {
            assert_eq!(first_error("dumpcap", l), None, "{l}");
        }
        assert_eq!(first_error("tcpdump", "pktlens-raw: 1: tcpdump: not found").as_deref(), Some("tcpdump: not installed"));
        assert!(first_error("dumpcap", "You do not have permission to capture on device").unwrap().contains("no capture permission"));
    }
}
