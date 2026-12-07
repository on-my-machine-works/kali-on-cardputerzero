//! Headless 320x170 captures with Slint's software renderer, for app tests.
//!
//! ```ignore
//! let ui = AppWindow::new().unwrap();          // after cz_kit::shot::install()
//! ui.show().unwrap();
//! cz_kit::shot::press(ui.window(), DeckKey::Down);
//! let frame = cz_kit::shot::capture();
//! frame.assert_chrome();
//! frame.save_png("target/shots/foo.png");
//! ```
//!
//! The renderer is the same one the device uses (i-slint-renderer-software),
//! so a capture is the panel's pixels, and also what the :8899 Web KVM streams.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter, WindowEvent};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use slint::{PhysicalSize, Rgb8Pixel};

use crate::geometry::{BODY_Y, HEIGHT, SOFT_STEP, SOFT_W, SOFT_X, SOFT_Y, STATUS_H, WIDTH};
use crate::keys::DeckKey;

thread_local! {
    static LAST: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static INSTALLED: RefCell<bool> = const { RefCell::new(false) };
}

struct ShotPlatform {
    start: std::time::Instant,
}

type Task = Box<dyn FnOnce() + Send>;
static QUEUE: Mutex<VecDeque<Task>> = Mutex::new(VecDeque::new());
static QUIT: AtomicBool = AtomicBool::new(false);
static PROXY_SET: AtomicBool = AtomicBool::new(false);
/// Screen tests share one process-wide event-loop proxy (Slint allows one),
/// so they run one at a time; non-screen tests stay parallel.
static SERIAL: Mutex<()> = Mutex::new(());

struct ShotProxy;

impl EventLoopProxy for ShotProxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        QUIT.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Box<dyn FnOnce() + Send>) -> Result<(), slint::EventLoopError> {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push_back(event);
        Ok(())
    }
}

/// Held for the duration of one screen test (see [`install`]).
pub struct ShotGuard {
    _lock: MutexGuard<'static, ()>,
}

impl Platform for ShotPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        w.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        LAST.with(|l| *l.borrow_mut() = Some(w.clone()));
        Ok(w)
    }

    fn duration_since_start(&self) -> std::time::Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        // Slint keeps exactly one process-wide proxy: the first thread's.
        if PROXY_SET.swap(true, Ordering::SeqCst) {
            None
        } else {
            Some(Box::new(ShotProxy))
        }
    }
}

/// Install the headless platform on this thread (idempotent) and take the
/// screen-test lock. Call before creating any component and keep the guard:
/// `let _g = cz_kit::shot::install();`
pub fn install() -> ShotGuard {
    let lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    QUIT.store(false, Ordering::SeqCst);
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    INSTALLED.with(|i| {
        if !*i.borrow() {
            slint::platform::set_platform(Box::new(ShotPlatform { start: std::time::Instant::now() }))
                .expect("slint platform already set on this thread");
            *i.borrow_mut() = true;
        }
    });
    ShotGuard { _lock: lock }
}

/// Run every closure queued by `slint::invoke_from_event_loop` plus due
/// timers, as an event loop iteration would. Returns how many ran.
pub fn pump() -> usize {
    let mut n = 0;
    loop {
        let task = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        match task {
            Some(t) => {
                t();
                n += 1;
            }
            None => break,
        }
    }
    slint::platform::update_timers_and_animations();
    n
}

/// Pump until `cond()` holds or `timeout` passes; returns whether it held.
pub fn pump_until(mut cond: impl FnMut() -> bool, timeout: std::time::Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        pump();
        if cond() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Pump for a fixed time (lets throttled streams deliver everything).
pub fn pump_for(d: std::time::Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < d {
        pump();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    pump();
}

/// Whether something called `slint::quit_event_loop()` (e.g. Esc at root).
pub fn quit_requested() -> bool {
    QUIT.load(Ordering::SeqCst)
}

/// One rendered RGB frame.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<Rgb8Pixel>,
}

impl Frame {
    pub fn at(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let p = self.pixels[(y * self.width + x) as usize];
        (p.r, p.g, p.b)
    }

    /// Distinct colours in a row span: 1 means the span is empty ground.
    pub fn distinct_in(&self, x0: u32, x1: u32, y0: u32, y1: u32) -> usize {
        let mut seen = std::collections::BTreeSet::new();
        for y in y0..y1.min(self.height) {
            for x in x0..x1.min(self.width) {
                seen.insert(self.at(x, y));
            }
        }
        seen.len()
    }

    /// Whether any pixel in the rectangle differs from `rgb`.
    pub fn any_not(&self, rgb: (u8, u8, u8), x0: u32, x1: u32, y0: u32, y1: u32) -> bool {
        (y0..y1.min(self.height)).any(|y| (x0..x1.min(self.width)).any(|x| self.at(x, y) != rgb))
    }

    /// The fixed chrome contract: exactly 320x170, the shell's status bar as a
    /// solid band across the top, the breadcrumb drawn, the soft tabs drawn
    /// where the shell draws them, and nothing between the tabs (the body never
    /// overflowed onto the soft row).
    pub fn assert_chrome(&self) {
        assert_eq!((self.width, self.height), (WIDTH, HEIGHT), "frame must be exactly 320x170");
        let bar = self.at(WIDTH / 2, STATUS_H - 1);
        let ground = self.at(WIDTH / 2, BODY_Y - 1);
        assert_ne!(bar, ground, "no status bar band");
        for x in 0..WIDTH {
            assert_eq!(self.at(x, STATUS_H - 1), bar, "status bar band broken at x={x}");
        }
        assert!(self.distinct_in(0, WIDTH / 2, STATUS_H + 1, BODY_Y) > 1, "breadcrumb is blank");
        assert!(self.distinct_in(0, WIDTH, SOFT_Y, HEIGHT) > 1, "soft tabs are blank");
        for i in 0..4 {
            let gap = SOFT_X + i * SOFT_STEP + SOFT_W;
            assert!(!self.any_not(ground, gap, gap + SOFT_STEP - SOFT_W, SOFT_Y, HEIGHT), "body drawn between soft tabs {i} and {}", i + 1);
        }
    }

    pub fn save_png(&self, path: impl AsRef<Path>) {
        let path = path.as_ref();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let file = std::fs::File::create(path).expect("create png");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().expect("png header");
        let data: Vec<u8> = self.pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        w.write_image_data(&data).expect("png data");
    }
}

/// Render the most recently shown window of this thread.
pub fn capture() -> Frame {
    let w = LAST.with(|l| l.borrow().clone()).expect("no window: call install() and show() first");
    slint::platform::update_timers_and_animations();
    w.request_redraw();
    let mut pixels = vec![Rgb8Pixel { r: 0, g: 0, b: 0 }; (WIDTH * HEIGHT) as usize];
    w.draw_if_needed(|r| {
        r.render(&mut pixels, WIDTH as usize);
    });
    Frame { width: WIDTH, height: HEIGHT, pixels }
}

/// Deliver a key press + release to `window`, as czctl's keyboard would.
pub fn press(window: &slint::Window, key: DeckKey) {
    type_text(window, &crate::keys::text_of(key));
}

/// Deliver raw key text (one press/release per char).
pub fn type_text(window: &slint::Window, text: &str) {
    for ch in text.chars() {
        let t: slint::SharedString = ch.to_string().into();
        window.dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text: t });
    }
    slint::platform::update_timers_and_animations();
}

/// Ctrl+<key>.
pub fn press_ctrl(window: &slint::Window, key: char) {
    let ctrl: slint::SharedString = char::from(slint::platform::Key::Control).to_string().into();
    window.dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
    type_text(window, &key.to_string());
    window.dispatch_event(WindowEvent::KeyReleased { text: ctrl });
}

/// Directory for screenshot artifacts: `$CZ_SHOT_DIR` or `<workspace>/target/shots`.
pub fn shot_dir() -> std::path::PathBuf {
    std::env::var_os("CZ_SHOT_DIR")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/shots"))
}
