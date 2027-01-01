//! SOCKS5 proxy (`microsocks`) for the USB host, and its PAC file.
//!
//! It listens on the USB address only, never on `0.0.0.0`, and only while a computer is there.

use std::net::TcpListener;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::json;

use super::netif::{is_usb_connected, USB_ADDRESS};

pub const PROXY_BIND_IP: &str = "10.55.0.1";
pub const PROXY_PORT: u16 = 1080;
pub const PROXY_ENDPOINT: &str = "10.55.0.1:1080";
pub const PAC_URL: &str = "http://10.55.0.1:8899/proxy.pac";

const LOOK_EVERY: Duration = Duration::from_millis(200);
/// A computer that resets the port takes the connection away for a moment. With this many looks
/// in a row, the proxy still ends within a second.
const LOOKS_TO_BE_GONE: u32 = 2;
const NO_COMPUTER: &str = "No computer on USB-C: set the switch to SLAVE and connect the cable";
const UNPLUGGED: &str = "Stopped: USB-C was disconnected";

pub fn validate_bind_addr(addr: &str) -> Result<&'static str, &'static str> {
    if addr == PROXY_BIND_IP {
        Ok(PROXY_BIND_IP)
    } else {
        Err("proxy pivot may only bind to USB gadget address 10.55.0.1")
    }
}

fn find_microsocks() -> Option<PathBuf> {
    for candidate in ["/usr/bin/microsocks", "/usr/local/bin/microsocks", "/usr/sbin/microsocks"] {
        let p = Path::new(candidate);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if !dir.is_absolute() {
                continue;
            }
            let p = dir.join("microsocks");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn tmpfs_pid_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir);
        if p.is_dir() && (p.starts_with("/run/user/") || p.starts_with("/tmp")) {
            return p.join("cz-microsocks.pid");
        }
    }
    let uid = unsafe { libc::geteuid() };
    let run_uid = PathBuf::from(format!("/run/user/{uid}"));
    if run_uid.is_dir() {
        return run_uid.join("cz-microsocks.pid");
    }
    PathBuf::from(format!("/tmp/cz-microsocks-{uid}.pid"))
}

fn write_pid_file(path: &Path, pid: u32) {
    use std::io::Write;
    if let Ok(mut f) =
        std::fs::OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(path)
    {
        let _ = writeln!(f, "{pid}");
    }
}

fn remove_pid_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub installed: bool,
    pub usb_ready: bool,
    pub error: Option<String>,
}

impl ProxyStatus {
    pub fn to_json(&self, ok: bool) -> String {
        json!({
            "ok": ok,
            "running": self.running,
            "pid": self.pid,
            "bind": PROXY_BIND_IP,
            "port": PROXY_PORT,
            "endpoint": PROXY_ENDPOINT,
            "pac_url": PAC_URL,
            "installed": self.installed,
            "usb_ready": self.usb_ready,
            "error": self.error,
        })
        .to_string()
    }
}

/// The device's own addresses are always `DIRECT`, so Web KVM never goes through
/// the proxy.
pub fn pac_script(active: bool) -> String {
    let route = if active {
        format!("SOCKS5 {PROXY_ENDPOINT}; SOCKS {PROXY_ENDPOINT}; DIRECT")
    } else {
        String::from("DIRECT")
    };
    format!(
        "function FindProxyForURL(url, host) {{\n\
         \x20 var h = (host || \"\").toLowerCase();\n\
         \x20 if (h === \"localhost\" || h === \"127.0.0.1\" || h === \"::1\" || h === \"[::1]\" || h === \"{PROXY_BIND_IP}\") {{\n\
         \x20   return \"DIRECT\";\n\
         \x20 }}\n\
         \x20 return \"{route}\";\n\
         }}\n"
    )
}

#[derive(Default)]
struct ProxyState {
    child: Option<Child>,
    pid_file: Option<PathBuf>,
    last_error: Option<String>,
}

impl ProxyState {
    /// Reap the child if it has exited.
    fn poll_child(&mut self) {
        let exited = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(format!("microsocks exited ({status})")),
                Ok(None) => None,
                Err(e) => Some(format!("microsocks wait failed: {e}")),
            },
            None => None,
        };
        if let Some(reason) = exited {
            self.child = None;
            if let Some(path) = self.pid_file.take() {
                remove_pid_file(&path);
            }
            self.last_error = Some(reason);
        }
    }

    fn is_running(&mut self) -> bool {
        self.poll_child();
        self.child.is_some()
    }

    fn terminate_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            if pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut reaped = false;
            while Instant::now() < deadline {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        reaped = true;
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                    Err(_) => {
                        reaped = true;
                        break;
                    }
                }
            }
            if !reaped {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(path) = self.pid_file.take() {
            remove_pid_file(&path);
        }
        self.last_error = None;
    }
}

pub struct ProxyPivot {
    state: Arc<Mutex<ProxyState>>,
    is_connected: fn() -> bool,
}

/// `cz-usb-gadget` ends the proxy itself, and takes the port away a moment later.
fn explain_exit(state: &Mutex<ProxyState>, is_connected: fn() -> bool) {
    for _ in 0..5 {
        if !is_connected() {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            // Without an error, the user stopped it.
            if st.child.is_none() && st.last_error.is_some() {
                st.last_error = Some(UNPLUGGED.into());
            }
            return;
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

/// Ends the proxy when the USB connection goes, also while no browser asks for the status.
/// Nothing in `/sys/class/udc` makes an event then. It runs only as long as the child `pid`.
fn watch(state: Weak<Mutex<ProxyState>>, pid: u32, is_connected: fn() -> bool) {
    let mut gone = 0;
    loop {
        std::thread::sleep(LOOK_EVERY);
        gone = if is_connected() { 0 } else { gone + 1 };
        let Some(state) = state.upgrade() else { return };
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.poll_child();
        if st.child.as_ref().map(Child::id) != Some(pid) {
            drop(st);
            return explain_exit(&state, is_connected);
        }
        if gone >= LOOKS_TO_BE_GONE {
            st.terminate_and_reap();
            st.last_error = Some(UNPLUGGED.into());
            eprintln!("proxy pivot    stopped: USB-C was disconnected");
            return;
        }
    }
}

impl Default for ProxyPivot {
    fn default() -> Self {
        Self::new()
    }
}

impl ProxyPivot {
    pub fn new() -> Self {
        Self::watching(is_usb_connected)
    }

    fn watching(is_connected: fn() -> bool) -> Self {
        Self { state: Arc::default(), is_connected }
    }

    pub fn is_running(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.is_running()
    }

    pub fn status(&self) -> ProxyStatus {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.poll_child();
        let installed = find_microsocks().is_some();
        let usb_ready = (self.is_connected)();
        let pid = st.child.as_ref().map(Child::id);
        ProxyStatus {
            running: pid.is_some(),
            pid,
            installed,
            usb_ready,
            error: st.last_error.clone(),
        }
    }

    pub fn start(&self) -> Result<ProxyStatus, ProxyStatus> {
        let bin = find_microsocks();
        let usb_ready = (self.is_connected)();
        let port_str = PROXY_PORT.to_string();
        let args = ["-i", PROXY_BIND_IP, "-p", port_str.as_str()];
        self.start_inner(PROXY_BIND_IP, bin, usb_ready, true, &args, tmpfs_pid_path())
    }

    fn start_inner(
        &self,
        bind_ip: &str,
        bin: Option<PathBuf>,
        usb_ready: bool,
        probe_port: bool,
        args: &[&str],
        pid_path: PathBuf,
    ) -> Result<ProxyStatus, ProxyStatus> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.poll_child();

        let installed = bin.is_some();
        if let Some(pid) = st.child.as_ref().map(Child::id) {
            st.last_error = None;
            return Ok(ProxyStatus {
                running: true,
                pid: Some(pid),
                installed,
                usb_ready,
                error: None,
            });
        }

        if let Err(msg) = validate_bind_addr(bind_ip) {
            st.last_error = Some(msg.to_string());
            return Err(ProxyStatus {
                running: false,
                pid: None,
                installed,
                usb_ready,
                error: st.last_error.clone(),
            });
        }

        let Some(binary) = bin else {
            let msg = "microsocks is not installed".to_string();
            st.last_error = Some(msg);
            return Err(ProxyStatus {
                running: false,
                pid: None,
                installed: false,
                usb_ready,
                error: st.last_error.clone(),
            });
        };

        if !usb_ready {
            st.last_error = Some(NO_COMPUTER.into());
            return Err(ProxyStatus {
                running: false,
                pid: None,
                installed: true,
                usb_ready: false,
                error: st.last_error.clone(),
            });
        }

        if probe_port {
            match TcpListener::bind((USB_ADDRESS, PROXY_PORT)) {
                Ok(listener) => drop(listener),
                Err(e) => {
                    let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                        format!("Port {PROXY_ENDPOINT} is already in use")
                    } else {
                        format!("Cannot bind {PROXY_ENDPOINT}: {e}")
                    };
                    st.last_error = Some(msg);
                    return Err(ProxyStatus {
                        running: false,
                        pid: None,
                        installed: true,
                        usb_ready: true,
                        error: st.last_error.clone(),
                    });
                }
            }
        }

        let mut child = match Command::new(&binary)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                st.last_error = Some(format!("Failed to start microsocks: {e}"));
                return Err(ProxyStatus {
                    running: false,
                    pid: None,
                    installed: true,
                    usb_ready: true,
                    error: st.last_error.clone(),
                });
            }
        };

        // A bad address or argument makes it exit at once.
        let deadline = Instant::now() + Duration::from_millis(120);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => {
                    st.last_error = Some(format!("microsocks exited immediately ({status})"));
                    return Err(ProxyStatus {
                        running: false,
                        pid: None,
                        installed: true,
                        usb_ready: true,
                        error: st.last_error.clone(),
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => {
                    st.last_error = Some(format!("Failed to check microsocks state: {e}"));
                    return Err(ProxyStatus {
                        running: false,
                        pid: None,
                        installed: true,
                        usb_ready: true,
                        error: st.last_error.clone(),
                    });
                }
            }
        }

        let pid = child.id();
        write_pid_file(&pid_path, pid);
        st.child = Some(child);
        st.pid_file = Some(pid_path);
        st.last_error = None;
        let (state, is_connected) = (Arc::downgrade(&self.state), self.is_connected);
        let watcher = std::thread::Builder::new()
            .name("proxy-watch".into())
            .spawn(move || watch(state, pid, is_connected));
        if let Err(e) = watcher {
            st.terminate_and_reap();
            st.last_error = Some(format!("Cannot watch the USB connection: {e}"));
            return Err(ProxyStatus {
                running: false,
                pid: None,
                installed: true,
                usb_ready: true,
                error: st.last_error.clone(),
            });
        }

        Ok(ProxyStatus {
            running: true,
            pid: Some(pid),
            installed: true,
            usb_ready: true,
            error: None,
        })
    }

    pub fn stop(&self) -> ProxyStatus {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.terminate_and_reap();
        ProxyStatus {
            running: false,
            pid: None,
            installed: find_microsocks().is_some(),
            usb_ready: (self.is_connected)(),
            error: None,
        }
    }

    /// `None` toggles.
    pub fn set_enabled(&self, want: Option<bool>) -> Result<ProxyStatus, ProxyStatus> {
        let enable = match want {
            Some(v) => v,
            None => !self.is_running(),
        };
        if enable {
            self.start()
        } else {
            Ok(self.stop())
        }
    }

    pub fn pac(&self) -> String {
        pac_script(self.is_running())
    }
}

impl Drop for ProxyPivot {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.terminate_and_reap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn connected() -> ProxyPivot {
        ProxyPivot::watching(|| true)
    }

    #[test]
    fn it_ends_within_a_second_after_the_usb_connection() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static CONNECTED: AtomicBool = AtomicBool::new(true);
        let pivot = ProxyPivot::watching(|| CONNECTED.load(Ordering::SeqCst));
        let pid_path =
            PathBuf::from(format!("/tmp/cz-microsocks-test-usb-{}.pid", std::process::id()));
        let start = |seconds: &str| {
            let sleep = Some(PathBuf::from("/bin/sleep"));
            pivot.start_inner("10.55.0.1", sleep, true, false, &[seconds], pid_path.clone())
        };
        let pid = start("30").unwrap().pid.unwrap();

        // A reset of the port, shorter than two looks.
        CONNECTED.store(false, Ordering::SeqCst);
        std::thread::sleep(LOOK_EVERY / 2);
        CONNECTED.store(true, Ordering::SeqCst);
        std::thread::sleep(LOOK_EVERY * 3);
        assert_eq!(pivot.status().pid, Some(pid));

        CONNECTED.store(false, Ordering::SeqCst);
        let since = Instant::now();
        // Not through the status, which would reap a child that ended by itself.
        while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            assert!(since.elapsed() < Duration::from_secs(1), "still there");
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = pivot.status();
        assert!(!status.running && !status.usb_ready && !pid_path.exists());
        assert_eq!(status.error.as_deref(), Some(UNPLUGGED));
        assert!(!pivot.pac().contains("SOCKS5"));

        // `cz-usb-gadget off` ends it first.
        CONNECTED.store(true, Ordering::SeqCst);
        let again = start("30").unwrap();
        assert!(again.error.is_none(), "it starts again");
        unsafe { libc::kill(again.pid.unwrap() as libc::pid_t, libc::SIGTERM) };
        std::thread::sleep(LOOK_EVERY * 2);
        assert!(pivot.status().error.unwrap().contains("exited"));
        CONNECTED.store(false, Ordering::SeqCst);
        std::thread::sleep(LOOK_EVERY * 3);
        assert_eq!(pivot.status().error.as_deref(), Some(UNPLUGGED));

        CONNECTED.store(true, Ordering::SeqCst);
        start("30").unwrap();
        pivot.stop();
        CONNECTED.store(false, Ordering::SeqCst);
        std::thread::sleep(LOOK_EVERY * 3);
        assert!(pivot.status().error.is_none(), "the user stopped it");
    }

    #[test]
    fn bind_address_validator_allows_only_usb_gadget_ip() {
        assert_eq!(validate_bind_addr("10.55.0.1"), Ok("10.55.0.1"));
        for forbidden in ["0.0.0.0", "127.0.0.1", "10.55.0.2", "192.168.1.1", "::", ""] {
            assert!(validate_bind_addr(forbidden).is_err(), "must reject {forbidden}");
        }
    }

    #[test]
    fn pac_script_bypasses_management_hosts_and_switches_on_active() {
        let active = pac_script(true);
        assert!(active.contains("FindProxyForURL(url, host)"));
        assert!(active.contains("\"localhost\""));
        assert!(active.contains("\"127.0.0.1\""));
        assert!(active.contains("\"10.55.0.1\""));
        assert!(active.contains("return \"DIRECT\";"));
        assert!(active.contains("return \"SOCKS5 10.55.0.1:1080; SOCKS 10.55.0.1:1080; DIRECT\";"));

        let inactive = pac_script(false);
        assert!(inactive.contains("FindProxyForURL(url, host)"));
        assert!(!inactive.contains("SOCKS5 10.55.0.1:1080"));
        assert!(inactive.contains("return \"DIRECT\";"));
    }

    #[test]
    fn start_reports_missing_binary_and_unavailable_usb_without_panicking() {
        let pivot = connected();
        let pid_path =
            PathBuf::from(format!("/tmp/cz-microsocks-test-err-{}.pid", std::process::id()));

        let err =
            pivot.start_inner("10.55.0.1", None, true, false, &[], pid_path.clone()).unwrap_err();
        assert!(!err.running);
        assert!(err.error.as_deref().unwrap_or("").contains("not installed"));

        let err = pivot
            .start_inner(
                "10.55.0.1",
                Some(PathBuf::from("/bin/sleep")),
                false,
                false,
                &["5"],
                pid_path.clone(),
            )
            .unwrap_err();
        assert!(!err.running);
        assert_eq!(err.error.as_deref(), Some(NO_COMPUTER));

        let err = pivot
            .start_inner(
                "0.0.0.0",
                Some(PathBuf::from("/bin/sleep")),
                true,
                false,
                &["5"],
                pid_path,
            )
            .unwrap_err();
        assert!(!err.running);
        assert!(err.error.as_deref().unwrap_or("").contains("10.55.0.1"));
    }

    #[test]
    fn start_stop_reaps_child_and_cleans_tmpfs_pid_file() {
        let pivot = connected();
        let pid_path =
            PathBuf::from(format!("/tmp/cz-microsocks-test-run-{}.pid", std::process::id()));
        let _ = std::fs::remove_file(&pid_path);

        let started = pivot
            .start_inner(
                "10.55.0.1",
                Some(PathBuf::from("/bin/sleep")),
                true,
                false,
                &["30"],
                pid_path.clone(),
            )
            .expect("spawn test child");
        assert!(started.running);
        let pid = started.pid.expect("pid");
        assert!(pid_path.is_file());
        assert_eq!(std::fs::metadata(&pid_path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&pid_path).unwrap().trim(), pid.to_string());
        assert!(pivot.pac().contains("SOCKS5 10.55.0.1:1080"));

        let stopped = pivot.stop();
        assert!(!stopped.running);
        assert!(stopped.pid.is_none());
        assert!(!pid_path.exists());
        assert!(!pivot.pac().contains("SOCKS5 10.55.0.1:1080"));

        // A zombie would still answer.
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) };
        assert_eq!(alive, -1);
    }

    #[test]
    fn immediate_exit_is_detected_and_reported() {
        let pivot = connected();
        let pid_path =
            PathBuf::from(format!("/tmp/cz-microsocks-test-fail-{}.pid", std::process::id()));
        let err = pivot
            .start_inner(
                "10.55.0.1",
                Some(PathBuf::from("/bin/false")),
                true,
                false,
                &[],
                pid_path.clone(),
            )
            .unwrap_err();
        assert!(!err.running);
        assert!(err.error.as_deref().unwrap_or("").contains("exited immediately"));
        assert!(!pid_path.exists());
    }
}
