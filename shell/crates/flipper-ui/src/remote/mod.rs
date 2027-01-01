//! Browser remote view: watch the panel and press its buttons from a PC.
//!
//! rustls handles optional HTTPS. The HTTP server uses the standard library.
//! Frames go out as an HTTP/1.1 chunked response that the browser reads with
//! `fetch` and a `ReadableStream`, and key presses come back as small POSTs. The
//! whole server is one accept thread plus one thread per connection.
//!
//! Presence-gated, the way fake-flipctl2's mirror was: with nobody watching,
//! `commit` copies nothing and the render loop is unaffected. That is what lets
//! this be compiled into flipctl without being a tax when unused.
//!
//! Behind the `remote` feature, off by default, so flipperos-installer and
//! flipper-boot-menu never carry it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::pixel::Gray8;
use crate::pixel::Rect;
use crate::platform::{Frame, FrameSink, InputSource};

mod approval;
mod certificate;
pub use certificate::Certificate;
mod netif;
mod proxy;
mod terminal;
mod tls;
pub use approval::{Answer, Ticket};
use netif::Private;
use tls::Wire;
pub mod vnc;
use crate::{FlipperKey, KeyEvent};

/// Frames per second the stream is allowed to push.
///
/// 30 rather than 10, because the cap quantises how long a state is visible: a
/// 30ms press flash sent at 10fps is held for the next 100ms, which reads as the
/// UI being sluggish even though the panel itself drew it for 30ms. At 30fps the
/// granularity is 33ms, close enough that a flash looks like a flash.
///
/// A whole frame is 36864 bytes, so this is 1.1MB/s while something is moving and
/// nothing at all on a still screen, since frames are only produced when the
/// screen changes.
const MAX_FPS: u64 = 30;

/// 8-byte little-endian header, then `w * h` bytes of 8-bit greyscale.
/// Cap on a POST /input body. The only bodies are small JSON key events, so this
/// bounds what an unauthenticated caller can make us allocate. Named because a
/// bare 256 next to a panel-sized buffer reads like a width.
const MAX_INPUT_BODY: usize = 256; // not-a-panel-dimension
/// The most a request line and its headers may take together.
const MAX_HEAD: u64 = 16 * 1024;

/// Cap on a POST body naming one app to install or remove. A path under the apps
/// folder, so larger than a key event and still nothing worth allocating for.
const MAX_ACTION_BODY: usize = 1024; // not-a-panel-dimension

/// Cap on a POST /tunnel/import body (WireGuard .conf, sing-box JSON, or proxy URI).
const MAX_TUNNEL_BODY: usize = 32 * 1024;

const HEADER: usize = 8;

/// How long a still screen goes without sending anything before a heartbeat does.
/// The page counts 3s of silence as no signal, so this is what bounds how soon a
/// viewer sees a device go away.
const HEARTBEAT: Duration = Duration::from_secs(1);

/// How old, by the device's clock, a key press may arrive and still be acted on.
/// A press sent while the link was down sits in the browser's TCP queue and lands
/// when the link returns, by then a press nobody meant any more. The page gives the
/// stream as long before it calls the link lost.
const STALE_INPUT_MS: i32 = 3000;

/// How many frames may wait to be sent. Three is enough to carry a 30ms flash
/// through a 33ms send interval without letting a stalled viewer accumulate
/// megabytes.
const QUEUE_DEPTH: usize = 3;

/// One viewer's pending frames, oldest first.
///
/// Per viewer, not shared. A single queue read with `pop_front` hands each frame
/// to whichever pump wakes first, so two viewers each see about half the frames
/// and a reconnecting one steals from the other. That is exactly the hazard the
/// note below describes for a damage accumulator, and a shared queue has it too:
/// a browser tab that reloads leaves its old connection alive until it errors, so
/// in normal use there are often two.
struct ViewerQueue {
    id: u32,
    frames: Mutex<std::collections::VecDeque<StoredFrame>>,
    ready: Condvar,
}

struct Shared {
    approvals: approval::Approvals,
    /// The registered viewers, each with its own queue.
    ///
    /// Deliberately not a damage accumulator. Per-frame damage sounds like the
    /// thrifty choice, but a single shared accumulator is consumed by whichever
    /// viewer reads first, so a second viewer, or one that reconnects, gets a
    /// partial screen or nothing at all. A whole 256x144 greyscale frame is
    /// 36864 bytes, and at the 30fps cap that is 1.1 MB/s, which is free on any
    /// link this device has. Correctness is worth more than the bandwidth.
    ///
    /// A short queue per viewer rather than a single slot, because the UI has
    /// states that live for less than one send interval: a soft button's press
    /// flash is 30ms against a 33ms cadence, so storing only the newest frame
    /// overwrites the pressed frame before any viewer sees it. That looked like the
    /// press state failing intermittently, and looked different per row because
    /// animated icons commit every 200ms and shift the sender's phase. Keeping a
    /// couple of frames means a state that appeared and vanished is still
    /// transmitted, in order.
    viewer_queues: Mutex<Vec<Arc<ViewerQueue>>>,
    /// The last frame committed, kept so a viewer that connects to a still screen
    /// is handed the screen as it stands.
    ///
    /// Counting arrivals in the render loop covers the same case, but only when
    /// the count changes between two passes: a tab that reloads, or one that
    /// replaces another, leaves the count where it was and the newcomer waits for
    /// the screen to move. Priming at registration does not depend on the loop
    /// noticing anything.
    last: Mutex<Option<StoredFrame>>,
    generation: AtomicU64,
    viewers: AtomicUsize,
    dark: AtomicBool,
    /// What the device's millisecond clock counts from. Every heartbeat carries it,
    /// and the page stamps each key event with its reading of it.
    epoch: Instant,
    /// Keys whose press came too late and was dropped, by viewer, so their release
    /// is too.
    dropped: Mutex<Vec<(u32, u16)>>,
    /// What the panel currently has running, refreshed by the render loop.
    ///
    /// The page can remove an app, and removing one that is running is refused
    /// here for the same reason it is refused on the panel: the process holds its
    /// files open and its window on the glass. Only the loop knows what is
    /// running, so it says so rather than this side guessing.
    running: Mutex<Vec<String>>,
    /// An app the page has asked to start, by key, waiting for the loop to take it.
    ///
    /// Not started here: launching means checking the runtime, offering to install
    /// what is missing, and hosting the window, none of which this thread can do.
    /// The loop runs it through the same path a key press does. One slot, because
    /// the panel shows one app at a time and a queue of them would be a queue of
    /// screens nobody asked for.
    launch: Mutex<Option<String>>,
    /// Set when the page has installed or removed something.
    ///
    /// The loop keeps its own list of apps and would otherwise go on offering one
    /// that has just been deleted from underneath it. It clears this when it has
    /// looked again.
    apps_changed: AtomicBool,
    /// Set when `RemoteView` is dropped so accept threads and stream pumps exit immediately.
    stopped: AtomicBool,
    proxy: proxy::ProxyPivot,
}

#[derive(Clone)]
pub struct AuthConfig {
    pub pin: String,
    session_token: String,
    pub usb_only: bool,
    tls: Option<Arc<rustls::ServerConfig>>,
}

impl AuthConfig {
    pub fn new(pin: String, usb_only: bool) -> Self {
        Self { pin, session_token: String::new(), usb_only, tls: None }
    }

    /// An installed certificate makes HTTPS mandatory, including PIN login.
    pub fn with_tls(mut self, dir: &std::path::Path) -> std::io::Result<Self> {
        self.tls = Some(tls::config(&dir.join("fullchain.pem"), &dir.join("privkey.pem"))?);
        Ok(self)
    }
}

fn random_hex_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(bytes)))
}

/// Wrong PINs, counted across every connection.
struct Guesses {
    wrong: u32,
    locked_until: Option<std::time::Instant>,
}

static GUESSES: Mutex<Guesses> = Mutex::new(Guesses { wrong: 0, locked_until: None });

/// A wrong PIN costs a second, for every connection at once.
const WRONG_PIN_WAIT: Duration = Duration::from_secs(1);
/// This many wrong PINs in a row stop all logins for `LOCKOUT`.
const WRONG_PINS_ALLOWED: u32 = 10;
const LOCKOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, PartialEq, Eq)]
enum Login {
    Ok,
    Wrong,
    /// Too many wrong PINs: logins stop for this many more seconds.
    Locked(u64),
}

/// Check a PIN, one attempt at a time across all connections. The lock is held
/// through the wait after a wrong PIN, so parallel connections cannot guess faster.
fn try_pin(submitted: &str, pin: &str, wait: Duration) -> Login {
    let mut g = GUESSES.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if let Some(until) = g.locked_until {
        if now < until {
            return Login::Locked((until - now).as_secs() + 1);
        }
        g.locked_until = None;
    }
    if ct_eq(submitted, pin) {
        g.wrong = 0;
        return Login::Ok;
    }
    g.wrong += 1;
    if g.wrong >= WRONG_PINS_ALLOWED {
        g.wrong = 0;
        g.locked_until = Some(now + LOCKOUT);
        eprintln!("remote view    {WRONG_PINS_ALLOWED} wrong PINs: logins stopped for 5 minutes");
    }
    std::thread::sleep(wait);
    Login::Wrong
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() || ab.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Clone)]
struct StoredFrame {
    pixels: Vec<Gray8>,
    w: u16,
    h: u16,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct RawKeyEvent {
    pub evdev: u16,
    pub down: bool,
    pub ch: Option<char>,
    /// A synthetic release on browser blur must never act as a tap.
    pub cancelled: bool,
    pub received_at: Instant,
    pub source_time: Option<Duration>,
}

pub struct RemoteView {
    https: bool,
    shared: Arc<Shared>,
    events: Receiver<KeyEvent>,
    raw_events: Receiver<(u32, RawKeyEvent)>,
    addr: std::net::SocketAddr,
    doors: Vec<Arc<Door>>,
    /// Interfaces that refused a listener, so that the log says it once.
    refused: Vec<Private>,
    service: Arc<Service>,
    last_viewers: usize,
    /// Each key that is down, with the id of the viewer that holds it.
    held: Vec<(u32, u16)>,
}

impl Drop for RemoteView {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.proxy.stop();
        {
            let viewers = self.shared.viewer_queues.lock().unwrap_or_else(|e| e.into_inner());
            for viewer in viewers.iter() {
                viewer.ready.notify_all();
            }
        }
        self.doors.iter().for_each(|door| door.close());
    }
}

/// A listener with the connections that came in through it.
struct Door {
    socket: TcpListener,
    /// The interface it is bound to, in USB mode.
    place: Option<Private>,
    is_closed: AtomicBool,
    connections: Mutex<Vec<std::sync::Weak<TcpStream>>>,
}

impl Door {
    fn new(socket: TcpListener, place: Option<Private>) -> Arc<Self> {
        Arc::new(Self {
            socket,
            place,
            is_closed: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
        })
    }

    /// The kernel let only packets from a tunnel in. Their source can be any address.
    fn is_tunnel(&self) -> bool {
        self.place.as_ref().is_some_and(|place| place.is_tunnel)
    }

    /// `false` when the door closed in the meantime.
    fn admit(&self, connection: &Arc<TcpStream>) -> bool {
        let mut connections = self.connections.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_closed.load(Ordering::SeqCst) {
            return false;
        }
        connections.retain(|c| c.strong_count() > 0);
        connections.push(Arc::downgrade(connection));
        true
    }

    /// Ends every transport too, including idle Desktop WebSockets.
    fn close(&self) {
        use std::os::fd::AsRawFd;
        self.is_closed.store(true, Ordering::SeqCst);
        let connections = self.connections.lock().unwrap_or_else(|e| e.into_inner());
        for connection in connections.iter().filter_map(|c| c.upgrade()) {
            let _ = connection.shutdown(std::net::Shutdown::Both);
        }
        // A connection from this process would arrive over lo and cannot wake an accept bound
        // to another device. Shut down the socket directly.
        // SAFETY: the socket stays open as long as `self`.
        unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

struct Service {
    shared: Arc<Shared>,
    tx: Sender<KeyEvent>,
    raw_tx: Sender<(u32, RawKeyEvent)>,
    assets: PathBuf,
    auth: Option<AuthConfig>,
}

impl Service {
    fn open(self: &Arc<Self>, door: &Arc<Door>) -> std::io::Result<()> {
        let (door, service) = (door.clone(), self.clone());
        std::thread::Builder::new()
            .name("remote-accept".into())
            .spawn(move || accept_loop(&door, &service))
            .map(drop)
    }
}

// Linux accepts packets for local IPs on other interfaces too. Apply the
// ingress restriction before listen(), even for a peer with a private source IP.
fn private_listener(place: &Private, port: u16) -> std::io::Result<TcpListener> {
    use std::io::Error;
    use std::os::fd::FromRawFd;

    let device = place.device.as_bytes_with_nul();
    let sock = libc::sockaddr_in {
        sin_family: libc::AF_INET as _,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr { s_addr: u32::from_ne_bytes(place.ip.octets()) },
        sin_zero: [0; 8],
    };
    // SAFETY: fd is owned by listener immediately on success. All option
    // buffers and the IPv4 sockaddr remain live through their system calls.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let listener = TcpListener::from_raw_fd(fd);
        let yes: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            device.as_ptr().cast(),
            device.len() as _,
        ) != 0
            || libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                (&yes as *const libc::c_int).cast(),
                size_of_val(&yes) as _,
            ) != 0
            || libc::bind(fd, (&sock as *const libc::sockaddr_in).cast(), size_of_val(&sock) as _)
                != 0
            || libc::listen(fd, 64) != 0
        {
            return Err(Error::last_os_error());
        }
        Ok(listener)
    }
}

/// USB mode starts on loopback. [`RemoteView::follow_interfaces`] opens the rest.
fn loopback_listener(addr: &str) -> std::io::Result<TcpListener> {
    match addr.parse::<std::net::SocketAddrV4>() {
        Ok(addr) if *addr.ip() == std::net::Ipv4Addr::LOCALHOST => {
            private_listener(&Private::loopback(), addr.port())
        }
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "USB mode starts on 127.0.0.1 only",
        )),
    }
}

impl RemoteView {
    /// Bind and start serving (unauthenticated; used by local tests and explicit `--remote`).
    pub fn bind(addr: &str, assets: PathBuf) -> std::io::Result<Self> {
        Self::bind_secured(&[addr], assets, None)
    }

    /// Bind one or more addresses with optional PIN/cookie authentication. In USB mode, give only
    /// the loopback address: the USB port and the tunnels use the same port.
    pub fn bind_secured(
        addrs: &[&str],
        assets: PathBuf,
        mut auth: Option<AuthConfig>,
    ) -> std::io::Result<Self> {
        if let Some(cfg) = auth.as_mut() {
            cfg.session_token = random_hex_token()?;
        }
        // A Desktop tab left open by an earlier czctl has nobody serving it now.
        vnc::reset();
        let private = auth.as_ref().is_some_and(|cfg| cfg.usb_only);
        let mut doors = Vec::new();
        let mut last_err = None;
        for addr in addrs {
            match if private { loopback_listener(addr) } else { TcpListener::bind(addr) } {
                Ok(l) => doors.push(Door::new(l, private.then(Private::loopback))),
                Err(e) => last_err = Some(e),
            }
        }
        if doors.is_empty() {
            return Err(last_err.unwrap_or_else(|| std::io::Error::other("no addresses to bind")));
        }

        let addr = doors[0].socket.local_addr()?;

        let shared = Arc::new(Shared {
            approvals: approval::Approvals::default(),
            generation: AtomicU64::new(0),
            viewers: AtomicUsize::new(0),
            dark: AtomicBool::new(false),
            epoch: Instant::now(),
            dropped: Mutex::new(Vec::new()),
            viewer_queues: Mutex::new(Vec::new()),
            last: Mutex::new(None),
            running: Mutex::new(Vec::new()),
            launch: Mutex::new(None),
            apps_changed: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            proxy: proxy::ProxyPivot::new(),
        });
        let (tx, events) = mpsc::channel();
        let (raw_tx, raw_events) = mpsc::channel();

        let https = auth.as_ref().is_some_and(|cfg| cfg.tls.is_some());
        let service = Arc::new(Service { shared: shared.clone(), tx, raw_tx, assets, auth });
        for door in &doors {
            service.open(door)?;
        }
        let mut view = Self {
            https,
            shared,
            events,
            raw_events,
            addr,
            doors,
            refused: Vec::new(),
            service,
            last_viewers: 0,
            held: Vec::new(),
        };
        view.follow_interfaces();
        Ok(view)
    }

    pub fn https(&self) -> bool {
        self.https
    }

    pub fn bound_count(&self) -> usize {
        self.doors.len()
    }

    /// In USB mode, listens on the USB port and on each tunnel that came up since, and no longer
    /// on the ones that are gone. Browsers on the other interfaces stay connected.
    pub fn follow_interfaces(&mut self) {
        if self.service.auth.as_ref().is_some_and(|cfg| cfg.usb_only) {
            self.follow(netif::private_addresses());
        }
    }

    fn follow(&mut self, now: Vec<Private>) {
        self.doors.retain(|door| {
            let Some(place) = door.place.as_ref().filter(|p| **p != Private::loopback()) else {
                return true;
            };
            let stays = now.contains(place);
            if !stays {
                door.close();
                eprintln!("remote view    closed on {}", place.device.to_string_lossy());
            }
            stays
        });
        self.refused.retain(|place| now.contains(place));
        for place in now {
            if self.doors.iter().any(|door| door.place.as_ref() == Some(&place)) {
                continue;
            }
            let name = place.device.to_string_lossy().into_owned();
            let door = private_listener(&place, self.addr.port())
                .map(|socket| Door::new(socket, Some(place.clone())));
            match door.and_then(|door| self.service.open(&door).map(|()| door)) {
                Ok(door) => {
                    eprintln!("remote view    open on {name} at {}", place.ip);
                    self.refused.retain(|refused| *refused != place);
                    self.doors.push(door);
                }
                Err(e) if !self.refused.contains(&place) => {
                    eprintln!("remote view    not open on {name}: {e}");
                    self.refused.push(place);
                }
                Err(_) => {}
            }
        }
    }

    /// Pop the next direct PC keyboard event (`{"evdev": code, "down": bool, "ch": "..."}`).
    /// A key comes up when the last viewer that holds it lets go, or is gone.
    pub fn poll_raw(&mut self) -> Option<RawKeyEvent> {
        while let Ok((viewer, ev)) = self.raw_events.try_recv() {
            self.held.retain(|&held| held != (viewer, ev.evdev));
            if ev.down {
                self.held.push((viewer, ev.evdev));
                return Some(ev);
            }
            if !self.is_held(ev.evdev) {
                return Some(ev);
            }
        }
        if self.held.is_empty() {
            return None;
        }
        let viewers = self.shared.viewer_queues.lock().unwrap_or_else(|e| e.into_inner());
        let gone = |viewer| viewers.iter().all(|v| v.id != viewer);
        while let Some(at) = self.held.iter().position(|&(viewer, _)| gone(viewer)) {
            let (_, evdev) = self.held.swap_remove(at);
            if !self.is_held(evdev) {
                return Some(RawKeyEvent {
                    evdev,
                    down: false,
                    ch: None,
                    cancelled: true,
                    received_at: Instant::now(),
                    source_time: None,
                });
            }
        }
        None
    }

    fn is_held(&self, evdev: u16) -> bool {
        self.held.iter().any(|&(_, code)| code == evdev)
    }

    /// Tell the page what is running, so it refuses to remove one of them.
    ///
    /// Called from the render loop, which is the only place that knows. Cheap
    /// enough to call every pass: it replaces a short vector of names.
    pub fn set_running(&self, names: Vec<String>) {
        if let Ok(mut running) = self.shared.running.lock() {
            *running = names;
        }
    }

    pub fn set_dark(&self, dark: bool) {
        if self.shared.dark.swap(dark, Ordering::SeqCst) == dark {
            return;
        }
        let viewers = self.shared.viewer_queues.lock().unwrap_or_else(|e| e.into_inner());
        for viewer in viewers.iter() {
            // Locked, so a pump between its check and its wait cannot miss this.
            let _queue = viewer.frames.lock().unwrap_or_else(|e| e.into_inner());
            viewer.ready.notify_all();
        }
    }

    pub fn dark(&self) -> bool {
        self.shared.dark.load(Ordering::SeqCst)
    }

    /// The app the page asked to start, if any. Taking it clears it.
    pub fn take_launch(&self) -> Option<String> {
        self.shared.launch.lock().ok().and_then(|mut slot| slot.take())
    }

    /// Whether the page has installed or removed something since this was asked.
    ///
    /// Taking it clears it, so the loop rediscovers once per change rather than
    /// once per pass forever after.
    pub fn take_apps_changed(&self) -> bool {
        self.shared.apps_changed.swap(false, Ordering::Relaxed)
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.addr
    }

    pub fn viewers(&self) -> usize {
        self.shared.viewers.load(Ordering::Relaxed)
    }

    /// True once per viewer arrival.
    ///
    /// A still screen produces no commits, so a browser opened mid-idle would
    /// otherwise see nothing at all until something moved. The render loop
    /// answers this by re-committing the frame it already has.
    pub fn take_new_viewer(&mut self) -> bool {
        let now = self.viewers();
        let arrived = now > self.last_viewers;
        self.last_viewers = now;
        arrived
    }
}

impl FrameSink for RemoteView {
    fn commit(&mut self, frame: Frame<'_>, _damage: Rect) -> std::io::Result<()> {
        // Nobody watching: do no work at all. This is what lets the view be
        // compiled into flipctl without costing anything when unused.
        if self.shared.viewers.load(Ordering::Relaxed) == 0 {
            return Ok(());
        }

        let mut last = self.shared.last.lock().unwrap_or_else(|e| e.into_inner());
        // With an app in front the shell commits the screen 40 times a second. Sent
        // unchanged, that fills a Wi-Fi link, and the keys typed wait behind it.
        if last
            .as_ref()
            .is_some_and(|l| (l.w, l.h) == (frame.w, frame.h) && l.pixels == frame.pixels)
        {
            return Ok(());
        }
        let stored = StoredFrame { pixels: frame.pixels.to_vec(), w: frame.w, h: frame.h };
        // Before the queues, so a viewer that joins now starts from this frame.
        *last = Some(stored.clone());
        drop(last);
        {
            let viewers = self.shared.viewer_queues.lock().unwrap_or_else(|e| e.into_inner());
            for viewer in viewers.iter() {
                let mut queue = viewer.frames.lock().unwrap_or_else(|e| e.into_inner());
                // Bounded: a viewer that stalls must not grow this without limit.
                // When it is full the oldest goes, because the newest screen
                // matters more than a complete history.
                if queue.len() >= QUEUE_DEPTH {
                    queue.pop_front();
                }
                queue.push_back(stored.clone());
                viewer.ready.notify_all();
            }
        }

        self.shared.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

impl InputSource for RemoteView {
    fn poll(&mut self) -> Option<KeyEvent> {
        self.events.try_recv().ok()
    }
}

fn accept_loop(door: &Arc<Door>, service: &Arc<Service>) {
    for stream in door.socket.incoming() {
        if door.is_closed.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        let (door, service) = (door.clone(), service.clone());
        // One thread per connection. A viewer holds its /stream open, so this is
        // one long-lived thread per browser tab plus short-lived ones for the
        // page, the photo and each key press.
        let _ = std::thread::Builder::new().name("remote-conn".into()).spawn(move || {
            let _ = serve(stream, &door, &service);
        });
    }
}

const SYSTEM_ASSETS_DIR: &str = "/usr/share/czctl/assets/remote";
const ASSETS_ENV: &str = "CZ_REMOTE_ASSETS_DIR";

pub(super) fn resolve_assets_dir(assets: &std::path::Path) -> PathBuf {
    if let Some(dir) = std::env::var_os(ASSETS_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if !assets.as_os_str().is_empty() && assets.is_dir() {
        return assets.to_path_buf();
    }
    let system = std::path::Path::new(SYSTEM_ASSETS_DIR);
    if system.is_dir() {
        return system.to_path_buf();
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/remote")
}

fn read_remote_asset(assets: &std::path::Path, rel: &str) -> Option<Vec<u8>> {
    let safe = !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.split('/').any(|part| part.is_empty() || part == "." || part == "..");
    if !safe {
        return None;
    }
    std::fs::read(resolve_assets_dir(assets).join(rel)).ok()
}

fn read_remote_text(assets: &std::path::Path, rel: &str) -> Option<String> {
    String::from_utf8(read_remote_asset(assets, rel)?).ok()
}

fn read_licensed_js(assets: &std::path::Path, license_rel: &str, js_rel: &str) -> Option<Vec<u8>> {
    let js = read_remote_asset(assets, js_rel)?;
    let Some(license) = read_remote_text(assets, license_rel) else {
        return Some(js);
    };
    let mut out = Vec::with_capacity(license.len() + js.len() + 8);
    out.extend_from_slice(b"/* ");
    out.extend_from_slice(license.as_bytes());
    out.extend_from_slice(b" */\n");
    out.extend_from_slice(&js);
    Some(out)
}

fn write_asset_page(stream: &mut Wire, assets: &std::path::Path, rel: &str) -> std::io::Result<()> {
    match read_remote_asset(assets, rel) {
        Some(html) => write_response(stream, "200 OK", "text/html; charset=utf-8", &html),
        None => write_response(
            stream,
            "503 Service Unavailable",
            "text/plain; charset=utf-8",
            b"Web KVM static assets unavailable",
        ),
    }
}

/// The Terminal page. In LAN mode it says how to connect, as the shell is USB only.
fn terminal_page(assets: &std::path::Path, usb_only: bool) -> Option<String> {
    let page = read_remote_text(assets, "terminal.html")?;
    Some(if usb_only { page } else { page.replacen("data-mode=\"usb\"", "data-mode=\"lan\"", 1) })
}

fn is_usb_or_loopback_peer(addr: std::net::SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback()
                || (v4.octets()[0] == 10 && v4.octets()[1] == 55 && v4.octets()[2] == 0)
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.is_loopback()
                    || (v4.octets()[0] == 10 && v4.octets()[1] == 55 && v4.octets()[2] == 0);
            }
            false
        }
    }
}

fn strip_port(host: &str) -> &str {
    let h = host.trim();
    if let Some(rest) = h.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &h[..=end + 1];
        }
        return h;
    }
    match h.rsplit_once(':') {
        Some((base, port)) if !base.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => {
            base
        }
        _ => h,
    }
}

fn is_allowed_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    let bare = strip_port(host);
    if bare.starts_with('[') && bare.ends_with(']') {
        return bare[1..bare.len() - 1].parse::<std::net::Ipv6Addr>().is_ok();
    }
    if bare.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    let lower = bare.to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".local")
}

fn origin_matches_host(origin: &str, host: &str) -> bool {
    let rest = origin
        .trim()
        .strip_prefix("http://")
        .or_else(|| origin.trim().strip_prefix("https://"))
        .unwrap_or("");
    let origin_authority = rest.split('/').next().unwrap_or("");
    !origin_authority.is_empty() && origin_authority.eq_ignore_ascii_case(host.trim())
}

fn has_valid_cookie(cookie_hdr: &str, name: &str, expected_token: &str) -> bool {
    for part in cookie_hdr.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name && ct_eq(v.trim(), expected_token) {
                return true;
            }
        }
    }
    false
}

fn serve(mut stream: TcpStream, door: &Door, service: &Service) -> std::io::Result<()> {
    let Service { shared, tx, raw_tx, assets, auth } = service;
    let auth = auth.as_ref();
    // A peer in a tunnel can have any address, also one of the USB network.
    let peer_usb_or_local =
        !door.is_tunnel() && stream.peer_addr().is_ok_and(is_usb_or_loopback_peer);
    if let Some(cfg) = auth {
        if cfg.usb_only && !peer_usb_or_local && !door.is_tunnel() {
            return write_response(&mut stream, "403 Forbidden", "text/plain", b"usb/local only");
        }
    }

    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(12)))?;
    let tls = auth.and_then(|cfg| cfg.tls.as_ref());
    let socket = Arc::new(stream);
    if !door.admit(&socket) {
        return Ok(());
    }
    let mut stream = Wire::open(socket, tls)?;
    let secure = stream.secure();
    let cookie_name = if secure { "__Host-cz_kvm" } else { "cz_kvm" };
    let secure_flag = if secure { "; Secure" } else { "" };
    let mut reader = BufReader::new(stream.clone());

    let mut head = reader.by_ref().take(MAX_HEAD);
    let mut request = String::new();
    if head.read_line(&mut request)? == 0 {
        return Ok(());
    }
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();

    let mut content_length = 0usize;
    let mut host_hdr = String::new();
    let mut origin_hdr = String::new();
    let mut cookie_hdr = String::new();
    let mut approval_id = String::new();
    let mut upgrade = false;
    let mut ws_key = String::new();
    let mut ws_protocols = String::new();
    loop {
        let mut line = String::new();
        if head.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("host") {
                host_hdr = v.to_string();
            } else if k.eq_ignore_ascii_case("origin") {
                origin_hdr = v.to_string();
            } else if k.eq_ignore_ascii_case("x-cz-request") {
                approval_id = v.to_string();
            } else if k.eq_ignore_ascii_case("upgrade") {
                upgrade = v.eq_ignore_ascii_case("websocket");
            } else if k.eq_ignore_ascii_case("sec-websocket-key") {
                ws_key = v.to_string();
            } else if k.eq_ignore_ascii_case("sec-websocket-protocol") {
                ws_protocols = v.to_string();
            } else if k.eq_ignore_ascii_case("cookie") {
                if !cookie_hdr.is_empty() {
                    cookie_hdr.push_str("; ");
                }
                cookie_hdr.push_str(v);
            }
        }
    }
    // Without its end, a request could be missing the very header that forbids it.
    if head.limit() == 0 {
        return write_response(
            &mut stream,
            "431 Request Header Fields Too Large",
            "text/plain",
            b"request too large",
        );
    }

    let path = target.split('?').next().unwrap_or("/");

    if let Some(cfg) = auth {
        // The PAC fetcher of an OS or browser sends no session cookie and trusts no local CA.
        let pac_usb_bypass = method == "GET" && path == "/proxy.pac" && peer_usb_or_local;
        if tls.is_some() && !secure && !pac_usb_bypass {
            return write_response(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"This device uses HTTPS. Open https:// followed by the device address and :8899.",
            );
        }
        if !is_allowed_host(&host_hdr) && !stream.matches_name(strip_port(&host_hdr)) {
            return write_response(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"forbidden host header",
            );
        }
        // A WebSocket is a GET that carries input, so it is held to the same rule.
        let writes = method == "POST" || !ws_key.is_empty();
        let forbidden = if secure {
            (writes || !origin_hdr.is_empty()) && origin_hdr != format!("https://{host_hdr}")
        } else {
            writes && !origin_hdr.is_empty() && !origin_matches_host(&origin_hdr, &host_hdr)
        };
        if forbidden {
            return write_response(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"cross-origin request blocked",
            );
        }

        if method == "POST" && path == "/login" {
            let mut body = vec![0; content_length.min(MAX_INPUT_BODY)];
            reader.read_exact(&mut body)?;
            let text = String::from_utf8_lossy(&body);
            let submitted = field(&text, "pin")
                .or_else(|| text.trim().strip_prefix("pin=").map(|s| s.trim().to_string()))
                .unwrap_or_default();
            let login = try_pin(submitted.trim(), &cfg.pin, WRONG_PIN_WAIT);
            if let Login::Locked(secs) = login {
                let said = format!("Too many wrong PINs. Try again in {} min.", secs.div_ceil(60));
                return write_response(
                    &mut stream,
                    "429 Too Many Requests",
                    "text/plain",
                    said.as_bytes(),
                );
            }
            if login == Login::Ok {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Set-Cookie: {cookie_name}={}; Path=/; HttpOnly; SameSite=Strict{secure_flag}\r\n\
                     Content-Length: 11\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n\
                     {{\"ok\":true}}",
                    cfg.session_token
                )?;
                return stream.flush();
            }
            return write_response(&mut stream, "401 Unauthorized", "text/plain", b"invalid pin");
        }

        if method == "POST" && path == "/logout" {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\
                 Set-Cookie: {cookie_name}=; Max-Age=0; Path=/; HttpOnly; SameSite=Strict{secure_flag}\r\n\
                 Content-Length: 2\r\nCache-Control: no-store\r\nConnection: close\r\n\r\nok"
            )?;
            return stream.flush();
        }

        if !pac_usb_bypass && !has_valid_cookie(&cookie_hdr, cookie_name, &cfg.session_token) {
            if method == "GET"
                && matches!(
                    path,
                    "/" | "/index.html"
                        | "/device"
                        | "/apps"
                        | "/apps.html"
                        | "/desktop"
                        | "/terminal"
                )
            {
                return write_asset_page(&mut stream, assets, "login.html");
            }
            return write_response(
                &mut stream,
                "401 Unauthorized",
                "text/plain",
                b"pin authentication required",
            );
        }
    }
    // Require TLS on this connection and a PIN-authenticated session. A proxy
    // header, a private IP or the explicit --remote listener cannot enable this.
    if path.starts_with("/sudo/") {
        if !secure || auth.is_none() {
            return write_response(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"HTTPS login required",
            );
        }
        return match (method.as_str(), path) {
            ("GET", "/sudo/events") => approval::events(&mut stream, shared),
            ("POST", "/sudo/answer" | "/sudo/cancel") => approval::respond(
                &mut stream,
                &mut reader,
                shared,
                &approval_id,
                content_length,
                path == "/sudo/cancel",
            ),
            _ => write_response(&mut stream, "404 Not Found", "text/plain", b"Not found"),
        };
    }
    // The shared script's URL carries a version, and the pages are rewritten to
    // request that exact one.
    //
    // Changing the cache header alone does not help a browser that already cached
    // the old copy: it keeps using it until the original lifetime expires. When
    // that stale copy predates a function the page calls, the page's script throws
    // on load and nothing renders at all, which looks like the stream being broken
    // rather than a caching problem. A versioned URL cannot be answered from a
    // cache entry for a different version.
    match (method.as_str(), path) {
        // The screen in the device picture is the default view. /device is kept as
        // an alias so older links do not break.
        ("GET", "/") | ("GET", "/index.html") | ("GET", "/device") => {
            write_asset_page(&mut stream, assets, "page.html")
        }
        // Shared browser code, so a fix cannot land in one page and not the other.
        //
        // Revalidated, never held: a day-long cache meant a browser kept running
        // the copy it had long after the device had a new one, and the page then
        // called a function that was not there yet, which reads as a view that
        // never connects. The file is 7KB, so a conditional request costs nothing
        // worth saving. A query string is accepted so an old page still resolves.
        ("GET", path) if path == "/remote.js" || path.starts_with("/remote.js?") => {
            match read_remote_asset(assets, "remote.js") {
                Some(js) => {
                    write_cached(&mut stream, "application/javascript; charset=utf-8", &js, 0)
                }
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        // The app manager, as a page: what the device has installed beside what the
        // catalogue offers it. A reader, not a second set of controls; installing is
        // still the panel's business.
        ("GET", "/apps") | ("GET", "/apps.html") => {
            write_asset_page(&mut stream, assets, "apps.html")
        }
        // The lists, answered from the same code the panel reads them with, and each on
        // its own: what is installed must not wait for a server.
        //
        // The online ones are a network round trip, taken on this connection's own
        // thread: a viewer waits for their page, and nothing the panel is doing
        // waits for them.
        ("GET", "/apps.json") => write_response(
            &mut stream,
            "200 OK",
            "application/json; charset=utf-8",
            installed_json().as_bytes(),
        ),
        ("GET", "/apps/catalog.json") => write_response(
            &mut stream,
            "200 OK",
            "application/json; charset=utf-8",
            catalog_json().as_bytes(),
        ),
        ("GET", "/apps/store.json") => write_response(
            &mut stream,
            "200 OK",
            "application/json; charset=utf-8",
            crate::m5_store::json().as_bytes(),
        ),
        ("GET", "/net/interfaces") => write_response(
            &mut stream,
            "200 OK",
            "application/json; charset=utf-8",
            netif::interfaces_json().as_bytes(),
        ),
        ("GET", "/proxy.pac") => {
            let pac = shared.proxy.pac();
            write_response(
                &mut stream,
                "200 OK",
                "application/x-ns-proxy-autoconfig",
                pac.as_bytes(),
            )
        }
        ("GET", "/proxy/status") => {
            let status = shared.proxy.status();
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                status.to_json(true).as_bytes(),
            )
        }
        ("POST", "/proxy/toggle") => {
            if let Some(cfg) = auth {
                if !secure && (!cfg.usb_only || origin_hdr != format!("http://{host_hdr}")) {
                    return write_response(
                        &mut stream,
                        "403 Forbidden",
                        "text/plain",
                        b"Use HTTPS or USB mode",
                    );
                }
            }
            if content_length > MAX_ACTION_BODY {
                return write_response(
                    &mut stream,
                    "413 Payload Too Large",
                    "text/plain",
                    b"Action too large",
                );
            }
            let mut body = vec![0; content_length];
            if content_length > 0 {
                reader.read_exact(&mut body)?;
            }
            let want = parse_proxy_toggle(&body);
            let answer = match shared.proxy.set_enabled(want) {
                Ok(status) => status.to_json(true),
                Err(status) => status.to_json(false),
            };
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                answer.as_bytes(),
            )
        }
        // An installed app's icon, the PNG its row on the panel draws, by the key
        // apps.json gave it. Revalidated rather than held: a redeployed app brings a
        // new one under the same key.
        ("GET", "/apps/icon") => {
            let key = target.split_once("?key=").and_then(|(_, k)| crate::ipc::percent_decode(k));
            match key.as_deref().and_then(app_icon) {
                Some(png) => write_cached(&mut stream, "image/png", &png, 0),
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"no icon"),
            }
        }
        ("GET", "/stream") => stream_frames(stream, shared, viewer_id(&target)),
        ("GET", "/terminal") => match terminal_page(assets, auth.is_some_and(|cfg| cfg.usb_only)) {
            Some(html) => {
                write_response(&mut stream, "200 OK", "text/html; charset=utf-8", html.as_bytes())
            }
            None => write_response(
                &mut stream,
                "503 Service Unavailable",
                "text/plain; charset=utf-8",
                b"Web KVM static assets unavailable",
            ),
        },
        ("GET", "/terminal/ws") => {
            // Require a listener of USB mode, which is bound to lo, usb0 or a tunnel before
            // listen(). Never trust a source address on the LAN listener. A tunnel gets no
            // rule of its own: its network can reach SSH on the device as well.
            let scheme = if secure { "https" } else { "http" };
            if !auth.is_some_and(|cfg| cfg.usb_only)
                || origin_hdr != format!("{scheme}://{host_hdr}")
                || !upgrade
                || ws_key.len() != 24
            {
                return write_response(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain",
                    b"Use Web KVM USB mode and log in over USB-C or a tunnel.",
                );
            }
            let session = target.strip_prefix("/terminal/ws?session=").unwrap_or_default();
            terminal::bridge(stream, reader, &ws_key, session)
        }
        ("GET", "/terminal/xterm.js") => {
            match read_licensed_js(assets, "xterm/LICENSE-xterm", "xterm/xterm.js") {
                Some(js) => write_cached(&mut stream, "application/javascript", &js, 0),
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        ("GET", "/terminal/addon-fit.js") => {
            match read_licensed_js(assets, "xterm/LICENSE-addon-fit", "xterm/addon-fit.js") {
                Some(js) => write_cached(&mut stream, "application/javascript", &js, 0),
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        ("GET", "/terminal/xterm.css") => match read_remote_asset(assets, "xterm/xterm.css") {
            Some(css) => write_cached(&mut stream, "text/css", &css, 0),
            None => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
        },
        // The Kali desktop in the browser: the page, noVNC, and the
        // WebSocket that carries noVNC to wayvnc.
        ("GET", "/desktop") => write_asset_page(&mut stream, assets, "desktop.html"),
        ("GET", "/vnc") if !ws_key.is_empty() => {
            let keyboard =
                target.split_once('?').is_some_and(|(_, q)| q.split('&').any(|p| p == "kbd=1"));
            stream.set_read_timeout(None)?;
            vnc::bridge(stream, &ws_key, &ws_protocols, keyboard)
        }
        // The Desktop tab stopped fitting the desktop to its window.
        ("POST", "/vnc/size") => {
            crate::desktop::reset_headless_size();
            write_response(&mut stream, "204 No Content", "text/plain", b"")
        }
        ("GET", path) if path.starts_with(&format!("/{}/", vnc::NOVNC_DIR)) => {
            let rel = &path[vnc::NOVNC_DIR.len() + 2..];
            match vnc::novnc_file(assets, rel) {
                // A year: the folder name changes with the noVNC version.
                Some(js) => write_cached(&mut stream, "text/javascript", &js, 31_536_000),
                None => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
            }
        }
        // Install and remove, each naming one app and answering when it is done.
        //
        // Synchronous, on this connection's thread: an install is a download the
        // page is waiting for, and a status it can show beats a job id it would
        // have to poll for. Nothing the panel is doing waits on either.
        ("POST", "/apps/install" | "/apps/store" | "/apps/remove" | "/apps/run") => {
            let mut body = vec![0; content_length.min(MAX_ACTION_BODY)];
            reader.read_exact(&mut body)?;
            let said = String::from_utf8_lossy(&body);
            let done = match (path, field(&said, "path"), field(&said, "key")) {
                ("/apps/install", Some(want), _) => install_one(shared, &want),
                ("/apps/store", Some(want), _) => {
                    let running = |id: &str| {
                        shared.running.lock().is_ok_and(|r| r.iter().any(|open| open == id))
                    };
                    let done = crate::m5_store::install(&want, secure, running);
                    shared.apps_changed.store(true, Ordering::Relaxed);
                    done
                }
                ("/apps/remove", _, Some(want)) => remove_one(shared, &want, secure),
                ("/apps/run", _, Some(want)) => run_one(shared, &want),
                _ => Err("no app was named".into()),
            };
            let answer = match &done {
                Ok(said) => format!("{{\"ok\":true,\"said\":\"{}\"}}", escape(said)),
                Err(why) => format!("{{\"ok\":false,\"said\":\"{}\"}}", escape(why)),
            };
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                answer.as_bytes(),
            )
        }
        ("GET", "/tunnel/status" | "/tunnel/state") | ("POST", "/tunnel/control") => {
            // USB mode pins ingress before accept. Do not infer local trust
            // from a source address or a forwarded header on the LAN listener.
            if !auth.is_some_and(|cfg| secure || cfg.usb_only)
                || (method == "POST" && !secure && origin_hdr != format!("http://{host_hdr}"))
            {
                return write_response(
                    &mut stream,
                    "403 Forbidden",
                    "text/plain",
                    b"Use HTTPS or USB mode",
                );
            }
            let response = if method == "POST" {
                if content_length > MAX_ACTION_BODY {
                    return write_response(
                        &mut stream,
                        "413 Payload Too Large",
                        "text/plain",
                        b"Action too large",
                    );
                }
                let mut body = vec![0; content_length];
                reader.read_exact(&mut body)?;
                tunnel_control(&body)
            } else {
                tunnel_status_json(path == "/tunnel/status")
            };
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                response.as_bytes(),
            )
        }
        ("POST", "/tunnel/import") => {
            if !secure || auth.is_none() {
                return write_response(
                    &mut stream,
                    "403 Forbidden",
                    "application/json; charset=utf-8",
                    b"{\"ok\":false,\"said\":\"HTTPS login required to import tunnel profiles\"}",
                );
            }
            if content_length > MAX_TUNNEL_BODY {
                return write_response(
                    &mut stream,
                    "413 Payload Too Large",
                    "application/json; charset=utf-8",
                    b"{\"ok\":false,\"said\":\"profile exceeds 32 KB limit\"}",
                );
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body)?;
            let said = String::from_utf8_lossy(&body);
            let answer = tunnel_import_json(&said);
            write_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                answer.as_bytes(),
            )
        }
        ("POST", "/input") => {
            let mut body = vec![0; content_length.min(MAX_INPUT_BODY)];
            reader.read_exact(&mut body)?;
            if let Some(raw) = parse_raw_input(&body, Instant::now()) {
                let viewer = viewer_id(&target);
                // A pasted key comes whole: a late release would make it repeat.
                let tap = raw.down && is_set(&String::from_utf8_lossy(&body), "\"tap\"");
                if fresh(shared, (viewer, raw.evdev), raw.down, tap, input_stamp(&body)) {
                    let _ = raw_tx.send((viewer, raw));
                    if tap {
                        let _ = raw_tx.send((viewer, RawKeyEvent { down: false, ch: None, ..raw }));
                    }
                }
            } else if let Some(event) = parse_input(&body) {
                let _ = tx.send(event);
            }
            write_response(&mut stream, "200 OK", "text/plain", b"ok")
        }
        _ => write_response(&mut stream, "404 Not Found", "text/plain", b"not found"),
    }
}

/// The PNG an installed app draws on its row, found by its key. An icon is 14px
/// wide and a strip of frames at most, so anything larger is not one.
fn app_icon(key: &str) -> Option<Vec<u8>> {
    const MOST: u64 = 64 * 1024;
    let apps = crate::bundle::discover_all(&crate::bundle::roots());
    let path = apps.iter().find(|a| a.key == key)?.icon_path()?;
    (std::fs::metadata(&path).ok()?.len() <= MOST).then(|| std::fs::read(&path).ok())?
}

/// What is installed, as JSON. Nothing here goes to the network.
///
/// Written by hand rather than derived, which is how the manifests behind this and
/// [`catalog_json`] are read too: each document is one fixed shape.
fn installed_json() -> String {
    use crate::app::human_size;

    let roots = crate::bundle::roots();
    let installed = crate::bundle::discover_all(&roots);
    let mut out = String::from("{\"apps\":[");
    for (i, app) in installed.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let at = if app.shipped() {
            String::from("Part of the image")
        } else if let Some(deb) = &app.deb_pkg {
            if deb.name.is_empty() {
                String::from("M5 Store")
            } else {
                format!("M5 Store ({})", deb.name)
            }
        } else {
            let mut at = String::from("Apps");
            for folder in &app.group {
                at.push('/');
                at.push_str(folder);
            }
            at
        };
        out.push_str(&format!(
            "{{\"name\":\"{}\",\"key\":\"{}\",\"location\":\"{}\",\"size\":\"{}\",\"runtime\":\"{}\",\"shipped\":{},\"icon\":{}}}",
            escape(&app.name),
            escape(&app.key),
            escape(&at),
            escape(&human_size(app.footprint().total())),
            escape(app.tag()),
            app.shipped(),
            app.icon_path().is_some_and(|p| p.is_file())
        ));
    }
    out.push_str("]}");
    out
}

/// What the catalogue on the server offers, as JSON.
fn catalog_json() -> String {
    use crate::app::human_size;

    let roots = crate::bundle::roots();
    let mut out = String::from("{\"apps\":[");
    let offered = crate::catalogue::fetch_index();
    if let Ok(offers) = &offered {
        for (i, offer) in offers.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"name\":\"{}\",\"path\":\"{}\",\"folder\":\"{}\",\"size\":\"{}\",\"runtime\":\"{}\",\"installed\":{},\"icon\":\"{}\"}}",
                escape(&offer.name),
                escape(&offer.path),
                escape(offer.folder()),
                escape(&human_size(offer.size)),
                escape(&offer.runtime),
                offer.present(&roots),
                escape(&offer.icon)
            ));
        }
    }
    out.push(']');
    if let Err(why) = &offered {
        out.push_str(&format!(",\"error\":\"{}\"", escape(&why.long())));
    }
    out.push('}');
    out
}

/// Install the catalogue entry with this path, and whatever it needs with it.
///
/// The same queue the panel builds: the runtime first, so a script is never on the
/// device ahead of what starts it. Progress goes nowhere, because the page is
/// waiting on the answer rather than watching a bar.
fn install_one(shared: &Arc<Shared>, path: &str) -> Result<String, String> {
    let offers = crate::catalogue::fetch_index()?;
    let offer = offers
        .iter()
        .find(|o| o.path == path)
        .ok_or_else(|| "the catalogue does not offer that".to_string())?;
    let roots = crate::bundle::roots();
    let installed = crate::bundle::discover_all(&roots);

    let mut queue = Vec::new();
    match crate::catalogue::needs(offer, &installed, &offers) {
        crate::catalogue::Needs::Runtime(runtime) => queue.push(runtime.clone()),
        crate::catalogue::Needs::Unavailable(runtime) => {
            return Err(format!("needs the {runtime} runtime, which is not on offer"));
        }
        crate::catalogue::Needs::Nothing => {}
    }
    queue.push(offer.clone());

    let root = crate::bundle::root();
    for item in &queue {
        let mut failed = None;
        crate::catalogue::install(item, &root, |p| {
            if let crate::fetch::Progress::Failed(why) = p {
                failed = Some(why);
            }
        });
        // Set either way: a queue that fails on its second file has its first one
        // installed, and the panel has to hear about that too.
        shared.apps_changed.store(true, Ordering::Relaxed);
        if let Some(why) = failed {
            return Err(why);
        }
    }
    Ok(match queue.len() {
        1 => format!("{} installed", offer.name),
        _ => format!("{} installed, with {}", offer.name, queue[0].name),
    })
}

/// Remove the installed app with this key.
///
/// Refused for an app the image shipped, which `uninstall` decides, and for one
/// that is running, which only the render loop knows.
fn remove_one(shared: &Arc<Shared>, key: &str, secure: bool) -> Result<String, String> {
    let roots = crate::bundle::roots();
    let apps = crate::bundle::discover_all(&roots);
    let app = apps.iter().find(|a| a.key == key).ok_or_else(|| "no such app".to_string())?;
    let id = app.app_id();
    let running = shared.running.lock().map(|r| r.contains(&id)).unwrap_or(false);
    if running {
        return Err(format!("{} is running: close it first", app.name));
    }
    if secure { app.uninstall_from_panel() } else { app.uninstall() }.map_err(|e| e.to_string())?;
    shared.apps_changed.store(true, Ordering::Relaxed);
    Ok(format!("{} uninstalled", app.name))
}

/// Ask the panel to start the installed app with this key.
///
/// Checked here and started there: the name is resolved now so a stale page gets
/// told, and the launch itself is left to the loop, which is where the runtime
/// check, the dependency question and the hosting live.
fn run_one(shared: &Arc<Shared>, key: &str) -> Result<String, String> {
    let apps = crate::bundle::discover_all(&crate::bundle::roots());
    let app = apps.iter().find(|a| a.key == key).ok_or_else(|| "no such app".to_string())?;
    let id = app.app_id();
    if shared.running.lock().map(|r| r.contains(&id)).unwrap_or(false) {
        return Ok(format!("{} is already running", app.name));
    }
    match shared.launch.lock() {
        Ok(mut slot) => {
            *slot = Some(key.to_string());
            Ok(format!("{} starting", app.name))
        }
        Err(_) => Err("the panel is not listening".to_string()),
    }
}

fn is_valid_tunnel_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first_ok = bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_';
    first_ok && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn run_cz_tunnel(args: &[&str], stdin_payload: Option<&[u8]>) -> Result<String, String> {
    use std::process::{Command, Stdio};

    let (mut cmd, display) =
        if let Some(override_bin) = std::env::var_os("CZ_TUNNEL_BIN").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(override_bin);
            let d = p.to_string_lossy().into_owned();
            let mut c = Command::new(p);
            c.args(args);
            (c, d)
        } else {
            let Some(tool) = crate::xdg::cz_bin("cz-tunnel") else {
                return Err("cz-tunnel helper is not installed".into());
            };
            let d = tool.to_string_lossy().into_owned();
            if unsafe { libc::geteuid() } == 0 {
                let mut c = Command::new(tool);
                c.args(args);
                (c, d)
            } else {
                let mut c = Command::new("sudo");
                c.arg("-n").arg(tool).args(args);
                (c, d)
            }
        };

    cmd.stdin(if stdin_payload.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("{display}: {e}"))?;
    if let Some(payload) = stdin_payload {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(payload);
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("{display}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        if !msg.is_empty() {
            Err(msg.strip_prefix("cz-tunnel: ").unwrap_or(msg).to_string())
        } else {
            let out_msg = String::from_utf8_lossy(&out.stdout);
            let trimmed = out_msg.trim();
            Err(if trimmed.is_empty() {
                "cz-tunnel command failed".into()
            } else {
                trimmed.to_string()
            })
        }
    }
}

fn tunnel_status_json(with_profiles: bool) -> String {
    use serde_json::{json, Value};
    let run_dir = std::env::var_os("CZ_TUNNEL_RUN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/cz-tunnel"));
    // Only expose the fields shown by the drawer. Never forward worker
    // configuration, endpoint addresses or raw state to the browser.
    let raw: Value = match std::fs::read(run_dir.join("state.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            json!({"active":false,"status":"off"})
        }
        Err(_) => Value::Null,
    };
    let mut reply = json!({"state":{
        "active":raw["active"].as_bool(),
        "status":raw["status"].as_str(),
        "badge":raw["badge"].as_str(),
        "scene":raw["scene"].as_str(),
        "profile":raw["profile"].as_str(),
    }});
    // The live badge only reads a file. Listing profiles starts the helper
    // once when the drawer opens or a profile is imported.
    if with_profiles {
        let profiles = run_cz_tunnel(&["list-profiles", "--json"], None)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
            .unwrap_or_default();
        reply["profiles"] = Value::Array(
            profiles
                .iter()
                .map(|p| {
                    json!({
                        "name":p["name"].as_str(), "storage":p["storage"].as_str(),
                        "engine":p["engine"].as_str()
                    })
                })
                .collect(),
        );
    }
    reply.to_string()
}

const TUNNEL_SCENES: [&str; 6] =
    ["sidekick", "shield", "travel-router", "dropbox", "surgical", "iot-tap"];

/// Each word is from a fixed list, except the name of the profile, which has no `/` and no
/// leading `-`. No shell reads them.
fn vpn_arguments(body: &serde_json::Value) -> Option<Vec<String>> {
    let profile = || body["profile"].as_str().filter(|name| is_valid_tunnel_profile_name(name));
    let words = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
    match body["action"].as_str()? {
        "off" => Some(words(&["down"])),
        "verify" => Some(words(&["verify", "--json"])),
        "start" => {
            let scene = TUNNEL_SCENES.into_iter().find(|s| body["scene"] == *s)?;
            let storage =
                ["ephemeral", "persistent"].into_iter().find(|s| body["storage"] == *s)?;
            let mut args = vec!["up", "--scene", scene];
            // Sidekick can use the proxy of the computer on USB-C, which needs no profile.
            if scene != "sidekick" || body["profile"] != "" {
                args.extend(["--profile", profile()?]);
            }
            args.extend(["--storage", storage]);
            Some(words(&args))
        }
        "save" => {
            let file = format!("/run/cz-tunnel/profiles/{}.json", profile()?);
            Some(words(&["import", "--from", "file", &file, "--storage", "persistent"]))
        }
        _ => None,
    }
}

fn tunnel_control(bytes: &[u8]) -> String {
    use serde_json::{json, Value};
    static BUSY: Mutex<()> = Mutex::new(());
    let request: Value = serde_json::from_slice(bytes).unwrap_or_default();
    let Some(args) = vpn_arguments(&request) else {
        return json!({"ok":false,"said":"Choose a scene and a valid profile."}).to_string();
    };
    let Ok(_guard) = BUSY.try_lock() else {
        return json!({"ok":false,"said":"A tunnel action is already running."}).to_string();
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = run_cz_tunnel(&args, None);
    // A failed Verify exits nonzero but still prints a JSON report.
    if args[0] == "verify" {
        let raw = result.unwrap_or_else(|message| message);
        if let Ok(report) = serde_json::from_str::<Value>(&raw) {
            return json!({"ok":report["ok"] == true,"exit_ip":report["exit_ip"].as_str(),
                "dns":report["dns"].as_str(),"latency_ms":report["latency_ms"].as_u64()})
            .to_string();
        }
        return json!({"ok":false,"said":"Could not verify this connection."}).to_string();
    }
    match result {
        Ok(_) => json!({"ok":true,"said":match args[0] {
            "down" => "Tunnel stopped.",
            "import" => "Profile saved to disk.",
            _ => "Tunnel started.",
        }}),
        Err(_) => json!({"ok":false,"said":"That did not work. Check the profile and connection on the device."}),
    }
    .to_string()
}

fn tunnel_import_json(body: &str) -> String {
    let payload = field(body, "payload").unwrap_or_default();
    if payload.trim().is_empty() {
        return String::from("{\"ok\":false,\"said\":\"paste a URI or drop a config file first\"}");
    }
    let name = field(body, "name").map(|s| s.trim().to_string()).unwrap_or_default();
    if !name.is_empty() && !is_valid_tunnel_profile_name(&name) {
        return String::from(
            "{\"ok\":false,\"said\":\"invalid profile name (use letters, digits, '_', '.', '-')\"}",
        );
    }
    let storage = match field(body, "storage").as_deref() {
        Some("persistent") => "persistent",
        _ => "ephemeral",
    };

    let mut args = vec!["import", "--from", "stdin"];
    if !name.is_empty() {
        args.push("--name");
        args.push(&name);
    }
    args.extend_from_slice(&["--storage", storage, "--json"]);

    match run_cz_tunnel(&args, Some(payload.as_bytes())) {
        Ok(json_out) if json_out.trim_start().starts_with('{') => json_out,
        Ok(said) => format!("{{\"ok\":true,\"said\":\"{}\"}}", escape(said.trim())),
        Err(why) => format!("{{\"ok\":false,\"said\":\"{}\"}}", escape(&why)),
    }
}

fn parse_proxy_toggle(body: &[u8]) -> Option<bool> {
    if body.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    if let Some(enabled) = val["enabled"].as_bool() {
        return Some(enabled);
    }
    match val["action"].as_str() {
        Some("start") => Some(true),
        Some("stop") => Some(false),
        _ => None,
    }
}

/// One `"key":"value"` out of a small JSON object.
///
/// The bodies here are two fields written by our own page, so this reads a string
/// by name and understands the escapes `JSON.stringify` produces, rather than
/// being a parser. It is the counterpart of [`escape`].
fn field(body: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = body.find(&needle)? + needle.len();
    let rest = body[at..].trim_start().strip_prefix(':')?.trim_start();
    let mut chars = rest.strip_prefix('"')?.chars();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
}

/// A string as the body of a JSON string, without its quotes.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Whether the quoted `key` is `true`.
fn is_set(text: &str, key: &str) -> bool {
    text.split_once(key)
        .and_then(|(_, rest)| rest.trim_start().strip_prefix(':'))
        .is_some_and(|value| value.trim_start().starts_with("true"))
}

// "down" can be both the key name and the press-state field.
fn parse_input(body: &[u8]) -> Option<KeyEvent> {
    let input: serde_json::Value = serde_json::from_slice(body).ok()?;
    let key = FlipperKey::from_name(input["key"].as_str()?)?;
    let down = input["down"].as_bool()?;
    Some(KeyEvent { key, down })
}

/// The id a page gives itself, the same on its stream and its keys: `?viewer=123`.
fn viewer_id(target: &str) -> u32 {
    target.split_once("?viewer=").and_then(|(_, id)| id.parse().ok()).unwrap_or(0)
}

/// Minimal parse of `{"evdev":28,"down":true,"ch":"a"}` for Direct Keyboard Mode.
fn parse_raw_input(body: &[u8], received_at: Instant) -> Option<RawKeyEvent> {
    let text = std::str::from_utf8(body).ok()?;
    let number = |key: &str| -> Option<u64> {
        let rest = text.split_once(key)?.1.trim_start().strip_prefix(':')?.trim_start();
        let end = rest.bytes().take_while(u8::is_ascii_digit).count();
        rest[..end].parse().ok()
    };
    let evdev = u16::try_from(number("\"evdev\"")?).ok()?;
    let source_time = number("\"time_us\"").map(Duration::from_micros);
    if evdev == 0 || evdev > 248 {
        return None;
    }
    let down = is_set(text, "\"down\"");
    let ch = field(text, "ch").and_then(|s| s.chars().next());
    let cancelled = !down && is_set(text, "\"cancelled\"");
    Some(RawKeyEvent { evdev, down, ch, cancelled, received_at, source_time })
}

/// The device clock reading a key event was stamped with, `"t"` in its body. A
/// client that does not stamp, curl or a script, is never judged stale.
fn input_stamp(body: &[u8]) -> Option<u32> {
    let input: serde_json::Value = serde_json::from_slice(body).ok()?;
    input["t"].as_u64().map(|t| t as u32)
}

/// The device's millisecond clock, wrapping at 2^32 as the page's copy does.
fn clock_ms(shared: &Shared) -> u32 {
    shared.epoch.elapsed().as_millis() as u32
}

/// Whether a key event is still wanted. A press stamped more than STALE_INPUT_MS
/// ago is dropped, and so is the release that follows it, which would otherwise
/// reach the loop as half a press. A tap brings its own release.
fn fresh(shared: &Shared, key: (u32, u16), down: bool, tap: bool, stamp: Option<u32>) -> bool {
    let mut dropped = shared.dropped.lock().unwrap_or_else(|e| e.into_inner());
    let before = dropped.len();
    dropped.retain(|k| *k != key);
    if !down {
        return dropped.len() == before;
    }
    let late = stamp.is_some_and(|t| clock_ms(shared).wrapping_sub(t) as i32 > STALE_INPUT_MS);
    if late {
        eprintln!("remote view    dropped a late key press");
        if !tap {
            dropped.push(key);
        }
    }
    !late
}

/// A static body with an explicit cache lifetime.
///
/// The device photo never changes and is worth caching for a day. The shared
/// script asks for 0, so the browser revalidates it on every load rather than
/// running whatever it kept from an earlier deploy.
fn write_cached(
    stream: &mut Wire,
    content_type: &str,
    body: &[u8],
    max_age: u32,
) -> std::io::Result<()> {
    let cache =
        if max_age == 0 { "no-cache".to_string() } else { format!("public, max-age={max_age}") };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nCache-Control: {cache}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn write_response(
    stream: &mut impl Write,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nX-Frame-Options: DENY\r\nX-Content-Type-Options: nosniff\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

/// Hold the connection open and push each new frame as a chunk.
///
/// Chunk boundaries are not visible to `fetch`, so the frame header is in-band
/// and the browser reassembles. Registering as a viewer here is what un-gates
/// `commit`.
fn stream_frames(mut stream: Wire, shared: &Arc<Shared>, id: u32) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
         Transfer-Encoding: chunked\r\nCache-Control: no-store\r\n\r\n"
    )?;
    stream.flush()?;

    let queue = Arc::new(ViewerQueue {
        id,
        frames: Mutex::new(std::collections::VecDeque::new()),
        ready: Condvar::new(),
    });
    // Registered and counted before the first frame goes in, so a commit landing
    // in between reaches this queue too, and the worst case is the same frame
    // twice rather than none at all.
    shared.viewer_queues.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::clone(&queue));
    shared.viewers.fetch_add(1, Ordering::Relaxed);
    // The screen as it stands. Without this a viewer joining a still screen has
    // nothing to draw until something moves, which on an idle menu can be a long
    // wait, and reads as a page that never connected.
    if let Some(frame) = shared.last.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        // In front: a commit since the registration is newer than this.
        queue.frames.lock().unwrap_or_else(|e| e.into_inner()).push_front(frame);
        queue.ready.notify_all();
    }

    let result = pump(&mut stream, &queue, shared);

    shared
        .viewer_queues
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|v| !Arc::ptr_eq(v, &queue));
    shared.viewers.fetch_sub(1, Ordering::Relaxed);

    // Terminating chunk, best effort: the viewer has usually gone already.
    let _ = stream.write_all(b"0\r\n\r\n");
    result
}

/// An 8-byte header describing a zero-area region, which makes a vanished viewer
/// show up as a write error. Its x and y carry the device clock, low half and high
/// half, which the page stamps key events with. Its height is 1 while the panel is
/// dark, which is also returned.
fn write_heartbeat(stream: &mut Wire, shared: &Shared) -> std::io::Result<bool> {
    let dark = shared.dark.load(Ordering::SeqCst);
    let mut head = [0u8; HEADER];
    head[..4].copy_from_slice(&clock_ms(shared).to_le_bytes());
    head[6..].copy_from_slice(&u16::from(dark).to_le_bytes());
    write!(stream, "{:x}\r\n", HEADER)?;
    stream.write_all(&head)?;
    stream.write_all(b"\r\n")?;
    stream.flush()?;
    Ok(dark)
}

fn pump(stream: &mut Wire, viewer: &Arc<ViewerQueue>, shared: &Arc<Shared>) -> std::io::Result<()> {
    // The clock first, so the page can stamp a key press before anything moves.
    let mut told_dark = write_heartbeat(stream, shared)?;
    let frame_time = Duration::from_millis(1000 / MAX_FPS);
    let mut body = Vec::new();
    // When the last frame went out, so the rate limit can be a minimum interval
    // between sends rather than a sleep after each one. Started far enough back
    // that the first frame goes immediately.
    let mut last_sent = std::time::Instant::now() - frame_time;

    loop {
        if shared.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut queue = viewer.frames.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if shared.stopped.load(Ordering::SeqCst) {
                return Ok(());
            }
            if shared.dark.load(Ordering::SeqCst) != told_dark {
                drop(queue);
                told_dark = write_heartbeat(stream, shared)?;
                queue = viewer.frames.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            if !queue.is_empty() {
                break;
            }
            let (guard, timed_out) =
                viewer.ready.wait_timeout(queue, HEARTBEAT).unwrap_or_else(|e| e.into_inner());
            queue = guard;
            if shared.stopped.load(Ordering::SeqCst) {
                return Ok(());
            }
            if !queue.is_empty() {
                break;
            }
            if timed_out.timed_out() {
                // A still screen produces no frames, which is the point, but the
                // connection must not look finished and a viewer that walked away
                // must be noticed. An empty region does both: the page skips it,
                // and a dead socket surfaces here as a write error.
                drop(queue);
                told_dark = write_heartbeat(stream, shared)?;
                queue = viewer.frames.lock().unwrap_or_else(|e| e.into_inner());
            }
        }
        let stored = queue.pop_front().expect("checked above");
        // Whether more frames are already waiting, decided before the lock goes.
        let burst = !queue.is_empty();
        drop(queue);

        // Rate-limit by when the last frame was sent, not by sleeping after
        // sending one.
        //
        // Sleeping afterwards spent the cap on an idle screen and then charged a
        // keypress for it: a press landing inside that window waited out whatever
        // remained, up to the full frame time. Measuring from the last send means a
        // screen that has been still for longer than the interval sends
        // immediately, which is every interactive press.
        //
        // A burst is exempt, so the two frames of a 30ms press flash still arrive
        // back to back instead of being stretched to the cap.
        if !burst {
            let since = last_sent.elapsed();
            if since < frame_time {
                std::thread::sleep(frame_time - since);
            }
        }

        body.clear();
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&stored.w.to_le_bytes());
        body.extend_from_slice(&stored.h.to_le_bytes());
        body.extend_from_slice(crate::pixel::as_bytes(&stored.pixels));

        debug_assert_eq!(body.len(), HEADER + usize::from(stored.w) * usize::from(stored.h) * 2);
        write!(stream, "{:x}\r\n", body.len())?;
        stream.write_all(&body)?;
        stream.write_all(b"\r\n")?;
        stream.flush()?;
        last_sent = std::time::Instant::now();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_terminal_page_explains_itself_in_lan_mode() {
        let empty = std::path::Path::new("");
        let (usb, lan) = (
            super::terminal_page(empty, true).unwrap(),
            super::terminal_page(empty, false).unwrap(),
        );
        assert!(usb.contains("<html lang=\"en\" data-mode=\"usb\">"));
        assert!(lan.contains("<html lang=\"en\" data-mode=\"lan\">"));
        assert!(lan.contains("Terminal is closed in LAN mode"));
    }

    #[test]
    fn missing_static_assets_return_none_without_panicking() {
        let empty_dir =
            std::env::temp_dir().join(format!("cz-empty-remote-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&empty_dir);
        std::fs::create_dir_all(&empty_dir).unwrap();
        assert!(super::read_remote_asset(&empty_dir, "page.html").is_none());
        assert!(
            super::read_licensed_js(&empty_dir, "xterm/LICENSE-xterm", "xterm/xterm.js").is_none()
        );
        assert!(super::terminal_page(&empty_dir, true).is_none());
        assert!(super::read_remote_asset(std::path::Path::new(""), "../mod.rs").is_none());
        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn vpn_actions_have_a_fixed_argument_list() {
        use serde_json::json;
        let mut start =
            json!({"action":"start","profile":"home.wg","scene":"shield","storage":"ephemeral"});
        assert_eq!(
            vpn_arguments(&start).unwrap(),
            ["up", "--scene", "shield", "--profile", "home.wg", "--storage", "ephemeral"]
        );
        for (key, value) in [
            ("action", "exec"),
            ("profile", "../a"),
            ("profile", "a --help"),
            ("scene", "unknown"),
            ("storage", "/tmp"),
        ] {
            let old = start[key].take();
            start[key] = json!(value);
            assert!(vpn_arguments(&start).is_none());
            start[key] = old;
        }
        for scene in TUNNEL_SCENES {
            start["scene"] = json!(scene);
            assert_eq!(vpn_arguments(&start).unwrap()[..3], ["up", "--scene", scene]);
        }
        start["profile"] = json!("");
        for scene in TUNNEL_SCENES {
            start["scene"] = json!(scene);
            let args = vpn_arguments(&start);
            assert_eq!(args.is_some(), scene == "sidekick", "{scene} without a profile");
        }
        start["scene"] = json!("sidekick");
        assert_eq!(
            vpn_arguments(&start).unwrap(),
            ["up", "--scene", "sidekick", "--storage", "ephemeral"]
        );
        start["profile"].take();
        assert!(vpn_arguments(&start).is_none(), "a request without the field");
        let save = |name| vpn_arguments(&json!({"action":"save","profile":name}));
        let file = "/run/cz-tunnel/profiles/home.wg.json";
        assert_eq!(
            save("home.wg").unwrap(),
            ["import", "--from", "file", file, "--storage", "persistent"]
        );
        assert!(["", "../state", "a/b", "a b", "-a", "a;id"].iter().all(|n| save(n).is_none()));
        assert_eq!(vpn_arguments(&json!({"action":"off"})).unwrap(), ["down"]);
        assert_eq!(vpn_arguments(&json!({"action":"verify"})).unwrap(), ["verify", "--json"]);
    }

    #[test]
    fn usb_mode_starts_on_loopback_only() {
        for addr in
            ["0.0.0.0:8899", "[::]:8899", "10.55.0.1:8899", "127.0.0.2:8899", "192.168.1.1:8899"]
        {
            let error = loopback_listener(addr).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn a_tunnel_opens_and_closes_without_a_new_login() {
        let auth = Some(AuthConfig::new("135790".into(), true));
        let mut view =
            RemoteView::bind_secured(&["127.0.0.1:0"], PathBuf::new(), auth).expect("bind");
        view.follow(Vec::new());
        let port = view.addr().port();
        let cookie =
            format!("cz_kvm={}", view.service.auth.as_ref().unwrap().session_token.clone());
        let ask = |ip: &str, path: &str, cookie: &str| -> std::io::Result<BufReader<TcpStream>> {
            let mut stream = TcpStream::connect(format!("{ip}:{port}"))?;
            stream.set_read_timeout(Some(Duration::from_secs(4)))?;
            write!(stream, "GET {path} HTTP/1.1\r\nHost: {ip}:{port}\r\nCookie: {cookie}\r\n\r\n")?;
            Ok(BufReader::new(stream))
        };
        let status = |ip: &str, path: &str, cookie: &str| {
            let mut line = String::new();
            ask(ip, path, cookie)
                .and_then(|mut r| r.read_line(&mut line))
                .map(|_| line[9..12].into())
        };
        let is = |got: std::io::Result<String>, want: &str| assert_eq!(got.unwrap(), want);

        // Another loopback address stands in for a tunnel.
        let tunnel = Private { ip: [127, 0, 0, 2].into(), is_tunnel: true, ..Private::loopback() };
        assert!(status("127.0.0.2", "/", "").is_err(), "not open yet");
        view.follow(vec![tunnel.clone()]);
        assert_eq!(view.bound_count(), 2);
        is(status("127.0.0.2", "/net/interfaces", ""), "401");
        is(status("127.0.0.2", "/net/interfaces", &cookie), "200");
        is(status("127.0.0.1", "/proxy.pac", ""), "200");
        is(status("127.0.0.2", "/proxy.pac", ""), "401");

        // The same address on a new interface is a new listener.
        let again = Private { index: 9, ..tunnel };
        let mut old = ask("127.0.0.2", "/stream", &cookie).unwrap();
        let mut usb = ask("127.0.0.1", "/stream", &cookie).unwrap();
        for stream in [&mut old, &mut usb] {
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            assert!(line.contains("200"), "{line}");
        }
        view.follow(vec![again]);
        assert_eq!(view.bound_count(), 2);
        old.read_to_end(&mut Vec::new()).expect("the stream on the old one ends");
        is(status("127.0.0.2", "/net/interfaces", &cookie), "200");

        view.follow(Vec::new());
        assert_eq!(view.bound_count(), 1);
        assert!(status("127.0.0.2", "/", "").is_err(), "closed again");
        is(status("127.0.0.1", "/net/interfaces", &cookie), "200");
        let mut line = String::new();
        usb.read_line(&mut line).expect("the stream on the other one goes on");
        assert!(!line.is_empty());
    }

    #[test]
    fn ten_wrong_pins_stop_logins_even_with_the_right_one() {
        *GUESSES.lock().unwrap() = Guesses { wrong: 0, locked_until: None };
        let none = Duration::ZERO;
        assert_eq!(try_pin("482910", "482910", none), Login::Ok);
        for _ in 0..WRONG_PINS_ALLOWED - 1 {
            assert_eq!(try_pin("000000", "482910", none), Login::Wrong);
        }
        // A right PIN before the limit starts the count again.
        assert_eq!(try_pin("482910", "482910", none), Login::Ok);
        for _ in 0..WRONG_PINS_ALLOWED {
            assert_eq!(try_pin("000000", "482910", none), Login::Wrong);
        }
        assert_eq!(try_pin("482910", "482910", none), Login::Locked(300));
        *GUESSES.lock().unwrap() = Guesses { wrong: 0, locked_until: None };
    }
    use super::*;

    #[test]
    fn down_key_is_distinct_from_its_pressed_state() {
        assert_eq!(
            parse_input(br#"{"key":"down","down":true}"#),
            Some(KeyEvent { key: FlipperKey::Down, down: true })
        );
        assert_eq!(
            parse_input(br#"{"down":false,"key":"down"}"#),
            Some(KeyEvent { key: FlipperKey::Down, down: false })
        );
    }

    #[test]
    fn parses_semantic_and_raw_keyboard_inputs() {
        let received_at = Instant::now();
        let parse = |body: &[u8]| parse_raw_input(body, received_at);
        let timed = parse(br#"{"evdev":56,"down":true,"time_us":456789}"#).unwrap();
        assert_eq!(timed.source_time, Some(Duration::from_micros(456789)));
        assert_eq!(
            parse_input(br#"{"key":"up","down":true}"#),
            Some(KeyEvent { key: FlipperKey::Up, down: true })
        );
        assert_eq!(
            parse(br#"{"evdev":30,"down":true,"ch":"A"}"#),
            Some(RawKeyEvent {
                received_at,
                source_time: None,
                cancelled: false,
                evdev: 30,
                down: true,
                ch: Some('A')
            })
        );
        assert_eq!(
            parse(br#"{"evdev":28,"down":false}"#),
            Some(RawKeyEvent {
                received_at,
                source_time: None,
                cancelled: false,
                evdev: 28,
                down: false,
                ch: None
            })
        );
        assert_eq!(
            parse(br#"{"evdev":40,"down":true,"ch":"\""}"#),
            Some(RawKeyEvent {
                received_at,
                source_time: None,
                cancelled: false,
                evdev: 40,
                down: true,
                ch: Some('"')
            })
        );
        assert!(parse(br#"{"evdev":56,"down":false,"cancelled":true}"#).unwrap().cancelled);
        assert_eq!(parse(br#"{"evdev":0,"down":true}"#), None);
    }
}
