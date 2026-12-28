pub mod backend;
pub mod proto;
pub mod region;
pub mod state;

use std::cell::RefCell;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use backend::{MeshBackend, MeshEvent, MeshtasticTcp};
use cz_cap::gpsd::{ConstellationSummary, FixMode, GnssFix};
use cz_cap::{
    app_hidden, atomic_write_private, check_preflight, finish_links, hardware_key, loot,
    ExpectedHardware, GnssLink, LinkEvent, LootDir, MeshStage0, PreflightCheck, Worker,
};
use cz_kit::keys::{self, KeyCtx};
use cz_runner::handoff::{self, find_executable, TermJob};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use state::{ChatMessage, Effect, MeshNode, Model, TITLE};

slint::include_modules!();

#[derive(Serialize)]
pub struct MeshStatus {
    pub ok: bool,
    pub mock: bool,
    pub daemon_reachable: bool,
    pub stage: MeshStage0,
    pub hardware: String,
    pub message: String,
}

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

pub fn cli(args: &[String]) -> Option<i32> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("Usage:\n  cz-deck --mesh [--mock]\n  cz-deck --mesh --status [--json] [--mock]\n  cz-deck --mesh --region [--json]");
        return Some(0);
    }
    if args.iter().any(|a| a == "--region") {
        let addr = MeshtasticTcp::default().addr();
        let read = region::read(addr, &region::Timing::default());
        if args.iter().any(|a| a == "--json") {
            let out = match &read {
                Ok(code) => serde_json::json!({
                    "ok": true, "code": code, "region": region::name(*code)
                }),
                Err(why) => serde_json::json!({ "ok": false, "error": why }),
            };
            println!("{out}");
        } else {
            match &read {
                Ok(code) => println!("{}", region::name(*code)),
                Err(why) => eprintln!("{why}"),
            }
        }
        return Some(i32::from(read.is_err()));
    }
    if args.iter().any(|a| a == "--status") {
        let mock = args.iter().any(|a| a == "--mock") || mock_enabled();
        let chk = check_preflight(ExpectedHardware::MeshtasticDaemon, mock);
        let st = MeshStatus {
            ok: chk.ready,
            mock,
            daemon_reachable: chk.ready,
            stage: chk.mesh_stage,
            hardware: chk.expected,
            message: chk.detected,
        };
        if args.iter().any(|a| a == "--json") {
            println!("{}", serde_json::to_string_pretty(&st).unwrap());
        } else {
            println!("{}", st.message);
        }
        return Some(i32::from(!st.ok));
    }
    None
}

fn seed_demo(model: &mut Model) {
    model.region = Some(1);
    model.my_fix = Some(GnssFix {
        mode: FixMode::Fix3D,
        lat: Some(37.7749),
        lon: Some(-122.4194),
        alt_m: Some(15.0),
        speed_mps: Some(0.0),
        utc_time: None,
        epoch_secs: None,
        epoch_ms: None,
        hdop: Some(1.0),
        sats_used: 9,
        sats_visible: 12,
        constellations: ConstellationSummary::default(),
    });
    model.messages.clear();
    model.push_message(ChatMessage {
        sender: "KALI-2".into(),
        body: "Ridge relay online, battery 88%".into(),
        age: "2m".into(),
        mine: false,
    });
    model.push_message(ChatMessage {
        sender: "OPS-1".into(),
        body: "Copy that, standing by on LongFast".into(),
        age: "5m".into(),
        mine: false,
    });
    model.push_message(ChatMessage {
        sender: "You".into(),
        body: "Check-in: Field deck ready".into(),
        age: "9m".into(),
        mine: true,
    });
    model.set_nodes(vec![
        MeshNode {
            num: 0x1122_3344,
            short_name: "KALI-2".into(),
            long_name: "Relay Ridge".into(),
            snr: 7.5,
            rssi: -76,
            hops: 0,
            age_label: "1m ago".into(),
            lat: Some(37.7839),
            lon: Some(-122.4094),
        },
        MeshNode {
            num: 0x5566_7788,
            short_name: "OPS-1".into(),
            long_name: "Base Camp".into(),
            snr: 1.5,
            rssi: -94,
            hops: 1,
            age_label: "4m ago".into(),
            lat: Some(37.7680),
            lon: Some(-122.4290),
        },
        MeshNode {
            num: 0x99AA_BBCC,
            short_name: "SCOUT".into(),
            long_name: "Mobile Unit".into(),
            snr: -4.5,
            rssi: -112,
            hops: 2,
            age_label: "12m ago".into(),
            lat: None,
            lon: None,
        },
    ]);
    model.pipe.forwarded = 2;
    model.pipe.rate_limited = 1;
}

pub fn save_mesh_loot(model: &Model) -> Result<(std::path::PathBuf, LootDir), String> {
    let dir = loot::resolve(state::APP).map_err(|e| e.to_string())?;
    let ts = format!("{}Z", cz_cap::gpsd::utc_hms_now());
    let filename = format!("mesh_{}.jsonl", ts.replace(':', ""));
    let jsonl = model.build_loot_jsonl(&ts);
    let path =
        atomic_write_private(&dir.path, &filename, jsonl.as_bytes()).map_err(|e| e.to_string())?;
    Ok((path, dir))
}

/// The one connection to the service, which serves one client.
static WORKER: Worker = Worker::new();
static PIPE: Mutex<Option<Child>> = Mutex::new(None);

/// The position stream. It is separate from the mesh worker, because it stops while nobody looks
/// and the chat does not.
static GPS: Mutex<Option<GnssLink>> = Mutex::new(None);

fn close_gps() {
    let link = GPS.lock().ok().and_then(|mut g| g.take());
    drop(link);
}

#[derive(Deserialize)]
struct PipeStateFile {
    #[serde(default)]
    sent_count: u64,
    #[serde(default)]
    dropped_count: u64,
}

fn stop_pipe_child() {
    let child = PIPE.lock().ok().and_then(|mut g| g.take());
    if let Some(mut c) = child {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// `cz-cap` asks for the password itself. The terminal closes with its program, so it waits.
const SETUP: &str = "sudo /usr/bin/cz-cap setup meshtastic && echo Done. || echo Setup failed.; \
    echo Press Enter to close.; read -r _";

fn open_setup() -> Result<(), String> {
    if cz_kit::system::passive_enabled() {
        return Err("Locked by Passive".into());
    }
    if !cz_cap::network_online() {
        return Err("Connect Wi-Fi first".into());
    }
    let term = find_executable(
        "CZ_MESH_TERM_BIN",
        &["/usr/bin/cz-term", "/usr/bin/cz-flipper-term"],
        "cz-term",
    )
    .ok_or("cz-term not installed")?;
    let job = TermJob {
        app: "cz-mesh",
        file: "mesh-setup",
        title: "Mesh Setup",
        argv: &["/bin/sh", "-c", SETUP],
    };
    handoff::open_in_term(&term, &job).map(|_| ())
}

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    backend: Arc<dyn MeshBackend>,
    tick: slint::Timer,
    hide_timer: slint::Timer,
    ticks: u32,
    toast_timer: slint::Timer,
    shown_toast: String,
    listening: bool,
    hidden: bool,
    /// Counts the links, so that an event of an earlier link is not taken for a new one.
    gps_no: u32,
    /// What the last failed GNSS check depended on.
    gps_key: Option<String>,
    /// Setup was opened: look for what it installs.
    setup_open: bool,
    /// A check, or the start of the service, is on its way.
    checking: bool,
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
        self.listening = false;
        self.stop_gps();
        WORKER.stop();
    }

    fn stop_gps(&mut self) {
        self.gps_no = self.gps_no.wrapping_add(1);
        self.gps_key = None;
        close_gps();
        if !self.model.demo {
            self.model.my_fix = None;
        }
    }

    /// Streams the position while the receiver is free. Without one the chat works as before.
    fn start_gps(&mut self) {
        self.stop_gps();
        let no = self.gps_no;
        let link = GnssLink::start(state::APP, ExpectedHardware::GnssUart, move |ev| {
            let _ = slint::invoke_from_event_loop(move || {
                with(|i| {
                    if i.gps_no != no {
                        return;
                    }
                    match ev {
                        LinkEvent::Check(check) if check.ready => {}
                        LinkEvent::Check(check) => {
                            i.model.logs.push_back(format!("GPS: {}", check.detected));
                            i.gps_key = Some(hardware_key());
                        }
                        LinkEvent::Update { fix, .. } => i.model.set_fix(fix),
                        LinkEvent::Lost => i.model.my_fix = None,
                        LinkEvent::RailRestored => {
                            i.model.logs.push_back("Cap power restored".into());
                        }
                    }
                    i.render();
                });
            });
        });
        if let Ok(mut g) = GPS.lock() {
            *g = Some(link);
        }
    }

    fn sync_hidden(&mut self) -> bool {
        if !self.listening {
            return false;
        }
        let hidden = app_hidden();
        if hidden != self.hidden {
            self.hidden = hidden;
            if hidden {
                self.stop_gps();
            } else {
                self.start_gps();
                self.render();
            }
        }
        hidden
    }

    fn on_tick(&mut self) {
        self.ticks = self.ticks.wrapping_add(1);
        self.model.passive = cz_kit::system::passive_enabled();
        self.model.loot = loot::resolve(state::APP).ok();
        if self.listening {
            let hidden = self.sync_hidden();
            if !hidden
                && self.ticks.is_multiple_of(3)
                && self.gps_key.as_ref().is_some_and(|k| *k != hardware_key())
            {
                self.start_gps();
            }
            self.refresh_pipe_state();
        }
        if self.setup_open
            && cz_cap::meshtasticd_bin().is_some()
            && cz_cap::meshtasticd_configured()
        {
            self.setup_open = false;
            self.run_effects(vec![Effect::RetryPreflight]);
        }
        self.render();
    }

    fn stop_pipe(&mut self) {
        stop_pipe_child();
        self.model.pipe.enabled = false;
    }

    fn refresh_pipe_state(&mut self) {
        if let Ok(mut pipe) = PIPE.lock() {
            if let Some(child) = pipe.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    *pipe = None;
                    self.model.pipe.enabled = false;
                }
            }
        }
        let path = cz_cap::user_runtime_dir().join("cz-mesh-pipe.state.json");
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(st) = serde_json::from_str::<PipeStateFile>(&raw) {
                self.model.pipe.forwarded = st.sent_count;
                self.model.pipe.rate_limited = st.dropped_count;
            }
        }
    }

    fn start_listener(&mut self) {
        self.stop_worker();
        if self.model.demo {
            seed_demo(&mut self.model);
            return;
        }
        self.listening = true;
        let backend = Arc::clone(&self.backend);
        WORKER.start(move |stop| {
            backend.listen(stop, &|ev| {
                let _ = slint::invoke_from_event_loop(move || {
                    with(|i| {
                        match ev {
                            MeshEvent::Message(msg) => i.model.push_message(msg),
                            MeshEvent::Region(code) => i.model.region = Some(code),
                            MeshEvent::Node(node) => {
                                if let Some(pos) =
                                    i.model.nodes.iter().position(|n| n.num == node.num)
                                {
                                    i.model.nodes[pos] = node;
                                } else {
                                    i.model.nodes.push(node);
                                    i.model.node_nav.set_len(i.model.nodes.len());
                                }
                            }
                        }
                        i.render();
                    });
                });
            });
        });
        self.hidden = app_hidden();
        if !self.hidden {
            self.start_gps();
        }
    }

    fn run_effects(&mut self, effects: Vec<Effect>) {
        for eff in effects {
            match eff {
                Effect::Quit => {
                    self.stop_worker();
                    self.stop_pipe();
                    cz_kit::shutdown::quit();
                }
                Effect::RetryPreflight => {
                    let demo = mock_enabled();
                    if demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some() {
                        let chk = check_preflight(ExpectedHardware::MeshtasticDaemon, demo);
                        self.model.set_preflight(chk);
                        if self.model.preflight.ready {
                            self.start_listener();
                        }
                    } else {
                        self.model.toast = "Checking mesh..".into();
                        if self.checking {
                            continue;
                        }
                        self.checking = true;
                        thread::spawn(move || {
                            let chk = check_preflight(ExpectedHardware::MeshtasticDaemon, false);
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    i.checking = false;
                                    i.model.set_preflight(chk);
                                    // A region change starts the chat again itself.
                                    if i.model.preflight.ready && i.model.region_busy.is_none() {
                                        i.start_listener();
                                    }
                                    i.render();
                                });
                            });
                        });
                    }
                }
                Effect::StartService => {
                    if cz_kit::system::passive_enabled() {
                        self.model.passive = true;
                        self.model.toast = "Locked by Passive".into();
                    } else {
                        self.model.toast = "Starting mesh..".into();
                        if self.checking {
                            continue;
                        }
                        self.checking = true;
                        thread::spawn(move || {
                            let started = Command::new("sudo")
                                .args(["-n", "/usr/bin/systemctl", "start", "meshtasticd.service"])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status()
                                .is_ok_and(|s| s.success());
                            let mut chk =
                                check_preflight(ExpectedHardware::MeshtasticDaemon, false);
                            if started && !chk.ready {
                                for attempt in 0..20 {
                                    thread::sleep(Duration::from_millis(450));
                                    chk =
                                        check_preflight(ExpectedHardware::MeshtasticDaemon, false);
                                    if chk.ready {
                                        break;
                                    }
                                    if attempt >= 3 {
                                        let active = Command::new("/usr/bin/systemctl")
                                            .args(["is-active", "--quiet", "meshtasticd.service"])
                                            .stdin(Stdio::null())
                                            .stdout(Stdio::null())
                                            .stderr(Stdio::null())
                                            .status()
                                            .is_ok_and(|s| s.success());
                                        if !active {
                                            break;
                                        }
                                    }
                                }
                            }
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    i.checking = false;
                                    i.model.set_preflight(chk);
                                    if i.model.preflight.ready {
                                        i.start_listener();
                                        i.model.toast = "meshtasticd started".into();
                                    } else {
                                        i.model.toast = "Service start failed".into();
                                    }
                                    i.render();
                                });
                            });
                        });
                    }
                }
                Effect::OpenSetup => match open_setup() {
                    Ok(()) => {
                        self.setup_open = true;
                        self.model.toast = "Opening setup..".into();
                    }
                    Err(why) => {
                        self.model.toast.clone_from(&why);
                        self.model.logs.push_back(why);
                    }
                },
                Effect::EnterDemo => {
                    self.model.demo = true;
                    self.start_listener();
                }
                Effect::SendText(text) => {
                    if self.model.demo {
                        self.model.toast = "Sent (demo)".into();
                    } else if cz_kit::system::passive_enabled() {
                        self.model.passive = true;
                        self.model.toast = "Locked by Passive".into();
                    } else {
                        self.model.toast = "Sending..".into();
                        let id = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs() as u32)
                            .unwrap_or(1);
                        let backend = Arc::clone(&self.backend);
                        thread::spawn(move || {
                            let res = backend.send_broadcast_text(&text, id);
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    match res {
                                        Ok(()) => i.model.toast = "Sent!".into(),
                                        Err(e) => {
                                            i.model.toast = "Send failed".into();
                                            i.model.logs.push_back(e);
                                        }
                                    }
                                    i.render();
                                });
                            });
                        });
                    }
                }
                Effect::SetRegion(to) => {
                    if self.model.demo {
                        self.model.region_done(Ok(to.code));
                        continue;
                    }
                    // The service serves one client: the chat stops and comes back after.
                    self.stop_worker();
                    let backend = Arc::clone(&self.backend);
                    WORKER.start(move |_| {
                        let res = backend.set_region(to.code);
                        let _ = slint::invoke_from_event_loop(move || {
                            with(|i| {
                                i.start_listener();
                                i.model.region_done(res);
                                i.render();
                            });
                        });
                    });
                }
                Effect::TogglePipe => {
                    if self.model.pipe.enabled {
                        self.stop_pipe();
                        self.model.toast = "Alerts paused".into();
                    } else if self.model.demo {
                        self.model.pipe.enabled = true;
                        self.model.toast = "Alerts ON (demo)".into();
                    } else if cz_kit::system::passive_enabled() {
                        self.model.passive = true;
                        self.model.toast = "Locked by Passive".into();
                    } else {
                        match Command::new("/usr/bin/cz-mesh-pipe")
                            .arg("--daemon")
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            Ok(child) => {
                                if let Ok(mut pipe) = PIPE.lock() {
                                    *pipe = Some(child);
                                }
                                self.model.pipe.enabled = true;
                                self.model.toast = "Alerts ON".into();
                            }
                            Err(e) => {
                                self.model.toast = "Pipe failed".into();
                                self.model.logs.push_back(e.to_string());
                            }
                        }
                    }
                }
                Effect::SendTestAlert => {
                    if self.model.demo {
                        self.model.pipe.forwarded += 1;
                        self.model.toast = "Test alert sent".into();
                    } else if cz_kit::system::passive_enabled() {
                        self.model.passive = true;
                        self.model.toast = "Locked by Passive".into();
                    } else {
                        self.model.toast = "Sending alert..".into();
                        thread::spawn(move || {
                            let ok = Command::new("/usr/bin/cz-mesh-pipe")
                                .args(["--send", "Test alert from CardputerZero"])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status()
                                .is_ok_and(|s| s.success());
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    if ok {
                                        i.model.pipe.forwarded += 1;
                                        i.model.toast = "Test alert sent".into();
                                    } else {
                                        i.model.pipe.rate_limited += 1;
                                        i.model.toast = "Alert blocked".into();
                                    }
                                    i.render();
                                });
                            });
                        });
                    }
                }
                Effect::OpenInput => {
                    if cz_kit::system::has_host_keyboard() {
                        let _ = thread::Builder::new().name("cz-kbd".into()).spawn(|| {
                            let res = cz_kit::system::request_host_keyboard("Message", "");
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    match res {
                                        Ok(Some(text)) => {
                                            let eff = i.model.on_input_accepted(text);
                                            i.run_effects(eff);
                                        }
                                        Ok(None) => {
                                            i.model.stack.pop();
                                        }
                                        Err(_) => {
                                            if let Some(ui) = i.ui.upgrade() {
                                                let c = ui.global::<DeckChrome>();
                                                c.set_input_prompt("Msg>".into());
                                                c.set_input_text("".into());
                                                c.set_input_active(true);
                                            }
                                        }
                                    }
                                    i.render();
                                });
                            });
                        });
                    } else if let Some(ui) = self.ui.upgrade() {
                        let c = ui.global::<DeckChrome>();
                        c.set_input_prompt("Msg>".into());
                        c.set_input_text("".into());
                        c.set_input_active(true);
                    }
                }
                Effect::SaveLoot => match save_mesh_loot(&self.model) {
                    Ok((path, dir)) => {
                        self.model.toast = dir.mode.saved().into();
                        self.model.loot = Some(dir);
                        self.model.logs.push_back(format!("saved {}", path.display()));
                    }
                    Err(e) => {
                        self.model.toast = "Save failed".into();
                        self.model.logs.push_back(e);
                    }
                },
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
        let passive = cz_kit::system::passive_enabled();
        let sync_preflight = demo || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some();
        let preflight = if sync_preflight {
            check_preflight(ExpectedHardware::MeshtasticDaemon, demo)
        } else {
            PreflightCheck::checking(ExpectedHardware::MeshtasticDaemon)
        };
        let ready = preflight.ready;
        let backend: Arc<dyn MeshBackend> = Arc::new(MeshtasticTcp::default());
        let mut model = Model::new(demo, passive, preflight);
        model.pipe.backend_name = backend.name().into();
        model.pipe.host = backend.endpoint();

        INNER.with(|c| {
            *c.borrow_mut() = Some(Inner {
                ui: ui.as_weak(),
                model,
                backend,
                tick: slint::Timer::default(),
                hide_timer: slint::Timer::default(),
                ticks: 0,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                listening: false,
                hidden: app_hidden(),
                gps_no: 0,
                gps_key: None,
                setup_open: false,
                checking: false,
            });
        });

        chrome.on_input_accepted(|text| {
            with(|i| {
                if let Some(ui) = i.ui.upgrade() {
                    ui.global::<DeckChrome>().set_input_active(false);
                }
                let eff = i.model.on_input_accepted(text.to_string());
                i.run_effects(eff);
                i.render();
            });
        });
        chrome.on_input_cancelled(|| {
            with(|i| {
                if let Some(ui) = i.ui.upgrade() {
                    ui.global::<DeckChrome>().set_input_active(false);
                }
                i.model.stack.pop();
                i.render();
            });
        });
        chrome.on_deck_key(|text, ctrl, _shift, input_focused| {
            let ctx = KeyCtx {
                input_focused,
                search_view: false,
            };
            let Some(key) = keys::map(&text, ctrl, ctx) else {
                return false;
            };
            with(|i| {
                i.model.passive = cz_kit::system::passive_enabled();
                let eff = i.model.on_key(key);
                i.run_effects(eff);
                i.render();
                true
            })
            .unwrap_or(false)
        });

        with(|i| {
            if ready {
                i.start_listener();
            } else if !sync_preflight {
                i.run_effects(vec![Effect::RetryPreflight]);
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
        with(|i| {
            i.stop_worker();
            i.stop_pipe();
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
        close_gps();
        // The connection holds nothing, so it ends with the app.
        WORKER.stop();
        stop_pipe_child();
        finish_links();
        cz_cap::emergency_teardown();
    });
    // Removes the setup script.
    cz_kit::shutdown::on_exit(cz_runner::shutdown);
    let app = App::new()?;
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
