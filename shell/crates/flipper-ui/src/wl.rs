//! Apps hosted in a compositor of their own.
//!
//! An app gets one headless output of its own in the host compositor, sized to
//! whatever it draws at, and nothing else: no DRM device, no framebuffer, no VT and
//! no input device of its own. It
//! draws as an ordinary Wayland client, we read its output with wlr-screencopy and
//! we drive it with a virtual keyboard. flipctl keeps the panel throughout, so
//! there is no handover to get wrong and no way for an app to reach HDMI.
//!
//! Why not the kernel's VT, which this replaces: fbcon paints only the globally
//! active console, whatever framebuffer a console is mapped to, and on a machine
//! with a desktop the active VT belongs to that desktop's session. Taking it makes
//! logind pause the session's devices, which blanks the desktop. Measured, on a
//! `@Desktop` build, with the television going black.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::app::Rotate;

/// How often a hosted app's own output refreshes, in Hz.
///
/// Just above the panel's own rate, deliberately. The panel commits in 15.9 ms, which
/// is 62.9 fps, so an app drawing at 60 was the limiter by a hair: measured with Doom,
/// 59.6 fps at 60 Hz against 62.0 at 63, where the panel becomes the limiter instead
/// and never waits for a frame. The cost is that the app draws about 5% more often and
/// a few of those frames are never shown, since each commit takes the newest one.
///
/// It is the app's pace rather than the panel's, so it also sets the floor under a
/// frame's age: at 63 Hz a frame can be 15.9 ms old when it reaches the panel, and
/// raising it further trades the app's work and ours for that latency rather than for
/// throughput.
///
/// `FLIPCTL_APP_HZ` overrides it, which is how those numbers were taken.
pub fn app_refresh() -> u32 {
    std::env::var("FLIPCTL_APP_HZ")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|hz| (1..=240).contains(hz))
        .unwrap_or(63)
}

/// Complete US QWERTY + Flipper two-level XKB keymap handed to `sway`'s virtual
/// keyboard. Keycodes are Linux evdev codes + 8. Preserves every Flipper button
/// (`Escape`, `4..8`, `Up/Down/Left/Right`, `Return`, `Tab`, `BackSpace`, `F1..F5`,
/// `z/x/c/v/b/a`) while unlocking full shifted US QWERTY typing for `:8899` Web KVM
/// and `Ctrl+K` Direct Keyboard mode on CardputerZero.
pub(crate) const KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "flipctl" {
    minimum = 8;
    maximum = 255;
    <ESC>  =   9;
    <AE01> =  10;
    <AE02> =  11;
    <AE03> =  12;
    <AE04> =  13;
    <AE05> =  14;
    <AE06> =  15;
    <AE07> =  16;
    <AE08> =  17;
    <AE09> =  18;
    <AE10> =  19;
    <AE11> =  20;
    <AE12> =  21;
    <BKSP> =  22;
    <TAB>  =  23;
    <AD01> =  24;
    <AD02> =  25;
    <AD03> =  26;
    <AD04> =  27;
    <AD05> =  28;
    <AD06> =  29;
    <AD07> =  30;
    <AD08> =  31;
    <AD09> =  32;
    <AD10> =  33;
    <AD11> =  34;
    <AD12> =  35;
    <RTRN> =  36;
    <LCTL> =  37;
    <AC01> =  38;
    <AC02> =  39;
    <AC03> =  40;
    <AC04> =  41;
    <AC05> =  42;
    <AC06> =  43;
    <AC07> =  44;
    <AC08> =  45;
    <AC09> =  46;
    <AC10> =  47;
    <AC11> =  48;
    <TLDE> =  49;
    <LFSH> =  50;
    <BKSL> =  51;
    <AB01> =  52;
    <AB02> =  53;
    <AB03> =  54;
    <AB04> =  55;
    <AB05> =  56;
    <AB06> =  57;
    <AB07> =  58;
    <AB08> =  59;
    <AB09> =  60;
    <AB10> =  61;
    <RTSH> =  62;
    <LALT> =  64;
    <SPCE> =  65;
    <FK01> =  67;
    <FK02> =  68;
    <FK03> =  69;
    <FK04> =  70;
    <FK05> =  71;
    <FK06> =  72;
    <FK07> =  73;
    <FK08> =  74;
    <FK09> =  75;
    <FK10> =  76;
    <HOME> = 110;
    <UP>   = 111;
    <PGUP> = 112;
    <LEFT> = 113;
    <RGHT> = 114;
    <END>  = 115;
    <DOWN> = 116;
    <PGDN> = 117;
    <DELE> = 119;
};
xkb_types "flipctl" {
    virtual_modifiers Alt;
    type "ONE_LEVEL" {
        modifiers = none;
        level_name[Level1] = "Any";
    };
    type "TWO_LEVEL" {
        modifiers = Shift;
        map[Shift] = Level2;
        level_name[Level1] = "Base";
        level_name[Level2] = "Shift";
    };
};
xkb_compat "flipctl" {
    virtual_modifiers Alt;
    interpret Shift_L+AnyOf(all) { action = SetMods(modifiers=Shift); };
    interpret Shift_R+AnyOf(all) { action = SetMods(modifiers=Shift); };
    interpret Control_L+AnyOf(all) { action = SetMods(modifiers=Control); };
    interpret Alt_L+AnyOf(all) { action = SetMods(modifiers=Mod1); };
    interpret Any + AnyOf(all) { action = NoAction(); };
};
xkb_symbols "flipctl" {
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };
    key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };
    key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };
    key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };
    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };
    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] };
    key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };
    key <TAB>  { [ Tab ] };
    key <AD01> { [ q, Q ] };
    key <AD02> { [ w, W ] };
    key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] };
    key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] };
    key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] };
    key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] };
    key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] };
    key <AC02> { [ s, S ] };
    key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] };
    key <AC05> { [ g, G ] };
    key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] };
    key <AC08> { [ k, K ] };
    key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] };
    key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] };
    key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] };
    key <AB02> { [ x, X ] };
    key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] };
    key <AB05> { [ b, B ] };
    key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] };
    key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] };
    key <AB10> { [ slash, question ] };
    key <RTSH> { [ Shift_R ] };
    key <LALT> { [ Alt_L ] };
    key <SPCE> { [ space ] };
    key <FK01> { [ F1 ] };
    key <FK02> { [ F2 ] };
    key <FK03> { [ F3 ] };
    key <FK04> { [ F4 ] };
    key <FK05> { [ F5 ] };
    key <FK06> { [ F6 ] };
    key <FK07> { [ F7 ] };
    key <FK08> { [ F8 ] };
    key <FK09> { [ F9 ] };
    key <FK10> { [ F10 ] };
    key <HOME> { [ Home ] };
    key <UP>   { [ Up ] };
    key <PGUP> { [ Prior ] };
    key <LEFT> { [ Left ] };
    key <RGHT> { [ Right ] };
    key <END>  { [ End ] };
    key <DOWN> { [ Down ] };
    key <PGDN> { [ Next ] };
    key <DELE> { [ Delete ] };
    modifier_map Shift   { <LFSH>, <RTSH> };
    modifier_map Control { <LCTL> };
    modifier_map Mod1    { <LALT> };
};
};
"#;

/// An app running in the shared compositor, on an output of its own.
///
/// Frames are read on a thread of their own, not on the caller's. The two costs of
/// showing a hosted app are a readback from its compositor and a transfer to the
/// panel, measured at 14.6 ms and 20.7 ms, and they used to happen one after the
/// other for a total of 35 ms a frame. They contend for nothing: one waits on the
/// GPU, the other on a 20 MHz SPI bus. Read on a thread, the next frame arrives while
/// the last one is still going out, and the ceiling becomes the slower of the two
/// rather than their sum.
pub struct Session {
    /// The app itself. There is no compositor here to own: `sway::Host` has it, and
    /// this is a client of it.
    app: Child,
    keyboard: ZwpVirtualKeyboardV1,
    started: Instant,
    conn: Connection,
    frames: Arc<Frames>,
    reader: Option<std::thread::JoinHandle<()>>,
    /// The generation this session last handed out, so a caller can be told "nothing
    /// new" without comparing 36KB.
    seen: u64,
    /// What the reader was last told, so telling it again is free.
    streaming: bool,
    /// Whether the hosted process group is currently frozen via `SIGSTOP` while
    /// hidden in the background so idle apps consume 0% CPU and 0 wakeups/sec.
    paused: bool,
    /// Active XKB depressed modifier mask (`1 = Shift`, `4 = Control`, `8 = Mod1`).
    mods: u32,
    /// External keyboards' own virtual keyboard, with the system layout. `None`
    /// without libxkbcommon: their keys then go on `keyboard`, as US QWERTY.
    external: Option<ExternalKeyboard>,
}

/// The keypad's keymap is US and fixed, to match its legends; an external keyboard
/// types what its layout says, so it has a keyboard of its own on the same seat.
struct ExternalKeyboard {
    keyboard: ZwpVirtualKeyboardV1,
    map: crate::xkb::Keymap,
    held: Vec<u32>,
}

/// The handover between the thread that reads frames and the loop that shows them.
///
/// Latest-wins rather than a queue: a frame nobody managed to show is worth nothing,
/// and holding it would only delay the one after it.
struct Frames {
    latest: Mutex<Option<(u64, Arc<Vec<u8>>)>>,
    want: Mutex<Want>,
    woken: Condvar,
    /// Notified when a new frame has been published, so a caller can wait for one
    /// rather than asking on a timer.
    ready: Condvar,
    stop: AtomicBool,
    /// How many captures in a row have been the same picture.
    ///
    /// An app that is not drawing still costs a compositor repaint and a copy per
    /// capture, and the panel a full SPI transfer per commit, for pixels nobody can
    /// tell apart. Measured on the device with an idle terminal in front: sway at 11%
    /// of a core and the reader at 6%, against 2% each once the rate came down. So a
    /// still frame is not published, and the count says how long it has been still,
    /// which is what lets the caller slow the app's output down.
    still: AtomicU64,
    vkb_active: AtomicBool,
}

/// What the reader has been asked for. Continuous while an app is on the panel, one
/// frame at a time for a card, and nothing at all otherwise: a capture nobody is
/// waiting for is the cost we deliberately stopped paying.
#[derive(Default)]
struct Want {
    streaming: bool,
    once: bool,
}

/// One connection, and what it takes to read frames over it.
///
/// Shared by two callers with the same need and different reasons: a hosted app on
/// its own output, and the compositor flipctl is itself a client of, whose output is
/// whatever is in front. Both want "give me the current frame as grey8", and neither
/// wants to know how screencopy negotiates a buffer.
struct Grab {
    /// Which output this grab reads, by name. Under one compositor every app has an
    /// output of its own, so "the first one" is somebody else's app.
    want: Option<String>,
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    shm_global: wl_shm::WlShm,
    shm: Option<Shm>,
    /// What the app draws at, which is what the capture is.
    w: u32,
    h: u32,
    /// What the panel takes.
    dw: u32,
    dh: u32,
    last_vkb: bool,
    turn: Rotate,
    #[cfg(feature = "gpu")]
    buffers: [Option<Copied>; 2],
    #[cfg(feature = "gpu")]
    pending: [Option<ZwlrScreencopyFrameV1>; 2],
}

#[cfg(feature = "gpu")]
struct Copied {
    buffer: wl_buffer::WlBuffer,
    size: (u32, u32),
}

/// Shared memory the compositor copies a frame into.
///
/// Built to screencopy's own description rather than to what we would have
/// guessed: it names the format and stride it will write, and refuses a buffer
/// that disagrees. On this device it asks for XBGR8888, not the XRGB the panel
/// takes, which is why the conversion reads the channel order from here.
struct Shm {
    buffer: wl_buffer::WlBuffer,
    map: *mut u8,
    len: usize,
    format: wl_shm::Format,
    stride: u32,
}

// Safety: the mapping is created, used and unmapped by the `Shm` that owns it, and a
// `Grab` (which owns the `Shm`) is moved onto the reader thread and touched from
// nowhere else. Nothing here is shared between threads; it is handed over.
unsafe impl Send for Shm {}

impl Drop for Shm {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.map.cast(), self.len) };
    }
}

#[derive(Default)]
struct Capture {
    format: Option<wl_shm::Format>,
    stride: u32,
    width: u32,
    height: u32,
    ready: bool,
    failed: bool,
    described: bool,
}

struct State {
    /// Every output the compositor has, and its name once it says so. One app per
    /// output means capture has to ask for a particular one, and the only way to tell
    /// them apart is the name event, which arrives after the bind.
    outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    output: Option<wl_output::WlOutput>,
    seat: Option<wl_seat::WlSeat>,
    shm: Option<wl_shm::WlShm>,
    screencopy: Option<ZwlrScreencopyManagerV1>,
    keyboards: Option<ZwpVirtualKeyboardManagerV1>,
    /// One per buffer, because a request is outstanding on each: a single set of flags
    /// would have the two frames answering for each other.
    capture: [Capture; 2],
}

impl Grab {
    /// Read whatever the compositor has to say, waiting at most until `deadline`.
    ///
    /// Returns false when the wait ran out. `blocking_dispatch` cannot do this: it
    /// has no deadline, so a compositor with nothing to say blocks forever and the
    /// caller's timeout never gets a chance to fire.
    fn pump(&mut self, deadline: Instant) -> io::Result<bool> {
        self.conn.flush().map_err(io::Error::other)?;
        if let Some(guard) = self.conn.prepare_read() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            let mut fd = libc::pollfd {
                fd: {
                    use std::os::fd::AsRawFd;
                    self.conn.as_fd().as_raw_fd()
                },
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().min(i32::MAX as u128) as i32;
            let n = unsafe { libc::poll(&mut fd, 1, ms) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if n == 0 {
                return Ok(false);
            }
            guard.read().map_err(io::Error::other)?;
        }
        self.queue.dispatch_pending(&mut self.state).map_err(io::Error::other)?;
        Ok(true)
    }

    /// Read and dispatch whatever the compositor has sent, without waiting.
    ///
    /// For the time an app spends in the background, when nothing is being captured.
    /// The compositor goes on talking to this connection all the same: every output
    /// is re-moded as apps come and go, and a copy left in flight completes. Left
    /// unread for minutes, those fill the socket, and the compositor drops a client
    /// it cannot write to. The app then loses its keys and its picture at once: it
    /// comes back to the front showing whatever it last drew, and nothing reaches it.
    fn drain(&mut self) -> io::Result<()> {
        self.conn.flush().map_err(io::Error::other)?;
        if let Some(guard) = self.conn.prepare_read() {
            let mut fd = libc::pollfd {
                fd: {
                    use std::os::fd::AsRawFd;
                    self.conn.as_fd().as_raw_fd()
                },
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fd, 1, 0) } > 0 {
                guard.read().map_err(io::Error::other)?;
            }
        }
        self.queue.dispatch_pending(&mut self.state).map_err(io::Error::other)?;
        Ok(())
    }

    /// Capture as soon as the app draws something new, or give up at `timeout`.
    ///
    /// This is a frame callback rather than a poll: the compositor holds the copy
    /// until the output actually changes, so an idle app costs nothing, a busy one
    /// is read once per frame we ask for, and a starting one is waited for rather
    /// than captured blank.
    pub fn frame(&mut self, timeout: Duration, out: &mut [u8]) -> io::Result<bool> {
        self.capture(timeout, true, out)
    }

    /// Capture whatever is on the output now, changed or not.
    pub fn frame_now(&mut self, timeout: Duration, out: &mut [u8]) -> io::Result<bool> {
        self.capture(timeout, false, out)
    }

    fn capture(&mut self, timeout: Duration, on_change: bool, out: &mut [u8]) -> io::Result<bool> {
        let manager = self.state.screencopy.clone().unwrap();
        let output = self.chosen()?;
        let qh = self.queue.handle();

        self.state.capture[0] = Capture::default();
        let frame = manager.capture_output(0, &output, &qh, 0usize);

        let deadline = Instant::now() + timeout;
        while !self.state.capture[0].described {
            if !self.pump(deadline)? || self.state.capture[0].failed {
                frame.destroy();
                return Ok(false);
            }
        }
        if !self.state.capture[0].described {
            frame.destroy();
            return Ok(false);
        }

        let format = match self.state.capture[0].format {
            Some(f) => f,
            None => {
                frame.destroy();
                return Err(io::Error::other("screencopy named no format"));
            }
        };
        let stride = self.state.capture[0].stride;
        let height = self.state.capture[0].height;
        let stale = self.shm.as_ref().is_none_or(|s| s.format != format || s.stride != stride);
        if stale {
            self.shm = Some(Shm::new(&self.shm_global, &qh, format, stride, height)?);
        }
        let buffer = self.shm.as_ref().unwrap().buffer.clone();

        if on_change {
            frame.copy_with_damage(&buffer);
        } else {
            frame.copy(&buffer);
        }
        while !self.state.capture[0].ready {
            if !self.pump(deadline)? || self.state.capture[0].failed {
                frame.destroy();
                return Ok(false);
            }
        }
        frame.destroy();

        self.fill_panel(out);
        Ok(true)
    }

    /// The output this grab was asked for, or the only one there is.
    ///
    /// Named outputs arrive asynchronously: the bind happens on the registry and the
    /// name follows as an event, so a grab created immediately after an output was
    /// added has to wait for it rather than assume it is there.
    fn chosen(&mut self) -> io::Result<wl_output::WlOutput> {
        let Some(want) = self.want.clone() else {
            return self
                .state
                .output
                .clone()
                .ok_or_else(|| io::Error::other("compositor has no output"));
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some((output, _)) =
                self.state.outputs.iter().find(|(_, name)| name.as_deref() == Some(want.as_str()))
            {
                return Ok(output.clone());
            }
            if Instant::now() > deadline {
                return Err(io::Error::other(format!("no output named {want}")));
            }
            self.pump(deadline)?;
        }
    }

    /// The capture, scaled to the panel and greyed, in one pass.
    ///
    /// Everything the panel needs and nothing it does not. The frame arrives 32-bit
    /// and at the app's own size; it used to be greyed at that size, scaled in a
    /// second pass, expanded back to 32-bit for the dumb buffer and reduced again by
    /// the driver. The luma is the kernel's own, so a frame we grey and a frame
    /// `drm_fb_xrgb8888_to_gray8` greys agree.
    fn fill_panel(&mut self, out: &mut [u8]) {
        let Some(shm) = self.shm.as_ref() else { return };
        let bgr = matches!(shm.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888);
        let src = unsafe { std::slice::from_raw_parts(shm.map, shm.len) };
        self.last_vkb =
            crate::scale::detect_upstream_vkb_xrgb(src, shm.stride, bgr, self.w, self.h);
        if self.turn != Rotate::None && self.w == self.dh && self.h == self.dw {
            crate::scale::turn_from_xrgb(
                src,
                shm.stride,
                bgr,
                self.w,
                self.h,
                crate::pixel::from_bytes_mut(out),
                self.turn == Rotate::Left,
            );
            return;
        }
        // Letterbox bars are the caller's black, not the last frame's edges.
        out.fill(0);
        // A turned app that names a size of its own is not the panel transposed, so it
        // comes through the fit - and the fit has to turn it, or the picture stands
        // upright inside a frame whose keys and status strip are already turned.
        let turn = fit_turn(self.turn);
        crate::scale::fit_from_xrgb(
            src,
            shm.stride,
            bgr,
            self.w,
            self.h,
            crate::pixel::from_bytes_mut(out),
            self.dw,
            self.dh,
            turn,
        );
    }
}

impl Session {
    /// Start `command` as a client of the host, capturing the output it was given.
    ///
    /// The app is an ordinary Wayland client: it connects to sway's socket, is placed on
    /// the workspace pinned to its own output, and draws at whatever rate that output
    /// runs. flipctl reads that output and nothing else, which is what keeps one app's
    /// frames out of another's card.
    ///
    /// `SWAYSOCK` is withheld deliberately. An app that could talk to the compositor's
    /// IPC could move itself between outputs, focus another app's workspace or read the
    /// tree, and none of that is an app's business.
    ///
    /// `w` by `h` is what the app draws at, and `turn` is which edge of the panel that
    /// frame's top is. A portrait app draws 144 by 256 with `turn` set, so its output is
    /// shaped to its own page and the capture is turned on the way to the panel; a
    /// landscape one passes `Rotate::None` and the two sizes agree.
    #[allow(clippy::too_many_arguments)]
    pub fn attach(
        host_dir: &Path,
        display: &str,
        output: &str,
        command: &str,
        dir_of_app: &Path,
        w: u32,
        h: u32,
        env: &[String],
        audio: bool,
        turn: Rotate,
    ) -> io::Result<Self> {
        let socket = host_dir.join(display);
        let stream = UnixStream::connect(&socket)?;
        let conn = Connection::from_socket(stream).map_err(io::Error::other)?;
        let (globals, mut queue) = wayland_client::globals::registry_queue_init::<State>(&conn)
            .map_err(io::Error::other)?;
        let qh = queue.handle();

        let mut state = State {
            outputs: Vec::new(),
            output: None,
            seat: None,
            shm: None,
            screencopy: None,
            keyboards: None,
            capture: [Capture::default(), Capture::default()],
        };
        for g in globals.contents().clone_list() {
            match g.interface.as_str() {
                "wl_output" => {
                    let bound: wl_output::WlOutput =
                        globals.registry().bind(g.name, 4.min(g.version), &qh, ());
                    state.outputs.push((bound.clone(), None));
                    if state.output.is_none() {
                        state.output = Some(bound);
                    }
                }
                "wl_seat" => {
                    state.seat = Some(globals.registry().bind(g.name, 1.min(g.version), &qh, ()))
                }
                "wl_shm" => {
                    state.shm = Some(globals.registry().bind(g.name, 1.min(g.version), &qh, ()))
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy =
                        Some(globals.registry().bind(g.name, 3.min(g.version), &qh, ()))
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.keyboards =
                        Some(globals.registry().bind(g.name, 1.min(g.version), &qh, ()))
                }
                _ => {}
            }
        }

        let missing = |what: &str| io::Error::other(format!("compositor has no {what}"));
        let seat = state.seat.clone().ok_or_else(|| missing("wl_seat"))?;
        let manager = state.keyboards.clone().ok_or_else(|| missing("virtual keyboard"))?;
        let shm_global = state.shm.clone().ok_or_else(|| missing("wl_shm"))?;
        state.screencopy.clone().ok_or_else(|| missing("screencopy"))?;

        // One virtual keyboard per app, all on the compositor's single seat. Which app
        // receives a press is decided by focus rather than by which keyboard sent it,
        // so this is bookkeeping rather than routing.
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        let keymap = memfd("flipctl-keymap", KEYMAP.as_bytes())?;
        keyboard.keymap(1, keymap.as_fd(), KEYMAP.len() as u32);
        let external = crate::xkb::Keymap::system().and_then(|map| {
            let mut text = map.text()?.into_bytes();
            text.push(0);
            let fd = memfd("flipctl-external-keymap", &text).ok()?;
            let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
            keyboard.keymap(1, fd.as_fd(), text.len() as u32);
            Some(ExternalKeyboard { keyboard, map, held: Vec::new() })
        });

        conn.roundtrip().map_err(io::Error::other)?;
        queue.roundtrip(&mut state).map_err(io::Error::other)?;

        // `exec` where the command allows it, so the shell is replaced by the program
        // rather than waiting on it. Two things depend on that: the pid we hold is the
        // one that owns the window, which is what lets the compositor be told where to
        // put it, and a signal reaches the program rather than its shell.
        let line = if command.contains([';', '&', '|']) {
            command.to_string()
        } else {
            format!("exec {command}")
        };
        let real_rt = runtime_dir();
        let real_bus = real_rt.join("bus");
        if real_bus.exists() {
            let _ = std::os::unix::fs::symlink(&real_bus, host_dir.join("bus"));
        }
        let home = crate::app::home();
        for media_dir in ["Recordings", "Videos", "Pictures"] {
            let _ = std::fs::create_dir_all(home.join(media_dir));
        }
        const LOW_RAM_CHROMIUM: &str = "--no-default-browser-check --no-first-run --disable-pings --media-router=0 --no-proxy-server --no-sandbox --no-zygote --in-process-gpu --disable-gpu --disable-gpu-compositing --disable-software-rasterizer --disable-webgl --disable-webgl2 --disable-3d-apis --disable-accelerated-2d-canvas --disable-accelerated-video-decode --renderer-process-limit=1 --disable-site-isolation-trials --disable-extensions --disable-component-extensions-with-background-pages --disable-background-networking --disable-sync --disable-translate --disable-dev-shm-usage --mute-audio --autoplay-policy=user-gesture-required --disk-cache-size=1 --media-cache-size=1 --aggressive-cache-discard --skia-resource-cache-limit-mb=8 --skia-font-cache-limit-mb=2 --num-raster-threads=1 --blink-settings=imageAnimationPolicy=2 --disable-features=Translate,OptimizationHints,MediaRouter,DialMediaRouteProvider,BackForwardCache,Prerender2,SitePerProcess,IsolateOrigins,SpareRendererForSitePerProcess,AudioServiceOutOfProcess,PaintHolding --js-flags=--max-old-space-size=32,--optimize-for-size";

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(&line)
            .current_dir(dir_of_app)
            .env("XDG_RUNTIME_DIR", host_dir)
            .env("WAYLAND_DISPLAY", display)
            .env("QT_QPA_PLATFORM", "wayland")
            .env("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1")
            .env("SDL_VIDEODRIVER", "wayland")
            .env("SDL_VIDEO_WAYLAND_ALLOW_LIBDECOR", "0")
            .env("GDK_BACKEND", "wayland")
            .env("CLUTTER_BACKEND", "wayland")
            .env("CHROMIUM_FLAGS", LOW_RAM_CHROMIUM)
            .env("CHROMIUM_USER_FLAGS", LOW_RAM_CHROMIUM)
            // Hosted, as opposed to started from a desktop: a bundle's AppRun runs
            // its program when this is set and hands the file to flipctl when not.
            .env("FLIPCTL_HOSTED", "1")
            // The runtime dir above is the app's own, so flipctl's socket is named here
            .env("FLIPCTL_SOCKET", crate::ipc::socket_path())
            .env_remove("SWAYSOCK")
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null());
        if real_bus.exists() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", real_bus.display()));
        }
        if audio {
            sound(host_dir, &mut cmd);
        }
        for pair in env {
            if let Some((name, value)) = pair.split_once('=') {
                cmd.env(name, value);
            }
        }
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let app = cmd.spawn()?;

        let grab = Grab {
            want: Some(output.to_string()),
            conn: conn.clone(),
            queue,
            state,
            shm_global,
            shm: None,
            w,
            h,
            dw: u32::from(crate::PANEL_W),
            dh: u32::from(crate::PANEL_H),
            last_vkb: false,
            turn,
            #[cfg(feature = "gpu")]
            buffers: [None, None],
            #[cfg(feature = "gpu")]
            pending: [None, None],
        };

        let frames = Arc::new(Frames {
            latest: Mutex::new(None),
            want: Mutex::new(Want::default()),
            woken: Condvar::new(),
            ready: Condvar::new(),
            stop: AtomicBool::new(false),
            still: AtomicU64::new(0),
            vkb_active: AtomicBool::new(false),
        });
        let reader = std::thread::Builder::new().name("flipctl-capture".into()).spawn({
            let frames = frames.clone();
            move || read_frames(grab, frames)
        })?;

        Ok(Self {
            app,
            keyboard,
            started: Instant::now(),
            conn,
            frames,
            reader: Some(reader),
            seen: 0,
            streaming: false,
            paused: false,
            mods: 0,
            external,
        })
    }

    /// Press or release an external keyboard's key, by evdev code, as it is: the
    /// system layout decides what it types.
    pub fn ext_key(&mut self, code: u32, down: bool) {
        let Some(ext) = self.external.as_mut() else {
            self.key(code, down);
            return;
        };
        if down {
            if !ext.held.contains(&code) {
                ext.held.push(code);
            }
        } else {
            ext.held.retain(|&c| c != code);
        }
        let ms = self.started.elapsed().as_millis() as u32;
        ext.keyboard.key(ms, code, u32::from(down));
        if let Ok(code) = u16::try_from(code) {
            ext.map.update(code, down);
        }
        let (depressed, latched, locked, group) = ext.map.modifiers();
        ext.keyboard.modifiers(depressed, latched, locked, group);
        let _ = self.conn.flush();
    }

    /// Let go of every external key still held, as the app loses the panel: a release
    /// that comes to the shell instead would leave the key held, and repeating, in
    /// the app.
    pub fn release_ext(&mut self) {
        let held = self.external.as_mut().map(|e| std::mem::take(&mut e.held));
        for code in held.unwrap_or_default() {
            self.ext_key(code, false);
        }
    }

    /// Freeze or resume the hosted app's process group (`SIGSTOP` / `SIGCONT`).
    /// Used for non-audio backgrounded apps so they draw 0 mW while out of sight
    /// yet resume instantaneously when focused or shown in the switcher.
    pub fn set_paused(&mut self, want: bool) {
        if self.paused == want {
            return;
        }
        self.paused = want;
        let group = -(self.app.id() as i32);
        let sig = if want { libc::SIGSTOP } else { libc::SIGCONT };
        unsafe {
            libc::kill(group, sig);
        }
    }

    /// True while the app is still running.
    pub fn alive(&mut self) -> bool {
        matches!(self.app.try_wait(), Ok(None))
    }

    /// Unix signal that terminated the hosted process (e.g. `SIGILL == 4` for an
    /// ARMv8.1+ LSE binary run on ARMv8.0 Cortex-A53), if it died by signal.
    pub fn exit_signal(&mut self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        self.app.try_wait().ok().flatten().and_then(|st| st.signal())
    }

    /// Say that something is about to change, whatever the last few frames looked
    /// like.
    ///
    /// A key going to the app is the clearest case: the redraw it causes is the frame
    /// the user is waiting for, so the app has to be quick again before it draws rather
    /// than a tenth of a second afterwards.
    pub fn stir(&self) {
        self.frames.still.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// How many captures in a row have drawn the same picture.
    ///
    /// Zero while the app is animating. It climbs while nothing changes, which is what
    /// says the app's output can be slowed down: at 63Hz a still app costs a repaint
    /// and a copy sixty times a second for nothing.
    pub fn still(&self) -> u64 {
        self.frames.still.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The process this session started, which is also the one that owns the window:
    /// the command is `exec`ed, so no shell sits between them. It is how the
    /// compositor is told which window belongs to which app.
    pub fn pid(&self) -> u32 {
        self.app.id()
    }

    /// Press or release one key, by evdev code, updating XKB modifier state when a
    /// physical or Web KVM modifier key (`Shift`, `Ctrl`, `Alt`) transitions.
    pub fn key(&mut self, code: u32, down: bool) {
        let mod_bit = match code {
            42 | 54 => 1u32,  // Shift
            29 | 97 => 4u32,  // Control
            56 | 100 => 8u32, // Mod1 (Alt)
            _ => 0,
        };
        let ms = self.started.elapsed().as_millis() as u32;
        self.keyboard.key(ms, code, u32::from(down));
        if mod_bit != 0 {
            if down {
                self.mods |= mod_bit;
            } else {
                self.mods &= !mod_bit;
            }
            self.keyboard.modifiers(self.mods, 0, 0, 0);
        }
        let _ = self.conn.flush();
    }

    /// Deliver a translated CardputerZero [`crate::evdev::TypedEvent`] (including
    /// `TCA8418` `Sym` punctuation and `Shift` uppercase) over the Wayland virtual keyboard.
    #[cfg(feature = "device")]
    pub fn send_typed(&mut self, tev: crate::evdev::TypedEvent) {
        use crate::evdev::TypedEvent;
        let mapped: Option<(u32, bool, bool)> = match tev {
            TypedEvent::Char(ch) => ascii_to_evdev(ch).map(|(c, sh)| (c, sh, false)),
            TypedEvent::CtrlChar(ch) => ascii_to_evdev(ch).map(|(c, shift)| (c, shift, true)),
            TypedEvent::Backspace => Some((14, false, false)),
            TypedEvent::Delete => Some((111, false, false)),
            TypedEvent::Enter => Some((28, false, false)),
            TypedEvent::Esc => Some((1, false, false)),
            TypedEvent::Left => Some((105, false, false)),
            TypedEvent::Right => Some((106, false, false)),
            TypedEvent::Up => Some((103, false, false)),
            TypedEvent::Down => Some((108, false, false)),
            TypedEvent::Home => Some((102, false, false)),
            TypedEvent::End => Some((107, false, false)),
            TypedEvent::F4 => Some((u32::from(crate::key::code::KEY_F4), false, false)),
            TypedEvent::F5 => Some((u32::from(crate::key::code::KEY_F5), false, false)),
            TypedEvent::F6 => Some((u32::from(crate::key::code::KEY_F6), false, false)),
            TypedEvent::F7 => Some((u32::from(crate::key::code::KEY_F7), false, false)),
            TypedEvent::F8 => Some((u32::from(crate::key::code::KEY_F8), false, false)),
        };
        let Some((code, shift, ctrl)) = mapped else { return };
        if ctrl {
            // Slint takes Control from the key itself, not from the modifier state, so
            // a chord is pressed key by key. A modifier already down stays down.
            let mods: Vec<u32> = [(29, true, 4), (42, shift, 1)]
                .into_iter()
                .filter(|&(_, wanted, bit)| wanted && self.mods & bit == 0)
                .map(|(key, ..)| key)
                .collect();
            for &key in &mods {
                self.key(key, true);
            }
            self.key(code, true);
            self.key(code, false);
            for &key in mods.iter().rev() {
                self.key(key, false);
            }
            return;
        }
        let ms = self.started.elapsed().as_millis() as u32;
        let temp_mods = if shift { 1u32 } else { 0 };
        if temp_mods != 0 {
            self.keyboard.modifiers(self.mods | temp_mods, 0, 0, 0);
        }
        self.keyboard.key(ms, code, 1);
        self.keyboard.key(ms.wrapping_add(1), code, 0);
        if temp_mods != 0 {
            self.keyboard.modifiers(self.mods, 0, 0, 0);
        }
        let _ = self.conn.flush();
    }

    /// True when the latest captured `256x144` frame displays upstream Flipper's
    /// on-screen virtual keyboard (`TextInputBody`).
    pub fn vkb_active(&self) -> bool {
        self.frames.vkb_active.load(Ordering::Relaxed)
    }

    /// Emit a batch of synchronous `FlipperKey` taps over the Wayland virtual keyboard.
    pub fn tap_flipper_keys(&mut self, keys: &[crate::key::FlipperKey]) {
        if keys.is_empty() {
            return;
        }
        if self.mods != 0 {
            self.keyboard.modifiers(0, 0, 0, 0);
        }
        let mut ms = self.started.elapsed().as_millis() as u32;
        for &k in keys {
            let code = u32::from(k.to_evdev());
            self.keyboard.key(ms, code, 1);
            ms = ms.wrapping_add(1);
            self.keyboard.key(ms, code, 0);
            ms = ms.wrapping_add(1);
        }
        if self.mods != 0 {
            self.keyboard.modifiers(self.mods, 0, 0, 0);
        }
        let _ = self.conn.flush();
    }

    /// Read frames continuously, or stop. Set for the app on the panel and cleared
    /// when it leaves, so a backgrounded app costs nothing.
    pub fn stream(&mut self, on: bool) {
        if self.streaming == on {
            return;
        }
        self.streaming = on;
        if let Ok(mut want) = self.frames.want.lock() {
            want.streaming = on;
        }
        self.frames.woken.notify_all();
    }

    /// Ask for one frame, whether the app has drawn or not. For a card.
    pub fn snap(&self) {
        if let Ok(mut want) = self.frames.want.lock() {
            want.once = true;
        }
        self.frames.woken.notify_all();
    }

    /// Wait until there is a frame this session has not handed out, up to `timeout`.
    ///
    /// Does not take it: the caller waits here and reads it on its next turn, so the
    /// frame is committed by the one piece of code that knows how. The alternative is
    /// asking on a timer, which is what the loop used to do: a fixed sleep meant a
    /// frame could sit for that long before reaching the panel, and an app drawing
    /// nothing woke the loop anyway.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let unseen = |held: &Option<(u64, Arc<Vec<u8>>)>| {
            held.as_ref().is_some_and(|(gen, _)| *gen != self.seen)
        };
        let Ok(held) = self.frames.latest.lock() else {
            return false;
        };
        if unseen(&held) {
            return true;
        }
        match self.frames.ready.wait_timeout(held, timeout) {
            Ok((held, _)) => unseen(&held),
            Err(_) => false,
        }
    }

    /// The newest frame, if it is one this session has not handed out before.
    pub fn fresh(&mut self) -> Option<Arc<Vec<u8>>> {
        let (gen, frame) = self.frames.latest.lock().ok()?.clone()?;
        if gen == self.seen {
            return None;
        }
        self.seen = gen;
        Some(frame)
    }

    /// The newest frame, new or not. For the moment an app comes to the front, where
    /// what matters is that something is shown rather than that it has changed.
    pub fn latest(&mut self) -> Option<Arc<Vec<u8>>> {
        let (gen, frame) = self.frames.latest.lock().ok()?.clone()?;
        self.seen = gen;
        Some(frame)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The reader first, or it would go on reading from a compositor being killed.
        self.frames.stop.store(true, Ordering::Release);
        self.frames.woken.notify_all();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        // The group next, because the command is a shell and the program is its child:
        // signalling only what we spawned leaves a game running with no window. The
        // runtime directory is the host's and outlives every app in it.
        if self.paused {
            let group = -(self.app.id() as i32);
            unsafe {
                libc::kill(group, libc::SIGCONT);
            }
            self.paused = false;
        }
        crate::app::stop_group(self.app.id());
        let _ = self.app.kill();
        let _ = self.app.wait();
    }
}

impl Shm {
    fn new(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        format: wl_shm::Format,
        stride: u32,
        height: u32,
    ) -> io::Result<Self> {
        let len = (stride * height) as usize;
        let fd = memfd("flipctl-frame", &vec![0u8; len])?;
        let pool = shm.create_pool(fd.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(
            0,
            (stride / 4) as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        pool.destroy();
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd_compat(),
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { buffer, map: map.cast(), len, format, stride })
    }
}

trait RawFdCompat {
    fn as_raw_fd_compat(&self) -> i32;
}
impl RawFdCompat for OwnedFd {
    fn as_raw_fd_compat(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.as_raw_fd()
    }
}

/// Read frames for one app until its session goes away.
///
/// Waits rather than polls: with nothing wanted the thread sleeps on the condvar, and
/// while streaming it blocks in the compositor's own damage report, so an app that is
/// not drawing costs nothing and one that is costs a readback.
fn read_frames(mut grab: Grab, frames: Arc<Frames>) {
    let mut generation = 0u64;
    // Whether this app has ever put anything on its output, which decides both
    // whether a blank frame is worth publishing and whether a still screen may be
    // re-copied without waiting for damage.
    let mut drew_yet = false;
    let mut held_back = 0u32;
    let mut blank_since: Option<Instant> = None;
    let mut last_scale = crate::scale::current_mode();
    let mut last_theme = crate::theme_choice::current();
    #[cfg(feature = "gpu")]
    let mut slot = 0usize;
    #[cfg(feature = "gpu")]
    let mut gpu = if std::env::var_os("FLIPCTL_NO_GPU").is_some() {
        eprintln!("wl: GPU conversion disabled, reading on the CPU");
        None
    } else if grab.turn != Rotate::None {
        eprintln!("wl: portrait app, reading on the CPU to turn its frames");
        None
    } else {
        match crate::gpu::Converter::new(u32::from(crate::PANEL_W), u32::from(crate::PANEL_H)) {
            Ok(c) => {
                eprintln!("wl: frames converted on the GPU");
                Some(c)
            }
            Err(e) => {
                eprintln!("wl: no GPU conversion ({e}), reading on the CPU");
                None
            }
        }
    };
    #[cfg(feature = "gpu")]
    if let Some(converter) = gpu.as_mut() {
        if let Err(e) = grab.request_copy(converter, slot, Duration::from_millis(120)) {
            eprintln!("wl: GPU capture unusable ({e}), reading on the CPU");
            gpu = None;
        }
    }

    loop {
        if frames.stop.load(Ordering::Acquire) {
            return;
        }
        // Nothing wanted: sleep, but keep reading the connection while asleep (see
        // `Grab::drain`), or a long stay in the background costs the app its link.
        let (streaming, once) = loop {
            {
                let Ok(mut want) = frames.want.lock() else {
                    return;
                };
                if want.streaming || want.once || frames.stop.load(Ordering::Acquire) {
                    let asked = (want.streaming, want.once);
                    want.once = false;
                    break asked;
                }
                let Ok((mut want, _)) = frames.woken.wait_timeout(want, Duration::from_millis(200))
                else {
                    return;
                };
                if want.streaming || want.once || frames.stop.load(Ordering::Acquire) {
                    let asked = (want.streaming, want.once);
                    want.once = false;
                    break asked;
                }
            }
            if let Err(e) = grab.drain() {
                eprintln!("wl: capture stopped while in the background: {e}");
                return;
            }
        };
        if frames.stop.load(Ordering::Acquire) {
            return;
        }
        // Streaming waits for the app to draw; a one-off takes what is there, because
        // a card wants a picture rather than a change.
        // The GPU path takes whatever the compositor has, so a still app costs a frame
        // rather than a wait. Damage-waiting stays on the CPU path, which is the one
        // that cannot afford a frame it does not need.
        //
        // How long a copy is worth waiting for depends on who asked. The compositor
        // fulfils one when the output next renders, and an output renders when its app
        // draws: the app in front is drawing constantly and a stall there costs a frame
        // at 63Hz, but a card belongs to an app in the background that redraws when it
        // feels like it. Waiting the front rate for that is how the deck came to show
        // one new picture in eleven seconds: the request was abandoned and the frame
        // that arrived a moment later was collected by nobody.
        let deadline =
            if streaming { Duration::from_millis(120) } else { Duration::from_millis(1200) };
        let mut next = vec![0u8; usize::from(crate::PANEL_W) * usize::from(crate::PANEL_H) * 2];
        let cur_scale = crate::scale::current_mode();
        let cur_theme = crate::theme_choice::current();
        let style_changed = cur_scale != last_scale || cur_theme != last_theme;
        last_scale = cur_scale;
        last_theme = cur_theme;

        let taken = if (once && !streaming) || (style_changed && drew_yet) {
            grab.frame_now(deadline, &mut next)
        } else {
            grab.frame(deadline, &mut next)
        };
        // A screen that has finished drawing never damages its surface again, so a
        // copy that waits for damage is never fulfilled and the panel keeps whatever
        // was on it before the app opened. That is every still screen: a launcher's
        // facts page, a settings list, anything that draws once and waits for a key.
        // When the wait comes back empty, take the output as it stands instead.
        //
        // Only once the app has actually drawn something, though. Before its first
        // frame the output is still empty, and taking it as it stands puts a black
        // frame on the panel in place of whatever the app was opened from, for as long
        // as the app takes to start: a second, for an interpreter that has a runtime
        // to mount and a stack to import.
        let taken = match taken {
            Ok(false) if drew_yet => grab.frame_now(Duration::from_millis(120), &mut next),
            other => other,
        };

        match taken {
            Ok(true) => {
                // The compositor's output is black until the app has drawn into it,
                // and mapping the window is itself damage, so the first copy of a
                // just-started app can be the empty output rather than its screen.
                // Publishing that puts a black panel in front of the person for as
                // long as the app takes to start. Leading blank frames are dropped
                // until the app has drawn once; after that anything goes out, because
                // an app is allowed to draw black.
                if !drew_yet {
                    if not_drawn_yet(crate::pixel::from_bytes(&next), held_back) {
                        held_back += 1;
                        continue;
                    }
                    let lit = next.iter().filter(|b| **b != 0).count();
                    eprintln!("wl: first frame has {lit} lit bytes, {held_back} blank held back");
                    drew_yet = true;
                } else if next.iter().all(|&b| b == 0) {
                    // When an app exits, its Wayland surface unmaps ~5-60ms before its
                    // process finishes exiting, causing sway to damage the output back
                    // to solid zero. Hold back sudden 100%-zero frames briefly so a
                    // quitting client never flashes a black screen over SPI before reap.
                    let since = *blank_since.get_or_insert_with(Instant::now);
                    if since.elapsed() < Duration::from_millis(160) {
                        continue;
                    }
                } else {
                    blank_since = None;
                }
                frames.vkb_active.store(grab.last_vkb, Ordering::Relaxed);
                // Is there a picture in it at all? Counted only when asked for, since
                // it is a pass over the frame: FLIPCTL_FRAMELOG=1.
                if std::env::var_os("FLIPCTL_FRAMELOG").is_some() && generation % 10 == 1 {
                    let lit = next.iter().filter(|b| **b != 0).count();
                    eprintln!(
                        "frame          {generation}: {lit} of {} bytes are not black",
                        next.len()
                    );
                }
                let mut published = true;
                if let Ok(mut latest) = frames.latest.lock() {
                    // The comparison is a 36KB memcmp, which is nothing beside the
                    // conversion that produced the frame and the transfer it saves.
                    let same = latest.as_ref().is_some_and(|(_, held)| ***held == next);
                    if same {
                        published = false;
                    } else {
                        generation += 1;
                        *latest = Some((generation, Arc::new(std::mem::take(&mut next))));
                    }
                }
                if published {
                    frames.ready.notify_all();
                    frames.still.store(0, Ordering::Relaxed);
                } else {
                    frames.still.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(false) => {}
            Err(e) => {
                eprintln!("wl: capture stopped: {e}");
                return;
            }
        }
    }
}

/// Whether a just-started app's frame is still the compositor's empty output rather
/// than anything the app drew. That output is one colour: black, or the app's ground
/// for the moment before its content lands, which is let through after 25 frames.
///
/// Only a frame of one colour counts. A frame that merely starts with a black pixel
/// is a picture: the OG Flipper and Mono themes draw the app bar black, so every
/// hosted app's top-left pixel is black, and holding those back kept the app off the
/// panel until it was given up for having drawn nothing.
fn not_drawn_yet(pixels: &[crate::pixel::Gray8], held_back: u32) -> bool {
    let first = pixels.first().copied().unwrap_or(crate::pixel::Gray8(0));
    let uniform = pixels.iter().all(|&p| p == first);
    uniform && (first.0 == 0 || held_back < 25)
}

/// The panel's own speaker, by name.
///
/// Named rather than numbered: card numbers move between kernels, and this one is
/// derived from the platform device instead. The desktop usually has HDMI or
/// DisplayPort as its default sink, so an app that followed the default would play out
/// of the television while the panel is what the user is looking at; pinning also means
/// unplugging a display cannot silence the panel's apps.
///
/// `FLIPCTL_AUDIO_SINK` overrides it, for a machine whose speaker is something else.
fn speaker() -> String {
    std::env::var("FLIPCTL_AUDIO_SINK")
        .unwrap_or_else(|_| "alsa_output.platform-sound.stereo-fallback".into())
}

fn microphone() -> String {
    std::env::var("FLIPCTL_AUDIO_SOURCE")
        .unwrap_or_else(|_| "alsa_input.platform-sound.stereo-fallback".into())
}

/// Let one app reach the sound server, playing on the panel's speaker and recording
/// from the onboard ES8389 microphone.
fn sound(dir: &Path, cmd: &mut Command) {
    let real = runtime_dir();
    let pw = real.join("pipewire-0");
    if pw.exists() {
        let _ = std::os::unix::fs::symlink(&pw, dir.join("pipewire-0"));
    }
    let pulse_sock = real.join("pulse/native");
    if pulse_sock.exists() {
        cmd.env("PULSE_SERVER", format!("unix:{}", pulse_sock.display()));
    }
    let sink = speaker();
    let source = microphone();
    cmd.env("PIPEWIRE_NODE", &sink);
    cmd.env("PULSE_SINK", &sink);
    cmd.env("PULSE_SOURCE", &source);
}

/// Map a printable ASCII character (`0x20..=0x7e`) to `(evdev_code, shift)` under `KEYMAP`.
pub(crate) fn ascii_to_evdev(ch: char) -> Option<(u32, bool)> {
    Some(match ch {
        'a'..='z' => (letter_evdev(ch)?, false),
        'A'..='Z' => (letter_evdev(ch.to_ascii_lowercase())?, true),
        '1' => (2, false),
        '!' => (2, true),
        '2' => (3, false),
        '@' => (3, true),
        '3' => (4, false),
        '#' => (4, true),
        '4' => (5, false),
        '$' => (5, true),
        '5' => (6, false),
        '%' => (6, true),
        '6' => (7, false),
        '^' => (7, true),
        '7' => (8, false),
        '&' => (8, true),
        '8' => (9, false),
        '*' => (9, true),
        '9' => (10, false),
        '(' => (10, true),
        '0' => (11, false),
        ')' => (11, true),
        '-' => (12, false),
        '_' => (12, true),
        '=' => (13, false),
        '+' => (13, true),
        '[' => (26, false),
        '{' => (26, true),
        ']' => (27, false),
        '}' => (27, true),
        ';' => (39, false),
        ':' => (39, true),
        '\'' => (40, false),
        '"' => (40, true),
        '`' => (41, false),
        '~' => (41, true),
        '\\' => (43, false),
        '|' => (43, true),
        ',' => (51, false),
        '<' => (51, true),
        '.' => (52, false),
        '>' => (52, true),
        '/' => (53, false),
        '?' => (53, true),
        ' ' => (57, false),
        _ => return None,
    })
}

fn letter_evdev(ch: char) -> Option<u32> {
    Some(match ch {
        'q' => 16,
        'w' => 17,
        'e' => 18,
        'r' => 19,
        't' => 20,
        'y' => 21,
        'u' => 22,
        'i' => 23,
        'o' => 24,
        'p' => 25,
        'a' => 30,
        's' => 31,
        'd' => 32,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        'z' => 44,
        'x' => 45,
        'c' => 46,
        'v' => 47,
        'b' => 48,
        'n' => 49,
        'm' => 50,
        _ => return None,
    })
}

/// A sealed anonymous file holding `bytes`, for handing to the compositor.
pub(crate) fn memfd(name: &str, bytes: &[u8]) -> io::Result<OwnedFd> {
    let cname = CString::new(name).map_err(io::Error::other)?;
    let raw = unsafe { libc::memfd_create(cname.as_ptr(), 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    if unsafe { libc::ftruncate(raw, bytes.len() as libc::off_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut written = 0;
    while written < bytes.len() {
        let n = unsafe {
            libc::pwrite(
                raw,
                bytes[written..].as_ptr().cast(),
                bytes.len() - written,
                written as libc::off_t,
            )
        };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        written += n as usize;
    }
    Ok(fd)
}

use crate::ipc::runtime_dir;

/// An empty 0700 directory under the user's runtime dir, for one app's socket.
pub(crate) fn private_runtime_dir() -> io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = runtime_dir().join(format!("flipctl-app-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

impl Dispatch<ZwlrScreencopyFrameV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer { format, width, height, stride } => {
                state.capture[(*slot).min(1)].format = format.into_result().ok();
                state.capture[(*slot).min(1)].width = width;
                state.capture[(*slot).min(1)].height = height;
                state.capture[(*slot).min(1)].stride = stride;
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                state.capture[(*slot).min(1)].described = true
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                state.capture[(*slot).min(1)].ready = true
            }
            zwlr_screencopy_frame_v1::Event::Failed => state.capture[(*slot).min(1)].failed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Which way the fit should turn a capture, if at all.
///
/// Separate from the caller so a test can ask it without a compositor: the branch it
/// guards is the one where a turned app names a size of its own, which a headless test
/// cannot otherwise reach.
fn fit_turn(turn: Rotate) -> Option<bool> {
    match turn {
        Rotate::None => None,
        Rotate::Left => Some(true),
        Rotate::Right => Some(false),
    }
}

#[cfg(test)]
mod tests {
    use super::{fit_turn, not_drawn_yet};
    use crate::pixel::Gray8;
    use crate::Rotate;

    /// An app whose theme draws a black app bar has drawn: issue #8, where the OG
    /// Flipper and Mono themes kept every hosted app off the panel.
    #[test]
    fn a_frame_starting_black_is_drawn_unless_it_is_all_black() {
        let orange = Gray8(0xfc10);
        let mut frame = vec![orange; 320 * 170];
        frame[..320 * 16].fill(Gray8(0));
        assert!(!not_drawn_yet(&frame, 0));

        // The empty output is held back however long the app takes.
        assert!(not_drawn_yet(&vec![Gray8(0); 320 * 170], 0));
        assert!(not_drawn_yet(&vec![Gray8(0); 320 * 170], 1000));
        // One colour that is not black is its ground, let through after a while.
        assert!(not_drawn_yet(&vec![orange; 320 * 170], 0));
        assert!(!not_drawn_yet(&vec![orange; 320 * 170], 25));
    }

    /// The fit has to turn when the app asked for a turn.
    ///
    /// This is the branch a turned app with its own `size` takes: it is not the panel
    /// transposed, so it is fitted rather than turned whole - and a fit that ignored the
    /// turn left the picture upright inside a turned frame, which is what shipped.
    #[test]
    fn a_turned_capture_is_fitted_the_way_it_is_read() {
        assert_eq!(fit_turn(Rotate::None), None, "a landscape fit turns nothing");
        assert_eq!(fit_turn(Rotate::Left), Some(true), "left turns one way");
        assert_eq!(fit_turn(Rotate::Right), Some(false), "right turns the other");
        assert_ne!(
            fit_turn(Rotate::Left),
            fit_turn(Rotate::Right),
            "the two turns are mirror images, not the same one"
        );
    }
}

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(slot) = state.outputs.iter_mut().find(|(o, _)| o == output) {
                slot.1 = Some(name);
            }
        }
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);

#[cfg(test)]
mod cz_keymap_tests {
    use super::{ascii_to_evdev, KEYMAP};

    #[test]
    fn ascii_table_covers_every_printable_us_qwerty_character() {
        for b in 0x20u8..=0x7e {
            let ch = b as char;
            let (evdev, _shift) =
                ascii_to_evdev(ch).unwrap_or_else(|| panic!("missing evdev mapping for {ch:?}"));
            let xkb_code = format!("= {:>3};", evdev + 8);
            assert!(
                KEYMAP.contains(&xkb_code),
                "KEYMAP missing XKB keycode {} for {ch:?} (evdev {evdev})",
                evdev + 8
            );
        }
    }
}
