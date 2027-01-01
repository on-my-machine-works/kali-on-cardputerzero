pub mod backend;
pub mod history;
pub mod region;
pub mod state;

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use backend::{MeshBackend, MeshEvent, MeshtasticTcp, Outbox, Outgoing};
use cz_cap::gpsd::{ConstellationSummary, FixMode, GnssFix};
use cz_cap::mesh::link::{self, LinkStatus};
use cz_cap::{
    app_hidden, atomic_write_private, check_preflight, finish_links, hardware_key, loot,
    BackgroundWork, ExpectedHardware, GnssLink, LinkEvent, LootDir, MeshStage0, PreflightCheck,
    StorageMode, Worker, EXIT_WAIT,
};
use cz_kit::keys::{self, KeyCtx};
use cz_runner::handoff::{self, find_executable, TermJob};
use history::{epoch_now, History, Store};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use state::{ChatMessage, Effect, MeshNode, Model, View, TITLE};

pub use cz_kit::window::*;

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
    model.nodes.clear();
    let now = model.now_s;
    let ago = |minutes: u64| now.saturating_sub(minutes * 60);
    for (id, from, minutes, body) in [
        (1, 0, 9, "Check-in: Field deck ready"),
        (2, 0x5566_7788, 5, "Copy that, standing by on LongFast"),
        (3, 0x1122_3344, 2, "Ridge relay online, battery 88%"),
    ] {
        model.push_message(ChatMessage {
            id,
            from,
            sender: String::new(),
            body: body.into(),
            epoch_s: ago(minutes),
            snr: (from != 0).then_some(5.5),
            hops: (from != 0).then_some(1),
            mine: from == 0,
        });
    }
    for node in [
        MeshNode {
            num: 0x1122_3344,
            short_name: "KALI-2".into(),
            long_name: "Relay Ridge".into(),
            snr: 7.5,
            rssi: -76,
            hops: 0,
            last_heard: ago(1),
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
            last_heard: ago(4),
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
            last_heard: ago(12),
            lat: None,
            lon: None,
        },
    ] {
        model.put_node(node);
    }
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

/// Reads and writes the history away from the screen: the SD card can take its time.
static KEEPER: Worker = Worker::new();
/// What is not in a file yet, for the end of the app.
static UNSAVED: Mutex<Option<History>> = Mutex::new(None);
/// What the vault has for sure.
static IN_VAULT: Mutex<Option<History>> = Mutex::new(None);
/// How long a change of the nodes waits. A chat message does not wait.
const NODES_SAVE_S: u32 = 30;
/// `cz-vault` can still be moving a file when the app sees that the vault is open.
const LOOK_AGAIN_S: u32 = 6;
/// How often the app looks whether it is seen. czctl freezes it soon after it is hidden, unless
/// it listens, and before that the GNSS receiver has to be off.
const WATCH_SEEN: Duration = Duration::from_millis(20);
const WATCH_HIDDEN: Duration = Duration::from_millis(250);

/// Brings `now` and the files together. Returns all that is known, or `None` on an error.
fn sync_history(now: &History) -> Option<History> {
    let mut in_vault = IN_VAULT.lock().unwrap_or_else(|e| e.into_inner());
    let mode = loot::current_mode();
    match Store::new().sync(mode, now, in_vault.as_ref()) {
        Ok(all) => {
            if mode != StorageMode::TmpfsFallback {
                *in_vault = Some(all.clone());
            }
            Some(all)
        }
        Err(e) => {
            eprintln!("mesh history: {e}");
            None
        }
    }
}

fn save_unsaved() {
    let left = UNSAVED.lock().ok().and_then(|mut g| g.take());
    if let Some(history) = left {
        sync_history(&history);
    }
}

fn finish_history() {
    KEEPER.finish(EXIT_WAIT);
    save_unsaved();
}

/// Two texts in one second need two numbers: the mesh drops a packet that it saw already.
fn packet_id() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| (d.as_millis() as u32).max(1))
}

/// The position stream. It is separate from the mesh worker, because it stops while nobody looks
/// and the chat does not.
static GPS: Mutex<Option<GnssLink>> = Mutex::new(None);

fn close_gps() {
    let link = GPS.lock().ok().and_then(|mut g| g.take());
    drop(link);
}

#[derive(Deserialize)]
struct PipeStateFile {
    #[serde(default, alias = "sent_count")]
    forwarded: u64,
    #[serde(default, alias = "dropped_count")]
    dropped: u64,
}

fn read_pipe_counters(path: &std::path::Path) -> Option<(u64, u64)> {
    let raw = link::read_owned_nofollow(path, 64 * 1024).ok()?;
    let st: PipeStateFile = serde_json::from_slice(&raw).ok()?;
    Some((st.forwarded, st.dropped))
}

/// Gives up the claim on the connection, for `cz-mesh-pipe`.
fn release_connection() {
    if let Ok(dir) = link::shared_dir() {
        let _ = LinkStatus::update(&dir, LinkStatus::release);
    }
}

fn mock_preflight() -> bool {
    mock_enabled() || std::env::var_os("CZ_MOCK_PREFLIGHT").is_some()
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
    outbox: Arc<Outbox>,
    /// The history of earlier starts is in the model. Before that, a save could lose it.
    history_ready: bool,
    chat_changed: bool,
    nodes_changed: bool,
    history_mode: Option<StorageMode>,
    look_again_at: Option<u32>,
    tick: slint::Timer,
    hide_timer: slint::Timer,
    ticks: u32,
    toast_timer: slint::Timer,
    shown_toast: String,
    listening: bool,
    hidden: bool,
    /// The chat goes on in the background, also while the service restarts for another region.
    background: Option<BackgroundWork>,
    unread: u32,
    /// Counts the links, so that an event of an earlier link is not taken for a new one.
    gps_no: u32,
    /// What the last failed GNSS check depended on.
    gps_key: Option<String>,
    /// Setup was opened: look for what it installs.
    setup_open: bool,
    /// A check, or the start of the service, is on its way.
    checking: bool,
    /// The number of the last check. The answer of an older one does not count.
    check_no: u32,
    input_from_compose: bool,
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
        self.model.now_s = epoch_now();
        if self.listening && self.unread > 0 && self.chat_is_seen() {
            self.unread = 0;
            self.update_status(|s| s.unread = 0);
        }
        let screen = self.model.render();
        ui.apply_screen(&screen);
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

    fn load_history(&mut self) {
        if self.model.demo {
            return;
        }
        let now = self.model.history();
        KEEPER.start(move |_| {
            let all = sync_history(&now);
            let _ = slint::invoke_from_event_loop(move || {
                with(|i| {
                    if i.model.demo {
                        return;
                    }
                    if let Some(all) = all {
                        i.model.add_history(all);
                    }
                    i.history_ready = true;
                    // Something can have come in while the files were read.
                    if i.chat_changed || i.nodes_changed {
                        i.note_unsaved();
                    }
                    i.render();
                });
            });
        });
    }

    fn keep_history(&mut self) {
        if self.model.demo || !self.history_ready {
            return;
        }
        let mode = self.model.loot.as_ref().map(|l| l.mode);
        let opened =
            self.history_mode == Some(StorageMode::TmpfsFallback) && mode != self.history_mode;
        if mode.is_some() {
            self.history_mode = mode;
        }
        if opened {
            self.look_again_at = Some(self.ticks.wrapping_add(LOOK_AGAIN_S));
        }
        let again = self.look_again_at == Some(self.ticks);
        if again {
            self.look_again_at = None;
        }
        if opened || again {
            self.load_history();
        } else if self.chat_changed
            || (self.nodes_changed && self.ticks.is_multiple_of(NODES_SAVE_S))
        {
            self.chat_changed = false;
            self.nodes_changed = false;
            KEEPER.start(|_| save_unsaved());
        }
    }

    fn note_unsaved(&mut self) {
        if self.model.demo || !self.history_ready {
            return;
        }
        if let Ok(mut left) = UNSAVED.lock() {
            *left = Some(self.model.history());
        }
    }

    fn chat_is_seen(&self) -> bool {
        !self.hidden && matches!(self.model.view(), View::Chat | View::ChatDetail)
    }

    fn update_status(&self, change: impl FnOnce(&mut LinkStatus)) {
        let written = link::shared_dir().and_then(|dir| LinkStatus::update(&dir, change));
        if let Err(e) = written {
            eprintln!("mesh status: {e}");
        }
    }

    /// Brings in the texts that `cz-mesh-pipe` heard while this app was not there.
    fn take_kept_texts(&mut self) {
        let Ok(dir) = link::shared_dir() else {
            return;
        };
        let drained = link::drain_kept_with(&dir, |kept| -> Result<(), std::io::Error> {
            self.model.add_history(History::from_kept_texts(kept));
            self.chat_changed = true;
            self.note_unsaved();
            Ok(())
        });
        match drained {
            Ok(Ok(true)) => {
                self.unread = LinkStatus::read(&dir).unread;
            }
            Ok(Ok(false)) => {}
            Ok(Err(e)) | Err(e) => eprintln!("mesh inbox: {e}"),
        }
    }

    fn on_mesh(&mut self, ev: MeshEvent) {
        match ev {
            MeshEvent::Message(msg) => {
                let (id, incoming) = (msg.id, !msg.mine && msg.from != self.model.my_num);
                if self.model.push_message(msg) && incoming && !self.chat_is_seen() {
                    self.update_status(|s| s.count(id));
                    self.unread = self.unread.saturating_add(1);
                }
                self.chat_changed = true;
            }
            MeshEvent::Node(node) => {
                self.model.put_node(node);
                self.nodes_changed = true;
            }
            MeshEvent::MyNode(num) => self.model.my_num = num,
            MeshEvent::Region(code) => self.model.region = Some(code),
            MeshEvent::Sent(out, result) => {
                self.chat_changed |= result.is_ok();
                self.model.text_sent(out, result);
            }
            MeshEvent::Forwarded(text) => {
                let logs = &mut self.model.logs;
                logs.push_back(format!("sent for cz-mesh-pipe: {text}"));
                // A script can send for days while the app is in the background.
                logs.drain(..logs.len().saturating_sub(64));
            }
        }
        self.note_unsaved();
    }

    fn stop_worker(&mut self) {
        self.listening = false;
        self.stop_gps();
        WORKER.stop();
    }

    /// Stops for good: czctl may freeze the app, and another program may connect.
    fn leave_mesh(&mut self) {
        self.stop_worker();
        self.background = None;
        if !self.model.demo {
            release_connection();
        }
    }

    fn service_stopped(&mut self, check: PreflightCheck) {
        self.model.service_stopped(check);
        if self.model.preflight.ready {
            self.start_listener();
            return;
        }
        self.leave_mesh();
        self.unread = 0;
        if let Ok(dir) = link::shared_dir() {
            LinkStatus::remove(&dir);
        }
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
                self.hide_timer.set_interval(WATCH_HIDDEN);
            } else {
                self.hide_timer.set_interval(WATCH_SEEN);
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
        self.keep_history();
        if self.listening {
            let hidden = self.sync_hidden();
            if !hidden
                && self.ticks.is_multiple_of(3)
                && self.gps_key.as_ref().is_some_and(|k| *k != hardware_key())
            {
                self.start_gps();
            }
            self.refresh_pipe_state();
            self.take_kept_texts();
        }
        if self.setup_open
            && cz_cap::meshtasticd_bin().is_some()
            && cz_cap::meshtasticd_configured()
        {
            self.setup_open = false;
            self.run_effects(vec![Effect::RetryPreflight]);
        }
        if !self.hidden {
            self.render();
        }
    }

    fn next_check(&mut self) -> u32 {
        self.check_no = self.check_no.wrapping_add(1);
        self.check_no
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
        if let Some((forwarded, dropped)) = read_pipe_counters(&path) {
            self.model.pipe.forwarded = forwarded;
            self.model.pipe.rate_limited = dropped;
        }
    }

    fn start_listener(&mut self) {
        self.stop_worker();
        if self.model.demo {
            seed_demo(&mut self.model);
            return;
        }
        self.listening = true;
        self.background.get_or_insert_with(BackgroundWork::start);
        self.update_status(LinkStatus::claim);
        self.unread = link::shared_dir().map_or(0, |dir| LinkStatus::read(&dir).unread);
        self.take_kept_texts();
        let backend = Arc::clone(&self.backend);
        let outbox = Arc::clone(&self.outbox);
        WORKER.start(move |stop| {
            backend.listen(stop, &outbox, &|ev| {
                let _ = slint::invoke_from_event_loop(move || {
                    with(|i| {
                        i.on_mesh(ev);
                        if !i.hidden {
                            i.render();
                        }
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
                    self.leave_mesh();
                    self.stop_pipe();
                    cz_kit::shutdown::quit();
                }
                Effect::RetryPreflight => {
                    if mock_preflight() {
                        let chk =
                            check_preflight(ExpectedHardware::MeshtasticDaemon, mock_enabled());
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
                        let no = self.next_check();
                        thread::spawn(move || {
                            let chk = check_preflight(ExpectedHardware::MeshtasticDaemon, false);
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    // The service was stopped since.
                                    if i.check_no != no {
                                        return;
                                    }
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
                                        if i.model.region_busy.is_none() {
                                            i.start_listener();
                                        }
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
                Effect::StopService => {
                    self.stop_pipe();
                    self.stop_worker();
                    if mock_preflight() {
                        let chk =
                            check_preflight(ExpectedHardware::MeshtasticDaemon, mock_enabled());
                        self.service_stopped(chk);
                        continue;
                    }
                    self.checking = true;
                    let no = self.next_check();
                    // In its own group, so that it goes on when the app is closed at once.
                    let command = Command::new("sudo")
                        .args(["-n", "/usr/bin/systemctl", "stop", "meshtasticd.service"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .process_group(0)
                        .spawn();
                    thread::spawn(move || {
                        let _ = command.and_then(|mut c| c.wait());
                        let chk = check_preflight(ExpectedHardware::MeshtasticDaemon, false);
                        let _ = slint::invoke_from_event_loop(move || {
                            with(|i| {
                                if i.check_no != no {
                                    return;
                                }
                                i.checking = false;
                                i.service_stopped(chk);
                                i.render();
                            });
                        });
                    });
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
                    let out = Outgoing {
                        id: packet_id(),
                        text,
                    };
                    if self.model.demo {
                        self.model.text_sent(out, Ok(()));
                        self.model.toast = "Sent (demo)".into();
                    } else if cz_kit::system::passive_enabled() {
                        self.model.passive = true;
                        self.model.toast = "Locked by Passive".into();
                    } else if self.listening {
                        self.model.toast = "Sending..".into();
                        self.outbox.push(out);
                    } else {
                        self.model
                            .text_sent(out, Err("Not connected to the mesh".into()));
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
                    self.input_from_compose = true;
                    if cz_kit::system::has_host_keyboard() {
                        let _ = thread::Builder::new().name("cz-kbd".into()).spawn(|| {
                            let res = cz_kit::system::request_host_keyboard("Message", "");
                            let _ = slint::invoke_from_event_loop(move || {
                                with(|i| {
                                    match res {
                                        Ok(Some(text)) => {
                                            i.input_from_compose = false;
                                            let eff = i.model.on_input_accepted(text);
                                            i.run_effects(eff);
                                        }
                                        Ok(None) => {
                                            i.input_from_compose = false;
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
                Effect::FocusInlineInput { prompt, initial } => {
                    self.input_from_compose = false;
                    if let Some(ui) = self.ui.upgrade() {
                        let c = ui.global::<DeckChrome>();
                        c.set_input_prompt(prompt.into());
                        c.set_input_text(initial.into());
                        c.set_input_active(true);
                    }
                }
                Effect::SaveLoot => match save_mesh_loot(&self.model) {
                    Ok((path, dir)) => {
                        self.model.toast = dir.mode.saved().into();
                        self.model.loot = Some(dir);
                        self.model
                            .logs
                            .push_back(format!("saved {}", path.display()));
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
        let sync_preflight = mock_preflight();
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
                outbox: Arc::default(),
                history_ready: false,
                chat_changed: false,
                nodes_changed: false,
                history_mode: None,
                look_again_at: None,
                tick: slint::Timer::default(),
                hide_timer: slint::Timer::default(),
                ticks: 0,
                toast_timer: slint::Timer::default(),
                shown_toast: String::new(),
                listening: false,
                hidden: app_hidden(),
                background: None,
                unread: 0,
                gps_no: 0,
                gps_key: None,
                setup_open: false,
                checking: false,
                check_no: 0,
                input_from_compose: false,
            });
        });

        cz_kit::attach_recent!(ui, DeckChrome);
        chrome.on_input_accepted(|text| {
            with(|i| {
                i.input_from_compose = false;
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
                if std::mem::take(&mut i.input_from_compose) {
                    i.model.stack.pop();
                }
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
            i.load_history();
            if ready {
                i.start_listener();
            } else if !sync_preflight {
                i.run_effects(vec![Effect::RetryPreflight]);
            }
            i.hide_timer
                .start(slint::TimerMode::Repeated, WATCH_SEEN, || {
                    with(|i| {
                        i.sync_hidden();
                    });
                });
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
            i.leave_mesh();
            i.stop_pipe();
        });
        finish_history();
        WORKER.finish(EXIT_WAIT);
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
        WORKER.stop();
        finish_history();
        stop_pipe_child();
        // It removes its socket within one step. Nothing else waits for it.
        WORKER.finish(Duration::from_millis(400));
        release_connection();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn reads_forwarded_and_dropped_pipe_counters_and_refuses_symlinks() {
        let dir =
            std::env::temp_dir().join(format!("cz-mesh-pipe-counters-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let state_path = dir.join("cz-mesh-pipe.state.json");
        fs::write(
            &state_path,
            r#"{"enabled":true,"forwarded":9,"dropped":4,"last_message_digest":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}"#,
        )
        .unwrap();
        assert_eq!(read_pipe_counters(&state_path), Some((9, 4)));

        let legacy_path = dir.join("legacy.json");
        fs::write(&legacy_path, r#"{"sent_count":5,"dropped_count":2}"#).unwrap();
        assert_eq!(read_pipe_counters(&legacy_path), Some((5, 2)));

        let link_path = dir.join("link.json");
        symlink(&state_path, &link_path).unwrap();
        assert_eq!(read_pipe_counters(&link_path), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
