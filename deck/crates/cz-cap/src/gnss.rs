//! One GNSS receiver, several apps: the Cap lock, the header rail and `gpsd` belong together.
//!
//! The receiver sends on the header UART, and that UART reaches the CPU only while `ext_5v_out`
//! is on. `gpsd` starts through `gpsd.socket` at the first connection to port 2947 and then keeps
//! the serial port. So a GNSS session takes the lock, turns the rail on, waits for the receiver,
//! and only then connects. The release goes the other way and also stops `gpsd.service`.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::gpsd::{parse_gpsd_line, GnssFix, GpsdEvent};
use crate::preflight::{open_gnss_until, ExpectedHardware, PreflightCheck};
use crate::setup::usb_serial_nodes;
use crate::sysfs::{lock_status, spidev_nfc_present, uart_node_present, CapSession};
use crate::worker::ended;

pub const GNSS_CAP: &str = "lora1262-gnss";
/// Cold start of the receiver after the rail comes on.
pub const GNSS_SETTLE: Duration = Duration::from_millis(350);

const RAIL_CHECK: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_millis(50);
const STOP_WAIT: Duration = Duration::from_millis(600);

static GPSD_STOP: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// Links that were told to stop. The next link waits for them, and so does the end of the app.
static ENDING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// False in tests that use a fake `/sys` tree.
pub(crate) fn real_hardware() -> bool {
    std::env::var_os("CZ_CAP_SYSFS_ROOT").is_none_or(|s| s.is_empty())
}

pub fn gpsd_addr() -> String {
    std::env::var("CZ_GPSD_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1:2947".into())
}

/// Looks for the process: a connection to the socket would start it.
pub fn gpsd_active() -> bool {
    process_running("gpsd")
}

pub(crate) fn process_running(name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .as_encoded_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
            && std::fs::read_to_string(e.path().join("comm"))
                .is_ok_and(|c| c.trim().trim_matches(['(', ')']) == name)
    })
}

pub(crate) fn held_by_other_gnss_app() -> bool {
    lock_status().owner.is_some_and(|o| o.cap == GNSS_CAP)
}

/// Stops the service and leaves `gpsd.socket` alone, so the next connection starts it again.
/// Best effort: without the sudo rule the call fails and `gpsd` keeps running.
pub fn stop_gpsd_service() {
    let sudo = std::env::var_os("CZ_CAP_SUDO").filter(|s| !s.is_empty());
    if sudo.is_none() && !(real_hardware() && gpsd_active()) {
        return;
    }
    let child = Command::new(sudo.unwrap_or_else(|| "sudo".into()))
        .args(["-n", "/usr/bin/systemctl", "stop", "gpsd.service"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let Ok(mut child) = child else { return };
    let waiter = thread::spawn(move || {
        let _ = child.wait();
    });
    if let Ok(mut g) = GPSD_STOP.lock() {
        *g = Some(waiter);
    }
}

/// A connection made while the service stops would be cut off.
fn wait_for_gpsd_stop() {
    let waiter = GPSD_STOP.lock().ok().and_then(|mut g| g.take());
    if let Some(w) = waiter {
        let _ = w.join();
    }
}

impl CapSession {
    /// Takes the Cap lock for the receiver and powers it. Fails with `WouldBlock` when another
    /// app holds the lock; the caller must then leave port 2947 alone.
    pub fn acquire_gnss(app: &str) -> std::io::Result<Self> {
        Self::acquire_gnss_until(app, None)
    }

    pub(crate) fn acquire_gnss_until(
        app: &str,
        stop: Option<&AtomicBool>,
    ) -> std::io::Result<Self> {
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return Err(std::io::Error::new(ErrorKind::Interrupted, "stopped"));
        }
        wait_for_gpsd_stop();
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return Err(std::io::Error::new(ErrorKind::Interrupted, "stopped"));
        }
        let mut session = Self::acquire_for(app, GNSS_CAP)?;
        session.power_ext_5v_until(GNSS_SETTLE, stop)?;
        Ok(session)
    }
}

/// What decides whether a GNSS check can pass, without touching the hardware. After a failed
/// check, another one is worth it when this changes.
pub fn hardware_key() -> String {
    let lock = lock_status();
    format!(
        "{:?}",
        (
            lock.locked,
            lock.owner.map(|o| o.pid),
            spidev_nfc_present(),
            uart_node_present(),
            usb_serial_nodes(),
        )
    )
}

/// Whether czctl says that nobody sees this app. The note is there while the app is hidden.
pub fn app_hidden() -> bool {
    if std::env::var_os("FLIPCTL_HOSTED").is_none() {
        return false;
    }
    std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|dir| {
        PathBuf::from(dir)
            .join(format!("hidden-{}", std::process::id()))
            .exists()
    })
}

pub fn set_app_background_active(active: bool) {
    if std::env::var_os("FLIPCTL_HOSTED").is_none() {
        return;
    }
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return;
    };
    let note = PathBuf::from(dir).join(format!("active-{}", std::process::id()));
    let _ = if active {
        std::fs::write(note, "")
    } else {
        std::fs::remove_file(note)
    };
}

/// While it lives, czctl does not freeze this app when nobody sees it.
pub struct BackgroundWork(());

impl BackgroundWork {
    pub fn start() -> Self {
        set_app_background_active(true);
        Self(())
    }
}

impl Drop for BackgroundWork {
    fn drop(&mut self) {
        set_app_background_active(false);
    }
}

#[derive(Clone, Debug)]
pub enum LinkEvent {
    /// The answer of the hardware check. When it is not ready, the link has ended.
    Check(PreflightCheck),
    Update {
        fix: GnssFix,
        kind: GpsdEvent,
        line: String,
    },
    /// The stream ended, so the last fix is no longer current.
    Lost,
    /// Another process had switched the rail off, and it is on again.
    RailRestored,
}

/// A live position stream that owns the Cap lock for as long as it runs.
pub struct GnssLink {
    stop: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    worker: Option<JoinHandle<()>>,
}

impl GnssLink {
    pub fn start(
        app: &'static str,
        hw: ExpectedHardware,
        on_event: impl Fn(LinkEvent) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let socket = Arc::new(Mutex::new(None));
        let flag = Arc::clone(&stop);
        let sock_slot = Arc::clone(&socket);
        let worker = thread::spawn(move || {
            // An earlier link of this process may still hold the lock.
            let ending = ENDING
                .lock()
                .map(|mut g| std::mem::take(&mut *g))
                .unwrap_or_default();
            for old in ending {
                let _ = old.join();
            }
            if flag.load(Ordering::Acquire) {
                return;
            }
            let (check, session) = open_gnss_until(app, hw, Some(&flag));
            if flag.load(Ordering::Acquire) {
                drop(session);
                return;
            }
            on_event(LinkEvent::Check(check));
            if let Some(session) = session {
                stream(&session, &flag, &sock_slot, &on_event);
            }
        });
        Self {
            stop,
            socket,
            worker: Some(worker),
        }
    }

    pub fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
}

impl Drop for GnssLink {
    /// Returns at once. The thread gives the Cap back by itself.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(sock) = self.socket.lock().ok().and_then(|mut g| g.take()) {
            let _ = sock.shutdown(Shutdown::Both);
        }
        let Some(worker) = self.worker.take() else {
            return;
        };
        if let Ok(mut g) = ENDING.lock() {
            g.retain(|w| !w.is_finished());
            g.push(worker);
        }
    }
}

/// Waits until the dropped links have given the Cap back. For the end of the app only: it can
/// take as long as `STOP_WAIT`.
pub fn finish_links() {
    let start = Instant::now();
    let ending = ENDING
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    for worker in ending {
        if ended(&worker, STOP_WAIT.saturating_sub(start.elapsed())) {
            let _ = worker.join();
        }
    }
}

fn pause(total: Duration, stop: &AtomicBool) {
    let start = Instant::now();
    while start.elapsed() < total && !stop.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(10));
    }
}

fn stream(
    session: &CapSession,
    stop: &AtomicBool,
    socket: &Mutex<Option<TcpStream>>,
    on_event: &dyn Fn(LinkEvent),
) {
    let mut rail_checked = Instant::now();
    let mut check_rail = || {
        if rail_checked.elapsed() >= RAIL_CHECK {
            rail_checked = Instant::now();
            if session.reassert_ext_5v().unwrap_or(false) {
                on_event(LinkEvent::RailRestored);
            }
        }
    };
    while !stop.load(Ordering::Acquire) {
        if let Some(mut reader) = watch(stop, socket) {
            read_lines(&mut reader, stop, &mut check_rail, on_event);
            if let Ok(mut g) = socket.lock() {
                *g = None;
            }
            drop(reader);
            if stop.load(Ordering::Acquire) {
                return;
            }
            on_event(LinkEvent::Lost);
        }
        check_rail();
        pause(Duration::from_secs(1), stop);
    }
}

fn watch(stop: &AtomicBool, socket: &Mutex<Option<TcpStream>>) -> Option<BufReader<TcpStream>> {
    let addr: SocketAddr = gpsd_addr().parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(600)).ok()?;
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    if let Ok(mut g) = socket.lock() {
        *g = stream.try_clone().ok();
    }
    if stop.load(Ordering::Acquire) {
        if let Ok(mut g) = socket.lock() {
            *g = None;
        }
        let _ = stream.shutdown(Shutdown::Both);
        return None;
    }
    stream
        .write_all(b"?WATCH={\"enable\":true,\"json\":true};\n")
        .ok()?;
    Some(BufReader::new(stream))
}

fn read_lines(
    reader: &mut BufReader<TcpStream>,
    stop: &AtomicBool,
    check_rail: &mut dyn FnMut(),
    on_event: &dyn Fn(LinkEvent),
) {
    let mut fix = GnssFix::default();
    // Bytes, so that a timeout in the middle of a line keeps what already arrived.
    let mut line = Vec::new();
    while !stop.load(Ordering::Acquire) {
        check_rail();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line).trim().to_string();
                line.clear();
                if let Some(kind) = parse_gpsd_line(&text, &mut fix) {
                    on_event(LinkEvent::Update {
                        fix: fix.clone(),
                        kind,
                        line: text,
                    });
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pins::LED_EXT_5V;
    use crate::preflight::open_gnss;
    use crate::ENV_LOCK;
    use std::fs;
    use std::io::Read;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::mpsc;
    use std::sync::MutexGuard;

    const FIX: &str = concat!(
        r#"{"class":"TPV","mode":3,"time":"2026-12-21T10:15:00.000Z","lat":37.77,"lon":-122.41}"#,
        "\r\n"
    );

    /// A board with a LoRa Cap, its rail off, and a `gpsd` that answers with `devices`.
    struct Bench {
        dir: PathBuf,
        /// The rail state that `gpsd` saw at each connection.
        rail_at_connect: mpsc::Receiver<String>,
        _env: MutexGuard<'static, ()>,
    }

    impl Bench {
        fn new(tag: &str, devices: &'static str) -> Self {
            let env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("cz-gnss-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for led in ["ext_5v_out", "ext_usb_gpio_fun"] {
                let led = dir.join("sys/class/leds").join(led);
                fs::create_dir_all(&led).unwrap();
                fs::write(led.join("brightness"), "0").unwrap();
            }
            fs::create_dir_all(dir.join("dev")).unwrap();
            fs::write(dir.join("dev/ttyS0"), "").unwrap();
            let sudo = dir.join("sudo");
            let log = dir.join("sudo.log");
            fs::write(
                &sudo,
                format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
            )
            .unwrap();
            fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).unwrap();

            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            std::env::set_var("CZ_GPSD_ADDR", listener.local_addr().unwrap().to_string());
            std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
            std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));
            std::env::set_var("CZ_CAP_SUDO", &sudo);
            std::env::set_var("CZ_MOCK_CAP", "lora1262");

            let (tx, rail_at_connect) = mpsc::channel();
            let led = dir.join(LED_EXT_5V);
            thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else { return };
                    let rail = fs::read_to_string(&led).unwrap_or_default();
                    if tx.send(rail.trim().to_string()).is_err() {
                        return;
                    }
                    thread::spawn(move || {
                        let mut req = [0u8; 64];
                        let n = conn.read(&mut req).unwrap_or(0);
                        if req[..n].starts_with(b"?DEVICES") {
                            let _ = write!(conn, "{{\"class\":\"VERSION\"}}\r\n{devices}\r\n");
                            return;
                        }
                        // A watcher: one fix, then hold the stream open until the app closes it.
                        let _ = conn.write_all(FIX.as_bytes());
                        let _ = conn.read(&mut req);
                    });
                }
            });
            Self {
                dir,
                rail_at_connect,
                _env: env,
            }
        }

        fn rail(&self) -> String {
            let s = fs::read_to_string(self.dir.join(LED_EXT_5V)).unwrap();
            s.trim().to_string()
        }

        fn sudo_log(&self) -> String {
            wait_for_gpsd_stop();
            fs::read_to_string(self.dir.join("sudo.log")).unwrap_or_default()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            for k in [
                "CZ_GPSD_ADDR",
                "CZ_CAP_SYSFS_ROOT",
                "CZ_CAP_LOCK",
                "CZ_CAP_SUDO",
                "CZ_MOCK_CAP",
            ] {
                std::env::remove_var(k);
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    const ONE_DEVICE: &str = r#"{"class":"DEVICES","devices":[{"path":"/dev/ttyS0"}]}"#;
    const NO_DEVICE: &str = r#"{"class":"DEVICES","devices":[]}"#;

    #[test]
    fn rail_is_on_before_gpsd_starts_and_stays_on_for_the_caller() {
        let b = Bench::new("handoff", ONE_DEVICE);
        let started = Instant::now();
        let (check, session) = open_gnss("test", ExpectedHardware::GnssUart);
        assert!(check.ready, "{check:?}");
        assert!(started.elapsed() >= GNSS_SETTLE);
        assert_eq!(b.rail_at_connect.recv().unwrap(), "1");

        let mut session = session.expect("the caller gets the session");
        assert_eq!(b.rail(), "1");
        // A second power-on inside the session neither writes nor waits.
        let again = Instant::now();
        session.power_ext_5v(GNSS_SETTLE).unwrap();
        assert!(again.elapsed() < GNSS_SETTLE);
        assert!(b.sudo_log().is_empty());

        drop(session);
        assert_eq!(b.rail(), "0");
        assert_eq!(
            b.sudo_log().trim(),
            "-n /usr/bin/systemctl stop gpsd.service"
        );
    }

    #[test]
    fn gpsd_without_a_device_is_not_ready() {
        let b = Bench::new("empty", NO_DEVICE);
        let (check, session) = open_gnss("test", ExpectedHardware::GnssUart);
        assert!(!check.ready);
        assert!(session.is_none());
        assert!(check.fix_hint.contains("/etc/default/gpsd"), "{check:?}");
        assert!(check.fix_hint.contains("DEVICES"), "{check:?}");
        assert_eq!(b.rail(), "0");
    }

    #[test]
    fn a_busy_lock_keeps_the_link_away_from_gpsd() {
        let b = Bench::new("busy", ONE_DEVICE);
        let other = CapSession::acquire_for("cz-loramon", "lora1262").unwrap();
        let (tx, rx) = mpsc::channel();
        let link = GnssLink::start("test", ExpectedHardware::GnssUart, move |ev| {
            let _ = tx.send(ev);
        });
        let LinkEvent::Check(check) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("the check comes first");
        };
        assert!(check.detected.contains("cz-loramon"), "{check:?}");
        // The channel closes when the worker ends.
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err());
        assert!(b.rail_at_connect.try_recv().is_err());
        assert_eq!(b.rail(), "0");
        drop(link);
        drop(other);
        assert!(b.sudo_log().is_empty());
    }

    #[test]
    fn link_restores_a_dropped_rail_and_releases_everything_at_the_end() {
        let b = Bench::new("link", ONE_DEVICE);
        let (tx, rx) = mpsc::channel();
        let link = GnssLink::start("test", ExpectedHardware::GnssUart, move |ev| {
            let _ = tx.send(ev);
        });
        let next = || rx.recv_timeout(Duration::from_secs(8)).unwrap();
        assert!(matches!(next(), LinkEvent::Check(c) if c.ready));
        assert!(matches!(next(), LinkEvent::Update { fix, .. } if fix.lat == Some(37.77)));
        assert!(lock_status().locked);

        fs::write(b.dir.join(LED_EXT_5V), "0").unwrap();
        assert!(matches!(next(), LinkEvent::RailRestored));
        assert_eq!(b.rail(), "1");

        drop(link);
        finish_links();
        assert!(!lock_status().locked);
        assert_eq!(b.rail(), "0");
        assert!(b.sudo_log().contains("stop gpsd.service"));

        // Coming back from the background takes the same way again.
        let (tx, rx) = mpsc::channel();
        let link = GnssLink::start("test", ExpectedHardware::GnssUart, move |ev| {
            let _ = tx.send(ev);
        });
        assert!(
            matches!(rx.recv_timeout(Duration::from_secs(8)), Ok(LinkEvent::Check(c)) if c.ready)
        );
        assert_eq!(b.rail(), "1");
        // The fake gpsd has read the rail once it answers. A link that ends earlier turns the
        // rail off first.
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(8)),
            Ok(LinkEvent::Update { .. })
        ));
        drop(link);
        finish_links();
        assert!(b.rail_at_connect.try_iter().all(|rail| rail == "1"));
    }

    #[test]
    fn hidden_note_counts_only_for_an_app_that_czctl_started() {
        let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cz-gnss-note-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let hidden_note = dir.join(format!("hidden-{}", std::process::id()));
        let active_note = dir.join(format!("active-{}", std::process::id()));
        let old = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        fs::write(&hidden_note, "").unwrap();
        std::env::remove_var("FLIPCTL_HOSTED");
        assert!(!app_hidden());
        set_app_background_active(true);
        assert!(!active_note.exists());
        std::env::set_var("FLIPCTL_HOSTED", "1");
        assert!(app_hidden());
        set_app_background_active(true);
        assert!(active_note.exists());
        set_app_background_active(false);
        assert!(!active_note.exists());
        let work = BackgroundWork::start();
        assert!(active_note.exists());
        drop(work);
        assert!(!active_note.exists());
        fs::remove_file(&hidden_note).unwrap();
        assert!(!app_hidden());

        std::env::remove_var("FLIPCTL_HOSTED");
        match old {
            Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        assert!(Path::new(&dir).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slow_systemctl_stop_never_delays_socket_close_or_lock_release() {
        let b = Bench::new("fast-release", ONE_DEVICE);
        let sudo = b.dir.join("sudo");
        let log = b.dir.join("sudo.log");
        fs::write(
            &sudo,
            format!(
                "#!/bin/sh\nsleep 0.4\nprintf '%s\\n' \"$*\" >> '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).unwrap();

        let (tx, rx) = mpsc::channel();
        let link = GnssLink::start("test", ExpectedHardware::GnssUart, move |ev| {
            let _ = tx.send(ev);
        });
        assert!(
            matches!(rx.recv_timeout(Duration::from_secs(8)), Ok(LinkEvent::Check(c)) if c.ready)
        );
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(8)),
            Ok(LinkEvent::Update { .. })
        ));
        assert!(lock_status().locked);

        let drop_at = Instant::now();
        drop(link);
        finish_links();
        let released_in = drop_at.elapsed();
        assert!(!lock_status().locked, "lock still held after drop");
        assert!(
            released_in < Duration::from_millis(65),
            "release stalled on slow systemctl: {released_in:?}"
        );
        assert_eq!(
            b.sudo_log().trim(),
            "-n /usr/bin/systemctl stop gpsd.service"
        );
    }
}
