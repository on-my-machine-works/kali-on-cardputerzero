//! Field Camera connects the Slint window to the sensor, storage and audio workers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use cz_hub::Hub;
use cz_kit::audio::{AudioOutput, Outcome};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};

pub mod engine;
pub mod jack;
pub mod screen;
pub mod state;
pub mod store;
pub mod voice;

slint::include_modules!();

use engine::{Engine, Event, VIEW_H, VIEW_W};
use state::{Effect, Job, Key, Model, Msg, Storage, View, TICK_MS};
use store::Store;

const MIC: &str = "alsa_input.platform-sound.stereo-fallback";

struct Inner {
    ui: slint::Weak<AppWindow>,
    model: Model,
    hub: Hub,
    store: Option<Store>,
    engine: Option<Engine>,
    temps: HashMap<u32, PathBuf>,
    disk: mpsc::Sender<(Store, Task)>,
    recorder: Option<Recorder>,
    player: Option<Arc<AtomicU32>>,
    has_picture: bool,
    hidden: bool,
    ticks: u32,
}

struct Task {
    job: Job,
    tmp: Option<PathBuf>,
}

thread_local! {
    static INNER: RefCell<Option<Inner>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> Option<R> {
    INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn post(msg: Msg) {
    let _ = slint::invoke_from_event_loop(move || {
        with(|i| i.apply(msg));
    });
}

/// Where czctl and this app leave notes for each other (`cz/app_notes.rs` in czctl).
/// `dim` asks for a dim panel, `hidden` says nobody is looking.
fn note_for_czctl(name: &str) -> Option<PathBuf> {
    std::env::var_os("FLIPCTL_HOSTED")?;
    Some(
        PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?)
            .join(format!("{name}-{}", std::process::id())),
    )
}

struct Recorder {
    child: Child,
}

impl Recorder {
    fn start() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let mine = NEXT.fetch_add(1, Ordering::SeqCst) + 1;
        let exe = std::env::var_os("CZ_CAMERA_MIC").unwrap_or_else(|| "/usr/bin/pw-cat".into());
        let rate = voice::RATE.to_string();
        let mut command = Command::new(exe);
        command
            .args([
                "--record",
                "--raw",
                "--format",
                "s16",
                "--channels",
                "1",
                "--rate",
                &rate,
                "--target",
                MIC,
            ])
            .args([
                "-P",
                "{ node.dont-fallback = true node.dont-reconnect = true }",
                "-",
            ])
            .env_remove("PIPEWIRE_NODE") // czctl's, the speaker: it would win over --target
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        die_with_us(&mut command);
        let mut child = command.spawn()?;
        let mut sound = child.stdout.take().expect("piped");
        std::thread::Builder::new()
            .name("cz-mic".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                // The codec starts with a loud pop that takes 100 ms to fade.
                let _ = std::io::copy(
                    &mut (&mut sound).take(u64::from(voice::RATE) / 5 * 2),
                    &mut std::io::sink(),
                );
                loop {
                    let mut bytes = vec![0u8; voice::RATE as usize / 10 * 2];
                    let chunk = sound.read_exact(&mut bytes).ok().map(|()| samples(&bytes));
                    let ended = chunk.is_none();
                    let _ = slint::invoke_from_event_loop(move || {
                        // Sound still on its way from a dropped memo is not part of the next.
                        if NEXT.load(Ordering::SeqCst) == mine {
                            with(|i| i.recorder.is_some().then(|| i.apply(Msg::Sound(chunk))));
                        }
                    });
                    if ended {
                        return;
                    }
                }
            })?;
        Ok(Self { child })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| i16::from_le_bytes(b))
        .collect()
}

fn die_with_us(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: prctl is safe to call between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

fn start_player(pcm: &[i16]) -> std::io::Result<Arc<AtomicU32>> {
    // Not `current_exe`, whose path is gone when an update has replaced the file.
    let mut child = Command::new("/proc/self/exe")
        .arg("--camera-player")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let pid = Arc::new(AtomicU32::new(child.id()));
    let player = pid.clone();
    let notify = move |msg| {
        let owner = player.clone();
        let _ = slint::invoke_from_event_loop(move || {
            with(|i| {
                if i.player.as_ref().is_some_and(|p| Arc::ptr_eq(p, &owner)) {
                    i.apply(msg);
                }
            });
        });
    };
    let running = pid.clone();
    std::thread::Builder::new()
        .name("cz-player".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut pipe = child.stdin.take().expect("piped"); // open until the player ends
            let _ = pipe
                .write_all(&(bytes.len() as u32).to_le_bytes())
                .and_then(|()| pipe.write_all(&bytes));
            let mut outcome = Outcome::Failed;
            for line in BufReader::new(child.stdout.take().expect("piped"))
                .lines()
                .map_while(Result::ok)
            {
                let outputs = [AudioOutput::Headphones, AudioOutput::Speaker];
                if let Some(to) = outputs.into_iter().find(|to| to.label() == line) {
                    notify(Msg::Playing(to));
                } else if let Some((o, _)) = Outcome::ALL.iter().find(|(_, name)| *name == line) {
                    outcome = *o;
                }
            }
            running.store(0, Ordering::SeqCst);
            let _ = child.wait();
            notify(Msg::Played(outcome));
        })?;
    Ok(pid)
}

fn stop_player(pid: &AtomicU32) {
    let pid = pid.load(Ordering::SeqCst);
    if pid != 0 {
        // SAFETY: the thread that reaps the player clears the pid first.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    }
}

fn do_job(store: &Store, Task { job, tmp }: Task) {
    let text = |e: std::io::Error| e.to_string();
    post(match job {
        Job::Publish { id, base, side } => {
            let done = match tmp {
                Some(tmp) => store
                    .publish(&tmp, &base, &side)
                    .map(|(name, noted)| (name, noted.map_err(text))),
                None => Err(std::io::ErrorKind::NotFound.into()),
            };
            Msg::Published {
                id,
                done: done.map_err(text),
            }
        }
        Job::Change { base, change } => {
            let done = store.change(&base, change).map_err(text);
            Msg::Changed { base, done }
        }
        Job::Load { base } => Msg::Loaded {
            details: store.details(&base),
            base,
        },
        Job::Delete { base } => {
            let done = store.delete(&base).map_err(text);
            Msg::Deleted { base, done }
        }
        Job::List => {
            store.sweep(false);
            Msg::Listed(store.list())
        }
        Job::SaveVoice { base, pcm, replace } => {
            let done = store
                .save_voice(&base, &pcm, replace)
                .map(|()| voice::length(pcm.len()))
                .map_err(text);
            Msg::VoiceSaved { base, done }
        }
        Job::LoadVoice { base } => {
            let done = store.load_voice(&base).map_err(text);
            Msg::VoiceLoaded { base, done }
        }
        Job::DeleteVoice { base } => {
            let done = store.delete_voice(&base).map_err(text);
            Msg::VoiceDeleted { base, done }
        }
    });
}

/// What a signal handler thread must clean up, without the UI thread's help.
#[derive(Default)]
struct Exit {
    engine: u32,
    player: Option<Arc<AtomicU32>>,
    store: Option<Store>,
}

static EXIT: Mutex<Exit> = Mutex::new(Exit {
    engine: 0,
    player: None,
    store: None,
});

fn clean_up() {
    let Ok(mut exit) = EXIT.lock() else { return };
    if let Some(dim) = note_for_czctl("dim") {
        let _ = std::fs::remove_file(dim);
    }
    if let Some(player) = exit.player.take() {
        stop_player(&player);
        let until = Instant::now() + Duration::from_millis(250);
        while player.load(Ordering::SeqCst) != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        cz_hub::speaker::rest();
    }
    if exit.engine != 0 {
        // SAFETY: the pid is our own child's, and only `Engine::drop`, on the way out
        // or before another engine is named here, reaps it.
        unsafe { libc::kill(exit.engine as libc::pid_t, libc::SIGTERM) };
        // It deletes the photo it is writing first, and then stops the camera.
        let gone = format!("/proc/{}/fd", exit.engine);
        let until = Instant::now() + Duration::from_millis(100);
        while std::fs::read_dir(&gone).is_ok_and(|mut d| d.next().is_some())
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if let Some(store) = &exit.store {
        store.sweep(true);
    }
}

impl Inner {
    fn apply(&mut self, msg: Msg) {
        match &msg {
            Msg::Engine(Event::Frame(_)) if self.model.view == View::Live => self.copy_picture(),
            Msg::Engine(Event::Shown { .. }) => self.copy_picture(),
            Msg::Engine(Event::Lost { id, .. }) => drop(self.temps.remove(id)),
            Msg::Played(_) => {
                self.player = None;
                if let Ok(mut exit) = EXIT.lock() {
                    exit.player = None;
                }
                cz_kit::system::set_background_active(false);
            }
            _ => {}
        }
        let mut out = Vec::new();
        self.model.apply(msg, &mut out);
        self.run(out);
        self.render();
    }

    fn copy_picture(&mut self) {
        let (Some(ui), Some(engine)) = (self.ui.upgrade(), &self.engine) else {
            return;
        };
        let mut picture = SharedPixelBuffer::<Rgb8Pixel>::new(VIEW_W, VIEW_H);
        if engine.frames.copy(picture.make_mut_bytes()) {
            ui.set_picture(Image::from_rgb8(picture));
            self.has_picture = true;
        }
    }

    fn start_engine(&mut self) {
        let engine = Engine::start(|event| post(Msg::Engine(event)));
        if let Ok(mut exit) = EXIT.lock() {
            self.engine = None;
            exit.engine = engine.as_ref().map_or(0, Engine::pid);
        }
        match engine {
            Ok(engine) => self.engine = Some(engine),
            Err(e) => {
                eprintln!("cz-camera: cz-camera-engine: {e}");
                post(Msg::Engine(Event::Gone));
            }
        }
    }

    /// The flag says that the folder changed: a session started or ended.
    fn check_storage(&mut self) -> (Storage, bool) {
        let store = match Store::open() {
            Ok(store) => store,
            Err(e) => {
                self.store = None;
                if let Ok(mut exit) = EXIT.lock() {
                    exit.store = None;
                }
                let why = cz_kit::system::save_error("Storage", &e.to_string(), 34);
                return (Storage::Blocked(why), false);
            }
        };
        let moved = self
            .store
            .as_ref()
            .is_some_and(|current| !current.same_directory(&store));
        if moved || self.store.is_none() {
            if let Ok(mut exit) = EXIT.lock() {
                exit.store = Some(store.clone());
            }
            self.store = Some(store);
        }
        if cz_hub::vault::state() == cz_hub::vault::State::Open {
            (Storage::Vault, moved)
        } else {
            (Storage::Local, moved)
        }
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Engine(command) => self.tell(&command),
                Effect::Snap { id, verb } => {
                    let Some(tmp) = self.store.as_ref().map(Store::temp) else {
                        continue;
                    };
                    self.tell(&format!("snap {id} {verb} {}", tmp.display()));
                    self.temps.insert(id, tmp);
                }
                Effect::Open { id, base } => {
                    self.has_picture = false;
                    if let Some(path) = self.store.as_ref().map(|s| s.path(&base, "jpg")) {
                        self.tell(&format!("open {id} {}", path.display()));
                    }
                }
                Effect::Disk(job) => {
                    let tmp = match &job {
                        Job::Publish { id, .. } => self.temps.remove(id),
                        _ => None,
                    };
                    if let Some(store) = self.store.clone() {
                        let _ = self.disk.send((store, Task { job, tmp }));
                    }
                }
                Effect::Record(on) => {
                    self.recorder = None;
                    if on {
                        match Recorder::start() {
                            Ok(recorder) => self.recorder = Some(recorder),
                            Err(_) => post(Msg::Sound(None)),
                        }
                    }
                }
                Effect::Play(pcm) => {
                    if let Some(prev) = self.player.take() {
                        stop_player(&prev);
                    }
                    match start_player(&pcm) {
                        Ok(player) => {
                            if let Ok(mut exit) = EXIT.lock() {
                                exit.player = Some(player.clone());
                            }
                            cz_kit::system::set_background_active(true);
                            self.player = Some(player);
                        }
                        Err(_) => post(Msg::Played(Outcome::Failed)),
                    }
                }
                Effect::StopPlaying => {
                    if let Some(player) = self.player.take() {
                        if let Ok(mut exit) = EXIT.lock() {
                            exit.player = None;
                        }
                        stop_player(&player);
                    }
                    cz_kit::system::set_background_active(false);
                }
                Effect::Dim(on) => self.dim(on),
                Effect::Restart => self.start_engine(),
                Effect::ReadTargets => {
                    let targets = self.hub.read().recent_targets.into_iter().collect();
                    post(Msg::Targets(targets));
                }
                Effect::Push(target) => {
                    post(Msg::Pushed(
                        self.hub.push(target).map(drop).map_err(|e| e.to_string()),
                    ));
                }
                Effect::Quit => {
                    if let Some(player) = self.player.take() {
                        if let Ok(mut exit) = EXIT.lock() {
                            exit.player = None;
                        }
                        stop_player(&player);
                    }
                    cz_kit::system::set_background_active(false);
                    cz_kit::shutdown::quit();
                }
            }
        }
    }

    fn tell(&mut self, command: &str) {
        if let Some(engine) = &mut self.engine {
            engine.send(command);
        }
    }

    fn dim(&mut self, on: bool) {
        if let Some(note) = note_for_czctl("dim") {
            let _ = if on {
                File::create(note).map(drop)
            } else {
                std::fs::remove_file(note)
            };
        }
    }

    fn tick(&mut self) {
        let hidden = note_for_czctl("hidden").is_some_and(|f| f.exists());
        if hidden != self.hidden {
            self.hidden = hidden;
            self.apply(Msg::Hidden(hidden));
        }
        self.ticks += 1;
        if self.ticks.is_multiple_of(10) {
            let (storage, moved) = self.check_storage();
            if moved {
                // Drops what belongs to the old folder. The next message lists the new one.
                self.apply(Msg::Storage(Storage::Blocked("Session changed".into())));
            }
            if storage != self.model.storage {
                self.apply(Msg::Storage(storage));
            }
        }
        let mut out = Vec::new();
        let changed = self.model.tick(&mut out);
        let more = !out.is_empty();
        self.run(out);
        if changed || more {
            self.render();
        }
    }

    fn render(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = self.model.screen();
        let rail = |fields: [screen::Field; 3]| {
            ModelRc::from(fields.map(|field| RailField {
                heading: field.heading.into(),
                hint: field.hint.into(),
                value: field.value.into(),
                detail: field.detail.into(),
                tone: field.tone as i32,
            }))
        };
        ui.set_show_rails(s.show_rails);
        ui.set_pan(s.pan);
        ui.set_left_rail(rail(s.left));
        ui.set_right_rail(rail(s.right));
        ui.set_strip(s.strip.into());
        ui.set_banner(s.banner.into());
        ui.set_hint(s.hint.into());
        ui.set_has_picture(self.has_picture);
        let (now, peak) = s.focus.unwrap_or((-1.0, 0.0));
        ui.set_focus_now(now);
        ui.set_focus_peak(peak);
        ui.set_view(if s.note.is_some() {
            1
        } else {
            i32::from(s.voice.is_some()) * 2
        });
        if let Some(n) = s.note {
            ui.set_note_title(n.title.into());
            ui.set_note_category(n.category as i32);
            ui.set_note_slug(n.slug.into());
            ui.set_note_link(n.link.into());
            ui.set_note_row(n.row as i32);
            let rows = n.rows.into_iter().map(|(kind, value, linked)| TargetRow {
                kind: kind.into(),
                value: value.into(),
                linked,
            });
            ui.set_note_rows(ModelRc::new(VecModel::from(rows.collect::<Vec<_>>())));
        }
        if let Some(v) = s.voice {
            ui.set_memo_title(v.title.into());
            ui.set_memo_state(v.state.into());
            ui.set_memo_recording(v.recording);
            ui.set_memo_time(v.time.into());
            ui.set_memo_progress(v.progress);
            ui.set_memo_level(v.level);
        }
        ui.global::<DeckChrome>()
            .set_typing_digits(self.model.view == View::Note);
        ui.global::<DeckChrome>()
            .set_softkeys(cz_kit::slint_softkeys!(DeckSoftkey, &self.model.softkeys()));
    }
}

fn key_of(text: &str, ctrl: bool, typing: bool) -> Option<Key> {
    use slint::platform::Key as K;
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    let named = [
        (K::UpArrow, Key::Up),
        (K::DownArrow, Key::Down),
        (K::LeftArrow, Key::Left),
        (K::RightArrow, Key::Right),
        (K::PageUp, Key::PageUp),
        (K::PageDown, Key::PageDown),
        (K::Home, Key::Home),
        (K::End, Key::End),
        (K::Return, Key::Enter),
        (K::Backspace, Key::Backspace),
        (K::Escape, Key::Esc),
        (K::F4, Key::Soft(0)),
        (K::F5, Key::Soft(1)),
        (K::F6, Key::Soft(2)),
        (K::F7, Key::Soft(3)),
        (K::F8, Key::Soft(4)),
    ];
    if let Some((_, key)) = named.iter().find(|(k, _)| char::from(*k) == c) {
        return Some(*key);
    }
    match c {
        _ if ctrl => None,
        '4'..='8' if !typing => Some(Key::Soft(c as u8 - b'4')),
        ' '..='~' => Some(Key::Char(c)),
        _ => None,
    }
}

pub struct App {
    pub ui: AppWindow,
    _timers: [slint::Timer; 2],
}

impl App {
    pub fn new() -> Result<Self, slint::PlatformError> {
        let ui = AppWindow::new()?;
        let panel = cz_kit::attach_panel!(&ui, PanelStatus, FlipperTheme);
        let chrome = ui.global::<DeckChrome>();
        chrome.set_app_title(state::TITLE.into());
        chrome.set_compact_header(true);
        chrome.set_typed_keys(true);
        chrome.on_deck_key(|text, ctrl, _shift, _| {
            with(|i| {
                let Some(key) = key_of(&text, ctrl, i.model.view == View::Note) else {
                    return false;
                };
                let mut out = Vec::new();
                i.model.key(key, &mut out);
                i.run(out);
                i.render();
                true
            })
            .unwrap_or(false)
        });
        let (disk, jobs) = mpsc::channel::<(Store, Task)>();
        std::thread::Builder::new()
            .name("cz-disk".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                for (store, task) in jobs {
                    if cz_kit::shutdown::exiting() {
                        return;
                    }
                    do_job(&store, task);
                }
            })
            .map_err(|e| slint::PlatformError::Other(e.to_string()))?;
        let mut inner = Inner {
            ui: ui.as_weak(),
            model: Model::new(Storage::Local, cz_kit::system::stamp_now),
            hub: Hub::open(),
            store: None,
            engine: None,
            temps: HashMap::new(),
            disk,
            recorder: None,
            player: None,
            has_picture: false,
            hidden: false,
            ticks: 0,
        };
        inner.model.storage = inner.check_storage().0;
        inner.render();
        INNER.with(|c| *c.borrow_mut() = Some(inner));
        let tick = slint::Timer::default();
        tick.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(TICK_MS),
            || {
                with(Inner::tick);
            },
        );
        Ok(Self {
            ui,
            _timers: [panel, tick],
        })
    }

    pub fn start() {
        with(|i| {
            i.start_engine();
            let mut out = Vec::new();
            i.model.start(&mut out);
            i.run(out);
            i.render();
        });
    }

    pub fn inspect<R>(&self, f: impl FnOnce(&Model) -> R) -> Option<R> {
        with(|i| f(&i.model))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let inner = INNER.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.take()));
        if let Some(mut inner) = inner {
            if let Some(player) = inner.player.take() {
                stop_player(&player);
            }
            cz_kit::system::set_background_active(false);
            if let Ok(mut exit) = EXIT.lock() {
                exit.player = None;
                inner.engine = None;
                exit.engine = 0;
            }
        }
    }
}

pub fn run() -> Result<(), slint::PlatformError> {
    cz_kit::init_backend_env();
    cz_kit::shutdown::install();
    cz_kit::shutdown::on_exit(clean_up);
    let app = App::new()?;
    slint::Timer::single_shot(Duration::ZERO, App::start);
    app.ui.run()?;
    cz_kit::shutdown::cleanup();
    Ok(())
}
