//! cz-netmap: subnet inventory and baseline diff browser.
//!
//! [`state::Model`] decides; this module runs the scans (nmap through
//! cz-runner, one streamed `-oX -` job, or the [`quick`] sweep; batched at
//! 15 Hz), writes the hub, and wires keys and the input bar.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Event, Job, Spec, Throttle};
use slint::ComponentHandle;

pub mod db;
pub mod quick;
pub mod scan;
pub mod state;

use state::{Effect, Model, Msg};

slint::include_modules!();

pub use state::{APP, TITLE};

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    scan: Option<Job>,
    sweep: Option<quick::Sweep>,
    toast_timer: slint::Timer,
    posture_timer: slint::Timer,
    shown_toast: String,
    _watch: Option<cz_hub::Watcher>,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn deliver(msg: Msg) {
    with(|i| {
        let out = i.model.apply(msg);
        i.run(out);
        i.render();
    });
}

/// Whether the nmap binary carries file capabilities (cap_net_raw), so it can
/// run ARP/SYN scans unprivileged with `--privileged`. `CZ_NMAP_PRIVILEGED`
/// forces it either way.
pub fn nmap_privileged() -> bool {
    match std::env::var("CZ_NMAP_PRIVILEGED").ok().as_deref() {
        Some("1") | Some("on") | Some("yes") => return true,
        Some("0") | Some("off") | Some("no") => return false,
        _ => {}
    }
    if unsafe { libc::geteuid() } == 0 {
        return false; // root needs no flag
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let candidates = std::env::split_paths(&path).map(|d| d.join("nmap")).chain([PathBuf::from("/usr/lib/nmap/nmap")]);
    any_capable(candidates, |p| {
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) else { return false };
        (unsafe { libc::getxattr(c.as_ptr(), c"security.capability".as_ptr(), std::ptr::null_mut(), 0) }) > 0
    })
}

/// The nmap in `PATH` can be a script that starts the real one, which has the capabilities.
fn any_capable(candidates: impl IntoIterator<Item = PathBuf>, capable: impl Fn(&Path) -> bool) -> bool {
    candidates.into_iter().filter_map(|p| std::fs::canonicalize(p).ok()).any(|p| capable(&p))
}

impl Inner {
    fn sync_background(&mut self) {
        if !self.model.running() {
            self.sweep = None;
            self.scan = None;
        }
        let active = self.model.running() || self.scan.is_some() || self.sweep.is_some();
        cz_kit::system::set_background_active(active);
        if active && !self.posture_timer.running() {
            self.posture_timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), || {
                with(|i| {
                    if i.sync_passive() {
                        i.render();
                    }
                    i.sync_background();
                });
            });
        } else if !active && self.posture_timer.running() {
            self.posture_timer.stop();
        }
    }

    fn sync_passive(&mut self) -> bool {
        let mut out = Vec::new();
        let changed = self
            .model
            .set_passive(cz_kit::system::passive_enabled(), &mut out);
        if !out.is_empty() {
            self.run(out);
        }
        changed
    }

    fn render(&mut self) {
        self.sync_background();
        let Some(ui) = self.ui.upgrade() else { return };
        let screen = self.model.render();
        cz_kit::apply_screen!(ui, &screen);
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
                Effect::Scan { gen, argv, fixture } => {
                    if cz_kit::system::passive_enabled() {
                        let mut stop = Vec::new();
                        self.model.set_passive(true, &mut stop);
                        self.model.toast = "Passive: scan locked".into();
                        self.stop_jobs();
                        continue;
                    }
                    self.scan(gen, argv, fixture);
                }
                Effect::Quick { gen, range } => {
                    if cz_kit::system::passive_enabled() {
                        let mut stop = Vec::new();
                        self.model.set_passive(true, &mut stop);
                        self.model.toast = "Passive: scan locked".into();
                        self.stop_jobs();
                        continue;
                    }
                    self.quick(gen, range);
                }
                Effect::Stop => self.stop_jobs(),
                Effect::Publish(ts) => {
                    if let Err(e) = self.hub.push_many(ts) {
                        self.model.toast = format!("Hub: {e}");
                    }
                }
                Effect::FocusInput { prompt, initial } => {
                    if let Some(ui) = self.ui.upgrade() {
                        let c = ui.global::<DeckChrome>();
                        c.set_input_prompt(prompt.into());
                        c.set_input_text(initial.as_str().into());
                        c.set_input_active(true);
                    }
                }
                Effect::Quit => {
                    self.stop_jobs();
                    cz_kit::system::set_background_active(false);
                    cz_kit::shutdown::quit();
                }
            }
        }
        self.sync_background();
    }

    fn stop_jobs(&mut self) {
        self.sweep = None;
        // SIGINT first: nmap exits cleanly; Drop escalates within 300 ms.
        if let Some(j) = self.scan.take() {
            j.signal(libc::SIGINT);
            drop(j);
        }
    }

    fn quick(&mut self, gen: u64, range: quick::Range) {
        enum Ev {
            Found(scan::NmapEvent),
            End(Option<String>),
        }
        let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
            let mut events = Vec::new();
            let mut end = None;
            for ev in batch {
                match ev {
                    Ev::Found(e) => events.push(e),
                    Ev::End(e) => end = Some(e),
                }
            }
            if !events.is_empty() {
                deliver(Msg::Found { gen, events });
            }
            if let Some(error) = end {
                deliver(Msg::Exited { gen, code: None, error });
            }
        });
        let ended = thr.clone();
        self.sweep = Some(quick::spawn(range, quick::Net::system(), move |e| thr.push(Ev::Found(e)), move |e| ended.push(Ev::End(e))));
    }

    fn scan(&mut self, gen: u64, argv: Vec<String>, fixture: String) {
        enum Ev {
            Line(String),
            Exit(Option<i32>, Option<String>),
        }
        let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
            let mut lines = Vec::new();
            let mut exit = None;
            for ev in batch {
                match ev {
                    Ev::Line(l) => lines.push(l),
                    Ev::Exit(c, e) => exit = Some((c, e)),
                }
            }
            if !lines.is_empty() {
                deliver(Msg::Lines { gen, lines });
            }
            if let Some((code, error)) = exit {
                deliver(Msg::Exited { gen, code, error });
            }
        });
        let spec = Spec::new(&argv[0]).args(argv[1..].iter().cloned()).fixture(fixture);
        let mut err: Option<String> = None;
        self.scan = Some(cz_runner::spawn(spec, move |ev| match ev {
            Event::Line(l) => thr.push(Ev::Line(l)),
            Event::Stderr(l) => {
                let l = l.trim();
                if err.is_none() && !l.is_empty() && !l.starts_with("Stats:") && !l.contains("Timing:") {
                    err = Some(if l.starts_with("cz-runner: fixture") || l.starts_with("cz-runner: no fixture") {
                        "nmap: no fixture".into()
                    } else if l.starts_with("cz-runner") && l.contains("No such file") {
                        "nmap: not installed".into()
                    } else {
                        cz_kit::fit(l, 52)
                    });
                }
            }
            Event::Exit(code) => thr.push(Ev::Exit(code, err.take())),
            Event::Started { .. } => {}
        }));
    }
}

fn own_addrs() -> Vec<std::net::Ipv4Addr> {
    cz_kit::system::ipv4_addrs().iter().map(|a| a.addr).collect()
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
        let iface = cz_kit::system::default_route().map(|(i, _)| i).unwrap_or_else(|| cz_kit::system::LAN.into());
        let ip = cz_kit::system::iface_ipv4(&iface).map(|a| a.addr.to_string());
        let chrome = ui.global::<DeckChrome>();
        chrome.set_app_title(TITLE.into());
        chrome.set_iface_label(cz_kit::model::iface_label(&iface, ip.as_deref()).into());

        let mut model = Model::new(
            db::Store::default(),
            cz_kit::picker::local_cidr_presets(APP),
            cz_kit::system::passive_enabled(),
            nmap_privileged(),
            cz_hub::time::now_unix(),
        );
        model.own = own_addrs();
        model.set_neighbors(cz_kit::system::arp_neighbors());
        let hub = Hub::open();
        model.refresh_hub(&hub.read());
        let watch = hub.watch(|file| {
            let _ = slint::invoke_from_event_loop(move || {
                with(|i| {
                    i.model.refresh_hub(&file);
                    i.render();
                });
            });
        });
        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                hub,
                scan: None,
                sweep: None,
                toast_timer: slint::Timer::default(),
                posture_timer: slint::Timer::default(),
                shown_toast: String::new(),
                _watch: Some(watch),
            })
        });

        cz_kit::attach_recent!(ui, DeckChrome);
        chrome.on_deck_key(|text, ctrl, _shift, input_focused| {
            let search_view = with(|i| i.model.search_view()).unwrap_or(false);
            let Some(key) = keys::map(&text, ctrl, KeyCtx { input_focused, search_view }) else { return false };
            with(|i| {
                i.sync_passive();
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
                i.sync_passive();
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
        chrome.on_input_edited(|text| {
            with(|i| {
                i.model.input_edited(&text);
                i.render();
            });
        });
        with(Inner::render);
        Ok(Self { ui, _panel: panel })
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }

    pub fn tick() {
        with(|i| {
            i.model.now_unix = cz_hub::time::now_unix();
            let iface = cz_kit::system::default_route().map(|(n, _)| n).unwrap_or_else(|| cz_kit::system::LAN.into());
            let ip = cz_kit::system::iface_ipv4(&iface).map(|a| a.addr.to_string());
            let label = cz_kit::model::iface_label(&iface, ip.as_deref());
            if let Some(ui) = i.ui.upgrade() {
                let c = ui.global::<DeckChrome>();
                if c.get_iface_label().as_str() != label {
                    c.set_iface_label(label.into());
                }
            }
            let presets = cz_kit::picker::local_cidr_presets(APP);
            i.model.own = own_addrs();
            let mut dirty = i.model.set_neighbors(cz_kit::system::arp_neighbors());
            if presets != i.model.picker.presets {
                i.model.picker.set_presets(presets);
                dirty = true;
            }
            if i.sync_passive() {
                dirty = true;
            }
            i.sync_background();
            if dirty {
                i.render();
            }
        });
    }
}

impl Drop for App {
    fn drop(&mut self) {
        cz_kit::system::set_background_active(false);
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
    // After the first frame: moving an old history can take a while.
    slint::Timer::single_shot(Duration::from_millis(300), || {
        with(|i| i.model.adopt_old());
    });
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapper_in_the_path_does_not_hide_the_real_nmap() {
        let dir = std::env::temp_dir().join(format!("cz-netmap-caps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        for f in ["wrapper", "lib/nmap"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        std::os::unix::fs::symlink(dir.join("wrapper"), dir.join("nmap")).unwrap();
        let (missing, link, real) = (dir.join("none/nmap"), dir.join("nmap"), dir.join("lib/nmap"));
        let capable = |p: &Path| p.ends_with("lib/nmap");
        assert!(any_capable([missing.clone(), link.clone(), real.clone()], capable));
        assert!(!any_capable([missing, link], capable));
        assert!(any_capable([real], |p| p.is_absolute()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
