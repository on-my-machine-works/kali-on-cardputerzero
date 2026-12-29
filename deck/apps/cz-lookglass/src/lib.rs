//! cz-lookglass: pocket DNS, MTR path and TLS/HTTP inspector.
//!
//! [`state::Model`] holds everything and decides; this module only runs the
//! [`state::Effect`]s it asks for (dig, mtr, curl/openssl via cz-runner, hub
//! writes, report files) and feeds results back as [`state::Msg`]s.

use std::cell::RefCell;
use std::time::Duration;

use cz_hub::Hub;
use cz_kit::keys::{self, KeyCtx};
use cz_runner::{Collected, Event, Job, Spec, Throttle};
use slint::ComponentHandle;

pub mod parse;
pub mod state;

use state::{Effect, Model, Msg};

slint::include_modules!();

pub use state::{APP, TITLE};

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    jobs: Vec<Job>,
    mtr: Option<Job>,
    toast_timer: slint::Timer,
    posture_timer: slint::Timer,
    shown_toast: String,
    _watch: Option<cz_hub::Watcher>,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

/// Run `f` on the app state (UI thread only).
fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

/// Deliver a result from any thread.
fn post(msg: Msg) {
    let _ = slint::invoke_from_event_loop(move || deliver(msg));
}

/// Deliver a result on the UI thread.
fn deliver(msg: Msg) {
    with(|i| {
        i.model.apply(msg);
        i.render();
    });
}

impl Inner {
    fn sync_background(&mut self) {
        self.jobs.retain(Job::is_running);
        if self.mtr.as_ref().is_some_and(|j| !j.is_running()) {
            self.mtr = None;
        }
        let active = self.model.busy() || !self.jobs.is_empty() || self.mtr.is_some();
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

    fn stop_all_jobs(&mut self) {
        self.mtr = None;
        self.jobs.clear();
    }

    fn block_if_passive(&mut self) -> bool {
        if !cz_kit::system::passive_enabled() {
            return false;
        }
        let mut stop = Vec::new();
        self.model.set_passive(true, &mut stop);
        self.model.toast = "Passive: probes locked".into();
        self.stop_all_jobs();
        true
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
            self.effect(e);
        }
        self.sync_background();
    }

    fn effect(&mut self, e: Effect) {
        match e {
            Effect::Dig { gen, target, server } => {
                if self.block_if_passive() {
                    return;
                }
                let mut spec = Spec::new("dig").args(["+noall", "+answer", "+comments", "+stats", "+ttlid", "+time=3", "+tries=1"]);
                if let Some(s) = server {
                    spec = spec.arg(format!("@{s}"));
                }
                for t in parse::DNS_TYPES {
                    spec = spec.args([target.as_str(), t]);
                }
                spec = spec.fixture(format!("lookglass/dig_{target}.txt"));
                self.jobs.push(cz_runner::collect(spec, move |c| {
                    let r = parse::parse_dig(&c.stdout);
                    if r.records.is_empty() && r.statuses.is_empty() && r.error.is_none() {
                        post(Msg::DnsFailed { gen, error: failure("dig", &c) });
                    } else {
                        post(Msg::Dns { gen, result: r });
                    }
                }));
            }
            Effect::Mtr { gen, target } => {
                if self.block_if_passive() {
                    return;
                }
                enum Ev {
                    Line(String),
                    Done(Option<String>),
                }
                let thr: Throttle<Ev> = Throttle::to_event_loop(move |batch: Vec<Ev>| {
                    let mut lines = Vec::new();
                    let mut done = None;
                    for ev in batch {
                        match ev {
                            Ev::Line(l) => lines.push(l),
                            Ev::Done(e) => done = Some(e),
                        }
                    }
                    if !lines.is_empty() {
                        deliver(Msg::MtrLines { gen, lines });
                    }
                    if let Some(error) = done {
                        deliver(Msg::MtrDone { gen, error });
                    }
                });
                let spec = Spec::new("mtr")
                    .args(["--raw", "-c", "5", "-i", "1", target.as_str()])
                    .fixture(format!("lookglass/mtr_raw_{target}.txt"));
                let mut err: Option<String> = None;
                self.mtr = Some(cz_runner::spawn(spec, move |ev| match ev {
                    Event::Line(l) => thr.push(Ev::Line(l)),
                    Event::Stderr(l) => {
                        if err.is_none() && !l.trim().is_empty() {
                            err = Some(tool_error("mtr", &l));
                        }
                    }
                    Event::Exit(code) => {
                        let e = if code == Some(0) { None } else { err.take().or(Some(format!("mtr exited {code:?}"))) };
                        thr.push(Ev::Done(e));
                    }
                    Event::Started { .. } => {}
                }));
            }
            Effect::StopMtr => {
                self.mtr = None;
            }
            Effect::StopAll => self.stop_all_jobs(),
            Effect::Tls { gen, target } => {
                if self.block_if_passive() {
                    return;
                }
                self.tls(gen, &target);
            }
            Effect::Publish(targets) => {
                if let Err(e) = self.hub.push_many(targets) {
                    self.model.toast = format!("Hub: {e}");
                }
            }
            Effect::Save { name, json } => {
                let r = cz_kit::system::captures_dir("lookglass")
                    .and_then(|d| {
                        let p = d.join(&name);
                        std::fs::write(&p, json).map(|_| p)
                    })
                    .map(|p| p.display().to_string())
                    .map_err(|e| e.to_string());
                self.model.apply(Msg::Saved(r));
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
                self.stop_all_jobs();
                cz_kit::system::set_background_active(false);
                cz_kit::shutdown::quit();
            }
        }
    }

    fn tls(&mut self, gen: u64, target: &str) {
        let is_ip = target.parse::<std::net::IpAddr>().is_ok();
        let hostport = if target.contains(':') { format!("[{target}]:443") } else { format!("{target}:443") };
        let url_host = if target.contains(':') { format!("[{target}]") } else { target.to_string() };
        let curl = Spec::new("curl")
            .args(["-sSIL", "--max-time", "8", "--max-redirs", "5", &format!("https://{url_host}/")])
            .fixture(format!("lookglass/curl_head_{target}.txt"));
        self.jobs.push(cz_runner::collect(curl, move |c| {
            let chain = parse::parse_curl_head(&c.stdout);
            let error = (!c.ok()).then(|| failure("curl", &c));
            if chain.is_empty() && error.is_none() {
                post(Msg::TlsPartFailed { gen, error: "curl: no response".into() });
            } else {
                post(Msg::Http { gen, chain, error });
            }
        }));
        let mut brief = Spec::new("timeout").args(["8", "openssl", "s_client", "-brief", "-connect", &hostport]);
        if !is_ip {
            brief = brief.args(["-servername", target]);
        }
        let brief = brief.fixture(format!("lookglass/openssl_{target}.txt"));
        self.jobs.push(cz_runner::collect(brief, move |c| {
            // -brief reports on stderr.
            let text = format!("{}\n{}", c.stdout, c.stderr);
            if text.contains("Protocol version") {
                post(Msg::TlsSession { gen, text });
            } else {
                post(Msg::TlsPartFailed { gen, error: failure("openssl", &c) });
            }
        }));
        let sni = if is_ip { String::new() } else { format!(" -servername {}", cz_runner::job::shell_quote(target)) };
        let script = format!(
            "timeout 8 openssl s_client -connect {}{sni} </dev/null 2>/dev/null | openssl x509 -noout -subject -issuer -dates -ext subjectAltName",
            cz_runner::job::shell_quote(&hostport)
        );
        let x509 = Spec::new("sh").args(["-c", &script]).fixture(format!("lookglass/openssl_x509_{target}.txt"));
        self.jobs.push(cz_runner::collect(x509, move |c| {
            if c.stdout.contains("notAfter=") {
                post(Msg::X509 { gen, text: c.stdout });
            } else {
                post(Msg::TlsPartFailed { gen, error: "x509: no certificate".into() });
            }
        }));
    }
}

/// One short line describing why a tool produced nothing.
fn failure(tool: &str, c: &Collected) -> String {
    let line = c.stderr.lines().chain(c.stdout.lines()).find(|l| !l.trim().is_empty()).unwrap_or("");
    if line.is_empty() {
        return match c.code {
            Some(127) | None => format!("{tool}: not installed?"),
            Some(n) => format!("{tool}: exit {n}"),
        };
    }
    tool_error(tool, line)
}

fn tool_error(tool: &str, line: &str) -> String {
    if line.starts_with("cz-runner: fixture") || line.starts_with("cz-runner: no fixture") {
        return format!("{tool}: no fixture");
    }
    if line.contains("No such file or directory") && line.starts_with("cz-runner") {
        return format!("{tool}: not installed");
    }
    let l = line.trim().trim_start_matches(&format!("{tool}: ")).to_string();
    format!("{tool}: {l}")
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

        let lan = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok().and_then(|t| state::lan_resolver(&t)));
        let mut model = Model::new(state::resolvers(lan), cz_kit::system::passive_enabled(), cz_hub::time::now_unix());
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
                jobs: Vec::new(),
                mtr: None,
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

    /// Start querying `target` (from the command line or a test).
    pub fn query(&self, target: &str) {
        with(|i| {
            i.sync_passive();
            let mut out = Vec::new();
            i.model.input_accepted(target, &mut out);
            i.run(out);
            i.render();
        });
    }

    /// Read the model (tests).
    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }

    /// Re-read Passive, active interface IPv4, and the clock; re-render on change.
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
            if i.sync_passive() {
                i.render();
            }
            i.sync_background();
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

pub fn run(target: Option<String>) -> Result<(), slint::PlatformError> {
    cz_kit::init_backend_env();
    cz_kit::shutdown::install();
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    let app = App::new()?;
    let posture = slint::Timer::default();
    posture.start(slint::TimerMode::Repeated, Duration::from_secs(1), App::tick);
    if let Some(t) = target {
        let w = app.ui.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if w.upgrade().is_some() {
                with(|i| {
                    i.sync_passive();
                    let mut out = Vec::new();
                    i.model.input_accepted(&t, &mut out);
                    i.run(out);
                    i.render();
                });
            }
        });
    }
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
