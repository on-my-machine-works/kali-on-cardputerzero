use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Once;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bus::{check_bus, BusFault};
use crate::gnss;
use crate::io::{make_input_fd, GpioLine, LineMode};
use crate::lcd::check_lcd;
use crate::pins::{
    GPIO_CC1101_POWER_EN, LED_EXT_5V, LED_EXT_USB_MUX, LED_GROVE_5V, LED_GROVE_FUN, NFC_OVERLAY,
    SPI_NFC, UART_DEV,
};
use crate::power::{power_down, rail_on, raise_nfc_select, release_nfc_select, RAIL_FALL};
use crate::worker::ended;

const SIG_PATH_CAP: usize = 512;
static mut SIG_EXT5V_PATH: [u8; SIG_PATH_CAP] = [0; SIG_PATH_CAP];
static SIG_ACTIVE: AtomicBool = AtomicBool::new(false);
static SIG_RESTORE_ZERO: AtomicBool = AtomicBool::new(false);
/// The session has begun to give the Cap back by itself.
static SIG_RESTORING: AtomicBool = AtomicBool::new(false);
static SIG_LOCK_FD: AtomicI32 = AtomicI32::new(-1);
static SIG_POWER_EN_FD: AtomicI32 = AtomicI32::new(-1);
static SIG_STOP_GPSD: AtomicBool = AtomicBool::new(false);
static SIG_INSTALLED: Once = Once::new();

extern "C" fn handle_exit_signal(sig: libc::c_int) {
    if SIG_ACTIVE.load(Ordering::Acquire) {
        if SIG_RESTORE_ZERO.swap(false, Ordering::AcqRel) {
            // SAFETY: `SIG_EXT5V_PATH` is NUL-terminated before `SIG_ACTIVE` is released.
            let path_ptr = std::ptr::addr_of!(SIG_EXT5V_PATH).cast::<libc::c_char>();
            // SAFETY: `open`/`write`/`close`/`nanosleep` are async-signal-safe POSIX syscalls.
            unsafe {
                let fd = libc::open(path_ptr, libc::O_WRONLY | libc::O_CLOEXEC);
                if fd >= 0 {
                    let _ = libc::write(fd, b"0".as_ptr().cast(), 1);
                    libc::close(fd);
                }
                let fall = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: RAIL_FALL.subsec_nanos() as _,
                };
                libc::nanosleep(&fall, std::ptr::null_mut());
            }
        }
        // `GPIO26` comes after the rail, see `power`.
        let power_en = SIG_POWER_EN_FD.swap(-1, Ordering::AcqRel);
        if power_en >= 0 {
            let _ = make_input_fd(power_en);
        }
        let lock_fd = SIG_LOCK_FD.swap(-1, Ordering::AcqRel);
        if lock_fd >= 0 {
            // SAFETY: `ftruncate`, `flock`, `close` operate on the owned lock fd before `_exit`.
            unsafe {
                let _ = libc::ftruncate(lock_fd, 0);
                let _ = libc::flock(lock_fd, libc::LOCK_UN);
                libc::close(lock_fd);
            }
        }
        if SIG_STOP_GPSD.swap(false, Ordering::AcqRel) {
            let argv = [
                c"sudo".as_ptr(),
                c"-n".as_ptr(),
                c"/usr/bin/systemctl".as_ptr(),
                c"stop".as_ptr(),
                c"gpsd.service".as_ptr(),
                std::ptr::null(),
            ];
            // SAFETY: `fork`, `open`, `dup2`, `execv` and `_exit` are async-signal-safe, and
            // `argv` is a NULL-terminated array of static strings.
            unsafe {
                if libc::fork() == 0 {
                    let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                    if null >= 0 {
                        for fd in 0..3 {
                            libc::dup2(null, fd);
                        }
                    }
                    let _ = libc::setpgid(0, 0);
                    libc::execv(c"/usr/bin/sudo".as_ptr(), argv.as_ptr());
                    libc::_exit(127);
                }
            }
        }
    }
    // SAFETY: `_exit` is async-signal-safe and avoids running non-safe destructors.
    unsafe {
        libc::_exit(128 + sig);
    }
}

fn install_signal_handlers() {
    SIG_INSTALLED.call_once(|| {
        // SAFETY: only install raw handler when current disposition is SIG_DFL so we never
        // overwrite `cz_kit::shutdown` (`signal_hook`) in GUI apps.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = handle_exit_signal as *const () as usize;
            sa.sa_flags = 0;
            libc::sigemptyset(&mut sa.sa_mask);
            for sig in [libc::SIGINT, libc::SIGTERM] {
                let mut prev: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &mut prev) == 0
                    && prev.sa_sigaction == libc::SIG_DFL
                {
                    libc::sigaction(sig, &sa, std::ptr::null_mut());
                }
            }
        }
    });
}

/// How long the end of an app waits for the header. It takes 21 ms, and about 0.1 s with
/// `/dev/spidev0.2` loaded.
const TEARDOWN_WAIT: Duration = Duration::from_millis(500);

/// Teardown for the `cz_kit::shutdown::on_exit` hooks, when the worker with the session did not
/// end in time.
pub fn emergency_teardown() {
    if SIG_RESTORING.load(Ordering::Acquire) || !SIG_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let off = SIG_RESTORE_ZERO.swap(false, Ordering::AcqRel);
    let power_en = SIG_POWER_EN_FD.swap(-1, Ordering::AcqRel);
    let ext_5v = sysfs_root().join(LED_EXT_5V);
    let teardown = thread::spawn(move || {
        if off {
            let _ = fs::write(ext_5v, "0");
            thread::sleep(RAIL_FALL);
        }
        if power_en >= 0 {
            let _ = make_input_fd(power_en);
        }
        if off && gnss::real_hardware() {
            release_nfc_select();
        }
    });
    ended(&teardown, TEARDOWN_WAIT);
    let lock_fd = SIG_LOCK_FD.swap(-1, Ordering::AcqRel);
    if lock_fd >= 0 {
        // SAFETY: truncate and unlock the advisory lock without closing the fd owned by `File`.
        unsafe {
            let _ = libc::ftruncate(lock_fd, 0);
            let _ = libc::flock(lock_fd, libc::LOCK_UN);
        }
    }
    if SIG_STOP_GPSD.swap(false, Ordering::AcqRel) {
        gnss::stop_gpsd_service();
    }
}

pub fn spidev_nfc_present() -> bool {
    if std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some_and(|s| !s.is_empty()) {
        return sysfs_root().join("dev/spidev0.2").exists();
    }
    Path::new(SPI_NFC).exists()
}

pub fn sysfs_root() -> PathBuf {
    std::env::var_os("CZ_CAP_SYSFS_ROOT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn boot_cfg_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_CAP_BOOT_CFG").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    let primary = PathBuf::from("/boot/firmware/config.txt");
    if primary.exists() {
        primary
    } else {
        PathBuf::from("/boot/config.txt")
    }
}

/// Canonical per-user runtime directory shared across `czctl`-launched apps.
/// Honors `CZ_RUNTIME_DIR` for test isolation, and maps ephemeral
/// `/run/user/{uid}/flipctl-app-*` sandboxes back to `/run/user/{uid}`.
pub fn user_runtime_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    let canonical = PathBuf::from(format!("/run/user/{uid}"));
    if let Some(xdg_os) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        let xdg = PathBuf::from(xdg_os);
        if xdg == canonical || xdg.starts_with(&canonical) {
            return canonical;
        }
        if !canonical.is_dir() {
            return xdg;
        }
    }
    canonical
}

pub fn lock_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CZ_CAP_LOCK").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    if uid == 0 && std::env::var_os("CZ_RUNTIME_DIR").is_none() {
        let kali_rt = PathBuf::from("/run/user/1000");
        if kali_rt.is_dir() && !Path::new("/run/user/0").is_dir() {
            return kali_rt.join("cz-cap.lock");
        }
    }
    user_runtime_dir().join("cz-cap.lock")
}

fn leases_path() -> PathBuf {
    lock_path().with_extension("leases.json")
}

fn match_parent_owner(file: &File, parent: &Path) {
    // SAFETY: `geteuid` and `fchown` operate on a valid owned file descriptor.
    unsafe {
        if libc::geteuid() != 0 {
            return;
        }
        if let Ok(meta) = fs::symlink_metadata(parent) {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != 0 {
                let _ = libc::fchown(file.as_raw_fd(), meta.uid(), meta.gid());
            }
        }
    }
}

pub(crate) fn proc_start_ticks(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.get(stat.rfind(')')? + 1..)?;
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn pid_lease_alive(pid: u32, start_ticks: u64) -> bool {
    start_ticks != 0 && proc_start_ticks(pid) == Some(start_ticks)
}

pub(crate) fn meshtastic_service_active() -> bool {
    if let Ok(raw) = std::env::var("CZ_MOCK_MESHTASTIC_ACTIVE") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    if std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some_and(|s| !s.is_empty()) {
        return sysfs_root().join("run/meshtasticd.active").exists();
    }
    gnss::process_running("meshtasticd")
        || Command::new("/usr/bin/systemctl")
            .args(["is-active", "--quiet", "meshtasticd.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PidLease {
    pid: u32,
    start_ticks: u64,
    app: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct RailLeases {
    #[serde(default)]
    pids: Vec<PidLease>,
    #[serde(default)]
    meshtasticd: bool,
    #[serde(default)]
    manual_hold: bool,
}

impl RailLeases {
    fn load(path: &Path) -> Self {
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        else {
            return Self::default();
        };
        let mut raw = Vec::new();
        if file.take(16 * 1024).read_to_end(&mut raw).is_err() {
            return Self::default();
        }
        serde_json::from_slice(&raw).unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        let Some(parent) = path.parent() else {
            return;
        };
        if !parent.is_dir() && fs::create_dir_all(parent).is_err() {
            return;
        }
        if !self.manual_hold && !self.meshtasticd && self.pids.is_empty() {
            let _ = fs::remove_file(path);
            return;
        }
        let Ok(bytes) = serde_json::to_vec(self) else {
            return;
        };
        let tmp = parent.join(format!(".cz-cap.leases.tmp.{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let Ok(mut file) = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
        else {
            return;
        };
        if file.write_all(&bytes).is_ok() {
            match_parent_owner(&file, parent);
            let _ = file.sync_all();
            drop(file);
            if fs::rename(&tmp, path).is_ok() {
                return;
            }
        }
        let _ = fs::remove_file(&tmp);
    }

    fn prune(&mut self) -> (bool, bool) {
        let before = self.clone();
        let pids_before = self.pids.len();
        self.pids.retain(|l| pid_lease_alive(l.pid, l.start_ticks));
        let mut reclaimed_dead = self.pids.len() < pids_before;
        let mesh_live = meshtastic_service_active();
        if self.meshtasticd && !mesh_live {
            self.meshtasticd = false;
            reclaimed_dead = true;
        } else if mesh_live {
            self.meshtasticd = true;
        }
        (reclaimed_dead, *self != before)
    }

    fn upsert_pid(&mut self, pid: u32, start_ticks: u64, app: &str) {
        if start_ticks == 0 {
            return;
        }
        self.pids.retain(|l| l.pid != pid);
        self.pids.push(PidLease {
            pid,
            start_ticks,
            app: app.to_string(),
        });
    }

    fn remove_pid(&mut self, pid: u32) -> bool {
        let before = self.pids.len();
        self.pids.retain(|l| l.pid != pid);
        self.pids.len() < before
    }

    fn live_holder(&self, exclude_pid: Option<u32>, ignore_manual: bool) -> Option<String> {
        if let Some(p) = self.pids.iter().find(|l| Some(l.pid) != exclude_pid) {
            return Some(format!("{} (pid {})", p.app, p.pid));
        }
        if self.meshtasticd && meshtastic_service_active() {
            return Some("meshtasticd.service".into());
        }
        if !ignore_manual && self.manual_hold {
            return Some("manual override".into());
        }
        None
    }
}

pub fn record_meshtastic_rail_lease() {
    let path = leases_path();
    let mut leases = RailLeases::load(&path);
    leases.prune();
    leases.meshtasticd = true;
    leases.save(&path);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseReport {
    pub ext_5v_out: Option<bool>,
    pub lock: LockStatus,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseError {
    pub busy: bool,
    pub ext_5v_out: Option<bool>,
    pub lock: Box<LockStatus>,
    pub message: String,
}

pub fn release_ext_5v(clear_manual: bool) -> Result<ReleaseReport, ReleaseError> {
    let free_lock = || LockStatus {
        locked: false,
        holder: None,
        owner: None,
        path: lock_path(),
    };
    let guard = match CapLock::acquire_with_cap("cz-cap", "release") {
        Ok(g) => g,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            let lock = lock_status();
            let who = lock
                .holder
                .clone()
                .unwrap_or_else(|| "another process".into());
            let ext_5v_out = check_bus().ok().and_then(|()| read_rails().ext_5v_out);
            return Err(ReleaseError {
                busy: true,
                ext_5v_out,
                lock: Box::new(lock),
                message: format!("refused: cz-cap.lock held by {who}"),
            });
        }
        Err(e) => {
            return Err(ReleaseError {
                busy: false,
                ext_5v_out: None,
                lock: Box::new(free_lock()),
                message: format!("cannot acquire cz-cap.lock: {e}"),
            });
        }
    };

    if let Err(fault) = check_bus() {
        drop(guard);
        return Err(ReleaseError {
            busy: false,
            ext_5v_out: None,
            lock: Box::new(free_lock()),
            message: format!("cannot switch ext_5v_out: {fault}"),
        });
    }

    let lpath = leases_path();
    let mut leases = RailLeases::load(&lpath);
    let (_, mut changed) = leases.prune();
    if clear_manual && leases.manual_hold {
        leases.manual_hold = false;
        changed = true;
    }
    if changed {
        leases.save(&lpath);
    }

    let rails = read_rails();
    if let Some(holder) = leases.live_holder(Some(std::process::id()), clear_manual) {
        let lock = LockStatus {
            locked: true,
            holder: Some(holder.clone()),
            owner: None,
            path: guard.path().to_path_buf(),
        };
        drop(guard);
        return Err(ReleaseError {
            busy: true,
            ext_5v_out: rails.ext_5v_out,
            lock: Box::new(lock),
            message: format!("refused: ext_5v_out held by {holder}"),
        });
    }

    let had_rail = rails.ext_5v_out.is_some();
    if had_rail {
        if let Err(e) = power_down(&sysfs_root().join(LED_EXT_5V), None) {
            drop(guard);
            return Err(ReleaseError {
                busy: false,
                ext_5v_out: rails.ext_5v_out,
                lock: Box::new(free_lock()),
                message: format!("failed to turn off ext_5v_out: {e}"),
            });
        }
    }
    let after = read_rails();
    drop(guard);
    if had_rail {
        check_lcd();
    }
    Ok(ReleaseReport {
        ext_5v_out: after.ext_5v_out,
        lock: free_lock(),
        message: "ext_5v_out released (0)".into(),
    })
}

/// Switches the header off for a caller that has made sure that no Cap app runs.
pub fn power_off_header() -> io::Result<()> {
    let off = power_down(&sysfs_root().join(LED_EXT_5V), None);
    check_lcd();
    off
}

/// The rails and pin switches that a person may set by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rail {
    Grove5v,
    /// On connects the Grove pins to I2C, off to the UART.
    GroveI2c,
    Ext5v,
}

impl Rail {
    fn led(self) -> &'static str {
        match self {
            Self::Grove5v => LED_GROVE_5V,
            Self::GroveI2c => LED_GROVE_FUN,
            Self::Ext5v => LED_EXT_5V,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailError {
    /// A Cap app holds the lock.
    Busy(String),
    /// The keyboard bus does not work, or it stopped with this switch.
    Bus(BusFault),
    Io(String),
}

/// Sets one rail. It holds the Cap lock meanwhile, so no Cap app loses its power or its pins.
pub fn set_rail(app: &str, rail: Rail, on: bool) -> Result<(), RailError> {
    let _lock = CapLock::acquire_with_cap(app, "rails").map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            RailError::Busy(e.to_string())
        } else {
            RailError::Io(e.to_string())
        }
    })?;
    // The Grove switch is a pin of the CPU and works without the bus.
    if rail != Rail::GroveI2c {
        check_bus().map_err(RailError::Bus)?;
    }
    if rail == Rail::Ext5v {
        let lpath = leases_path();
        let mut leases = RailLeases::load(&lpath);
        leases.prune();
        if !on {
            leases.manual_hold = false;
            leases.save(&lpath);
            if let Some(who) = leases.live_holder(Some(std::process::id()), true) {
                return Err(RailError::Busy(format!("ext_5v_out held by {who}")));
            }
        }
    }
    let path = sysfs_root().join(rail.led());
    let switch = |on: bool| match rail {
        Rail::Ext5v if on => rail_on(&path).map(drop),
        Rail::Ext5v => power_down(&path, None),
        _ => fs::write(&path, if on { "1" } else { "0" }),
    };
    switch(on).map_err(|e| RailError::Io(e.to_string()))?;
    if on {
        thread::sleep(RAIL_RAMP);
        if let Err(fault) = check_bus() {
            let _ = switch(false);
            return Err(RailError::Bus(fault));
        }
    }
    if rail == Rail::Ext5v {
        if on {
            let lpath = leases_path();
            let mut leases = RailLeases::load(&lpath);
            leases.prune();
            leases.manual_hold = true;
            leases.save(&lpath);
        }
        check_lcd();
    }
    if read_led(rail.led()) == Some(on) {
        Ok(())
    } else {
        Err(RailError::Io("the rail did not change".into()))
    }
}

pub fn exit_code_for_io(err: &io::Error) -> i32 {
    if err.kind() == io::ErrorKind::WouldBlock {
        3
    } else {
        1
    }
}

pub fn exit_code_for_msg(msg: &str) -> i32 {
    if msg.contains("lock busy") || msg.contains("WouldBlock") {
        3
    } else {
        1
    }
}

fn read_led(rel: &str) -> Option<bool> {
    let p = sysfs_root().join(rel);
    fs::read_to_string(p)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .map(|v| v != 0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RailStatus {
    pub ext_5v_out: Option<bool>,
    pub ext_usb_gpio_fun: Option<bool>,
    pub grove_5v_out: Option<bool>,
    pub grove_fun: Option<bool>,
}

/// The switch of the Grove pins alone. It is a pin of the CPU, so it needs no bus.
pub fn read_grove_pins() -> Option<bool> {
    read_led(LED_GROVE_FUN)
}

/// Every rail but the Grove switch is behind `i2c-1`. On a blocked bus one read takes seconds, or
/// gives a wrong answer, so check the bus first where a person waits.
pub fn read_rails() -> RailStatus {
    RailStatus {
        ext_5v_out: read_led(LED_EXT_5V),
        ext_usb_gpio_fun: read_led(LED_EXT_USB_MUX),
        grove_5v_out: read_led(LED_GROVE_5V),
        grove_fun: read_led(LED_GROVE_FUN),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UartStatus {
    pub configured: bool,
    pub live: bool,
    pub reboot_pending: bool,
}

pub fn uart_node_present() -> bool {
    sysfs_root().join(UART_DEV.trim_start_matches('/')).exists()
}

pub fn read_uart() -> UartStatus {
    let configured = fs::read_to_string(boot_cfg_path())
        .ok()
        .is_some_and(|text| text.lines().any(|l| l.trim() == "enable_uart=1"));
    let live = uart_node_present();
    UartStatus {
        configured,
        live,
        reboot_pending: configured != live,
    }
}

pub fn is_cap_uart_enabled() -> bool {
    read_uart().live
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOwner {
    pub pid: u32,
    pub app: String,
    pub cap: String,
    pub ts: u64,
}

impl LockOwner {
    pub fn summary(&self) -> String {
        format!("{} (pid {})", self.app, self.pid)
    }
}

fn parse_lock_owner(raw: &str) -> Option<LockOwner> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(owner) = serde_json::from_str::<LockOwner>(trimmed) {
        return Some(owner);
    }
    let mut pid = 0u32;
    let mut app = String::new();
    for tok in trimmed.split_whitespace() {
        if let Some(v) = tok.strip_prefix("pid=") {
            pid = v.parse().unwrap_or(0);
        } else if let Some(v) = tok.strip_prefix("app=") {
            app = v.to_string();
        }
    }
    if pid > 0 || !app.is_empty() {
        Some(LockOwner {
            pid,
            app: if app.is_empty() {
                "unknown".into()
            } else {
                app
            },
            cap: "auto".into(),
            ts: 0,
        })
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatus {
    pub locked: bool,
    pub holder: Option<String>,
    pub owner: Option<LockOwner>,
    pub path: PathBuf,
}

pub fn lock_status() -> LockStatus {
    let path = lock_path();
    let Ok(mut file) = OpenOptions::new().read(true).open(&path) else {
        return LockStatus {
            locked: false,
            holder: None,
            owner: None,
            path,
        };
    };
    // SAFETY: `flock` operates on a valid open fd.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        // SAFETY: unlock immediately so status checks never hold the lock.
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        return LockStatus {
            locked: false,
            holder: None,
            owner: None,
            path,
        };
    }
    let mut raw = String::new();
    let _ = file.read_to_string(&mut raw);
    let owner = parse_lock_owner(&raw);
    let holder = owner
        .as_ref()
        .map(LockOwner::summary)
        .or_else(|| (!raw.trim().is_empty()).then(|| raw.trim().to_string()));
    LockStatus {
        locked: true,
        holder,
        owner,
        path,
    }
}

/// How long to wait for another app that gives the Cap back at its end. An app that keeps the Cap
/// is not worth a longer wait.
const HANDOFF: Duration = Duration::from_millis(500);

/// `flock` without a queue: tries until `limit`.
fn lock_file(file: &File, limit: Duration) -> io::Result<()> {
    let start = Instant::now();
    loop {
        // SAFETY: `flock` operates on a valid open fd.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) || start.elapsed() >= limit {
            return Err(err);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub struct CapLock {
    file: File,
    path: PathBuf,
}

impl CapLock {
    pub fn acquire(app: &str) -> io::Result<Self> {
        Self::acquire_with_cap(app, "auto")
    }

    pub fn acquire_with_cap(app: &str, cap: &str) -> io::Result<Self> {
        let path = lock_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        if let Some(parent) = path.parent() {
            match_parent_owner(&file, parent);
        }
        if let Err(err) = lock_file(&file, HANDOFF) {
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                let mut raw = String::new();
                let _ = file.read_to_string(&mut raw);
                let msg = if let Some(owner) = parse_lock_owner(&raw) {
                    format!(
                        "cz-cap.lock busy: {} (pid {}, cap {})",
                        owner.app, owner.pid, owner.cap
                    )
                } else {
                    let who = raw.trim();
                    if who.is_empty() {
                        format!("cz-cap.lock busy: {}", path.display())
                    } else {
                        format!("cz-cap.lock busy ({who})")
                    }
                };
                return Err(io::Error::new(io::ErrorKind::WouldBlock, msg));
            }
            return Err(err);
        }
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let owner = LockOwner {
            pid: std::process::id(),
            app: app.to_string(),
            cap: cap.to_string(),
            ts,
        };
        if let Ok(line) = serde_json::to_string(&owner) {
            let _ = writeln!(file, "{line}");
        }
        let _ = file.flush();
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }
}

impl Drop for CapLock {
    fn drop(&mut self) {
        // Keep the lock inode in place so concurrent `flock` waiters never race across unlinks.
        let _ = self.file.set_len(0);
        // SAFETY: unlocking our own lock fd before closing it.
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// The rail needs this long before a chip on it answers.
pub(crate) const RAIL_RAMP: Duration = Duration::from_millis(30);

pub struct CapSession {
    lock: Option<CapLock>,
    app: String,
    start_ticks: u64,
    ext_5v_path: PathBuf,
    prev_ext_5v: Option<bool>,
    changed_ext_5v: AtomicBool,
    off_at_end: bool,
    power_en: Option<GpioLine>,
    bus_failed: bool,
    uses_gpsd: AtomicBool,
    usb_mux_otg: bool,
    rails_before: RailStatus,
}

impl CapSession {
    pub fn acquire(app: &str) -> io::Result<Self> {
        Self::acquire_for(app, "auto")
    }

    /// Takes the Cap lock. Fails with a `BusFault` when the keyboard bus does not work: each read
    /// of a rail takes seconds then.
    pub fn acquire_for(app: &str, cap: &str) -> io::Result<Self> {
        install_signal_handlers();
        let lock = CapLock::acquire_with_cap(app, cap);
        // First, because a blocked bus also keeps the lock: the last app cannot give the Cap back.
        check_bus()?;
        let lock = lock?;
        let rails_before = read_rails();
        let ext_5v_path = sysfs_root().join(LED_EXT_5V);
        let usb_mux_otg = rails_before.ext_usb_gpio_fun == Some(true);
        let pid = std::process::id();
        let start_ticks = proc_start_ticks(pid).unwrap_or(0);

        let lpath = leases_path();
        let mut leases = RailLeases::load(&lpath);
        let (reclaimed_dead, mut leases_changed) = leases.prune();
        let orphan_rail = rails_before.ext_5v_out == Some(true)
            && reclaimed_dead
            && leases.live_holder(Some(pid), false).is_none();
        if orphan_rail {
            leases.upsert_pid(pid, start_ticks, app);
            leases_changed = true;
        }
        if leases_changed {
            leases.save(&lpath);
        }

        if let Ok(cpath) = CString::new(ext_5v_path.as_os_str().as_bytes()) {
            let bytes = cpath.as_bytes_with_nul();
            if bytes.len() <= SIG_PATH_CAP {
                // SAFETY: `SIG_ACTIVE` is false before updating, and `CapLock` serializes sessions.
                unsafe {
                    SIG_EXT5V_PATH[..bytes.len()].copy_from_slice(bytes);
                }
            }
        }
        SIG_RESTORE_ZERO.store(orphan_rail, Ordering::Release);
        SIG_RESTORING.store(false, Ordering::Release);
        SIG_STOP_GPSD.store(false, Ordering::Release);
        SIG_POWER_EN_FD.store(-1, Ordering::Release);
        SIG_LOCK_FD.store(lock.fd(), Ordering::Release);
        SIG_ACTIVE.store(true, Ordering::Release);

        Ok(Self {
            lock: Some(lock),
            app: app.to_string(),
            start_ticks,
            ext_5v_path,
            prev_ext_5v: rails_before.ext_5v_out,
            changed_ext_5v: AtomicBool::new(orphan_rail),
            off_at_end: false,
            power_en: None,
            bus_failed: false,
            uses_gpsd: AtomicBool::new(false),
            usb_mux_otg,
            rails_before,
        })
    }

    /// Turns the rail off at the end even when it was on before, so that the header of an idle
    /// device has no power. A running `meshtasticd` or explicit manual override keeps its rail.
    pub fn power_off_at_end(&mut self) {
        if self.prev_ext_5v.is_some() && !meshtastic_service_active() {
            let leases = RailLeases::load(&leases_path());
            if !leases.manual_hold {
                self.off_at_end = true;
                SIG_RESTORE_ZERO.store(true, Ordering::Release);
            }
        }
    }

    /// Drives `GPIO26` high for a Cap that did not answer without it. Returns whether the pin was
    /// free. The end of the session releases it after the rail.
    pub fn assert_power_en(&mut self) -> Result<bool, BusFault> {
        if self.power_en.is_none() {
            let Ok(line) =
                GpioLine::request(GPIO_CC1101_POWER_EN, LineMode::Output(true), "cz-cap-power")
            else {
                return Ok(false);
            };
            SIG_POWER_EN_FD.store(line.fd(), Ordering::Release);
            self.power_en = Some(line);
            thread::sleep(RAIL_RAMP);
            self.check_bus()?;
            check_lcd();
            return Ok(true);
        }
        self.check_bus()?;
        Ok(true)
    }

    /// Leaves `GPIO26` to the Cap while the rail stays on.
    pub(crate) fn release_power_en(&mut self) {
        if let Some(line) = self.power_en.take() {
            SIG_POWER_EN_FD.store(-1, Ordering::Release);
            let _ = line.make_input();
        }
    }

    fn check_bus(&mut self) -> Result<(), BusFault> {
        let state = check_bus();
        self.bus_failed = state.is_err();
        state
    }

    pub fn rails_before(&self) -> RailStatus {
        self.rails_before
    }

    pub fn usb_mux_otg(&self) -> bool {
        self.usb_mux_otg
    }

    /// This session may start `gpsd` through its socket, so the release stops the service again.
    pub fn mark_uses_gpsd(&self) {
        self.uses_gpsd.store(true, Ordering::Release);
        if gnss::real_hardware() {
            SIG_STOP_GPSD.store(true, Ordering::Release);
        }
    }

    pub fn enable_ext_5v(&mut self, wait_ramp: bool) -> io::Result<()> {
        self.power_ext_5v(if wait_ramp { RAIL_RAMP } else { Duration::ZERO })
    }

    /// Turns the rail on once per session, and waits only when this session turned it on. Fails
    /// with a `BusFault` when the keyboard bus stops with it.
    pub fn power_ext_5v(&mut self, settle: Duration) -> io::Result<()> {
        self.power_ext_5v_until(settle, None)
    }

    pub(crate) fn power_ext_5v_until(
        &mut self,
        settle: Duration,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        if gnss::real_hardware() {
            raise_nfc_select();
        }
        let pid = std::process::id();
        let lpath = leases_path();
        let mut leases = RailLeases::load(&lpath);
        leases.prune();
        leases.upsert_pid(pid, self.start_ticks, &self.app);
        leases.save(&lpath);

        if self.prev_ext_5v == Some(false) && !self.changed_ext_5v.load(Ordering::Acquire) {
            self.changed_ext_5v.store(true, Ordering::Release);
            if leases.live_holder(Some(pid), false).is_none() {
                SIG_RESTORE_ZERO.store(true, Ordering::Release);
            }
            let started = rail_on(&self.ext_5v_path)?;
            while started.elapsed() < settle {
                if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
                }
                let rem = settle.saturating_sub(started.elapsed());
                thread::sleep(rem.min(Duration::from_millis(10)));
            }
            self.check_bus()?;
            check_lcd();
        }
        Ok(())
    }

    /// Turns the rail on again if another process switched it off. Returns whether it was off.
    pub fn reassert_ext_5v(&self) -> io::Result<bool> {
        if read_led(LED_EXT_5V) != Some(false) {
            return Ok(false);
        }
        rail_on(&self.ext_5v_path)?;
        thread::sleep(RAIL_RAMP);
        if let Err(fault) = check_bus() {
            let _ = fs::write(&self.ext_5v_path, "0");
            return Err(fault.into());
        }
        check_lcd();
        Ok(true)
    }

    /// Gives the Cap back. Dropping the session also does this.
    pub fn restore(&mut self) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        SIG_RESTORING.store(true, Ordering::Release);
        let pid = std::process::id();
        let lpath = leases_path();
        let mut leases = RailLeases::load(&lpath);
        let (_, pruned) = leases.prune();
        let removed = leases.remove_pid(pid);
        if pruned || removed {
            leases.save(&lpath);
        }
        let other_live = leases.live_holder(Some(pid), false).is_some();
        let ext_5v = std::mem::take(&mut self.ext_5v_path);
        let power_en = self.power_en.take();
        let off =
            (self.off_at_end || self.changed_ext_5v.swap(false, Ordering::AcqRel)) && !other_live;
        if off {
            let _ = power_down(&ext_5v, power_en);
        } else if let Some(line) = power_en {
            let _ = line.make_input();
        }
        SIG_ACTIVE.store(false, Ordering::Release);
        SIG_RESTORE_ZERO.store(false, Ordering::Release);
        SIG_POWER_EN_FD.store(-1, Ordering::Release);
        SIG_LOCK_FD.store(-1, Ordering::Release);
        SIG_STOP_GPSD.store(false, Ordering::Release);
        drop(lock);
        // Without the lock, so the next app does not wait for this.
        if off {
            check_lcd();
        }
        if self.uses_gpsd.swap(false, Ordering::AcqRel) && !gnss::held_by_other_gnss_app() {
            gnss::stop_gpsd_service();
        }
    }
}

impl Drop for CapSession {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Unloads the device of the NFC chip. The next app loads it again in 0.2 s.
pub(crate) fn unload_nfc_spidev() {
    if Path::new(SPI_NFC).exists() {
        let _ = Command::new("sudo")
            .args(["-n", "/usr/bin/dtoverlay", "-r", NFC_OVERLAY])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn ensure_nfc_spidev() -> Result<bool, String> {
    let usable = || {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(SPI_NFC)
            .is_ok()
    };
    if Path::new(SPI_NFC).exists() {
        return Ok(usable());
    }
    let status = Command::new("sudo")
        .args(["-n", "/usr/bin/dtoverlay", NFC_OVERLAY])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("failed to invoke dtoverlay: {e}"))?;
    if !status.success() {
        return Err(format!("could not load overlay {NFC_OVERLAY}"));
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(2500) {
        if usable() {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pins::LCD_SPI_RESET;
    use crate::ENV_LOCK;

    fn make_fake_sysfs(tag: &str, ext5v: &str, with_spidev2: bool) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cz-cap-sysfs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sys/class/leds/ext_5v_out")).unwrap();
        fs::create_dir_all(dir.join("sys/class/leds/ext_usb_gpio_fun")).unwrap();
        fs::create_dir_all(dir.join("sys/bus/spi/devices/spi0.0")).unwrap();
        fs::write(dir.join(LED_EXT_5V), ext5v).unwrap();
        fs::write(dir.join(LED_EXT_USB_MUX), "0").unwrap();
        fs::write(dir.join(LCD_SPI_RESET), "0").unwrap();
        if with_spidev2 {
            fs::create_dir_all(dir.join("dev")).unwrap();
            fs::write(dir.join("dev/spidev0.2"), "").unwrap();
        }
        dir
    }

    #[test]
    fn runtime_dir_honors_override_and_strips_flipctl_sandbox() {
        let _g = ENV_LOCK.lock().unwrap();
        let uid = unsafe { libc::getuid() };
        let canonical = PathBuf::from(format!("/run/user/{uid}"));

        std::env::set_var("CZ_RUNTIME_DIR", "/tmp/cz-test-rt");
        assert_eq!(user_runtime_dir(), PathBuf::from("/tmp/cz-test-rt"));
        std::env::remove_var("CZ_RUNTIME_DIR");

        std::env::set_var(
            "XDG_RUNTIME_DIR",
            format!("/run/user/{uid}/flipctl-app-42-1"),
        );
        assert_eq!(user_runtime_dir(), canonical);
        std::env::remove_var("XDG_RUNTIME_DIR");
    }

    fn rail(dir: &Path) -> String {
        fs::read_to_string(dir.join(LED_EXT_5V))
            .unwrap()
            .trim()
            .into()
    }

    fn use_fake(dir: &Path) {
        std::env::set_var("CZ_CAP_SYSFS_ROOT", dir);
        std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));
    }

    fn drop_fake(dir: &Path) {
        let _ = fs::remove_file(dir.join("dev/i2c-1"));
        check_bus().unwrap();
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_rail_goes_off_at_the_end_with_or_without_the_nfc_device() {
        let _g = ENV_LOCK.lock().unwrap();
        for with_spidev2 in [false, true] {
            let dir = make_fake_sysfs("restore", "0", with_spidev2);
            use_fake(&dir);
            let mut s = CapSession::acquire_for("test", "cc1101-nfc").unwrap();
            assert_eq!(s.rails_before().ext_5v_out, Some(false));
            assert_eq!(rail(&dir), "0");
            s.enable_ext_5v(false).unwrap();
            assert_eq!(rail(&dir), "1");
            drop(s);
            assert_eq!(rail(&dir), "0");
            assert!(!lock_status().locked);
            drop_fake(&dir);
        }
    }

    #[test]
    fn a_new_app_waits_for_one_that_is_closing() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("handoff", "0", false);
        use_fake(&dir);
        let old = CapLock::acquire("old").unwrap();
        let closing = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(old);
        });
        let new = CapSession::acquire_for("new", "cc1101-nfc").unwrap();
        closing.join().unwrap();
        assert_eq!(lock_status().owner.unwrap().app, "new");

        // One that keeps the Cap is named, and a blocked bus comes before that.
        let refused = CapLock::acquire("third").err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        assert!(refused.to_string().contains("busy: new"));
        fs::create_dir_all(dir.join("dev")).unwrap();
        fs::write(dir.join("dev/i2c-1"), "0").unwrap();
        let fault = CapSession::acquire("third").err().unwrap();
        assert_eq!(BusFault::of(&fault), Some(BusFault::SdaStuckLow));
        drop(new);
        drop_fake(&dir);
    }

    #[test]
    fn a_rail_that_was_on_stays_on_unless_the_app_turns_it_off() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("keep", "1", true);
        use_fake(&dir);
        let mut s = CapSession::acquire_for("test", "lora1262").unwrap();
        s.enable_ext_5v(false).unwrap();
        drop(s);
        assert_eq!(rail(&dir), "1");

        let mut s = CapSession::acquire_for("test", "cc1101-nfc").unwrap();
        s.enable_ext_5v(false).unwrap();
        s.power_off_at_end();
        drop(s);
        assert_eq!(rail(&dir), "0");
        drop_fake(&dir);
    }

    #[test]
    fn a_dead_keyboard_bus_ends_the_session() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("bus", "0", true);
        use_fake(&dir);
        let answer = dir.join("dev/i2c-1");

        // Dead before: the rail is not touched.
        fs::write(&answer, "timeout").unwrap();
        let err = CapSession::acquire("test").err().unwrap();
        assert_eq!(BusFault::of(&err), Some(BusFault::SclStuckOrTimeout));
        assert_eq!(rail(&dir), "0");
        assert!(!lock_status().locked);

        // Dead with the power: the rail goes off again, on a thread of its own.
        fs::write(&answer, "25").unwrap();
        let mut s = CapSession::acquire("test").unwrap();
        fs::write(&answer, "0").unwrap();
        let err = s.enable_ext_5v(true).unwrap_err();
        assert_eq!(BusFault::of(&err), Some(BusFault::SdaStuckLow));
        assert_eq!(rail(&dir), "1");
        drop(s);
        let start = Instant::now();
        while lock_status().locked && start.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rail(&dir), "0");
        assert!(!lock_status().locked);
        drop_fake(&dir);
    }

    #[test]
    fn a_rail_changes_only_while_no_cap_app_needs_it() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("rail", "1", false);
        for led in [LED_GROVE_5V, LED_GROVE_FUN] {
            fs::create_dir_all(dir.join(led).parent().unwrap()).unwrap();
            fs::write(dir.join(led), "0").unwrap();
        }
        use_fake(&dir);

        set_rail("test", Rail::Grove5v, true).unwrap();
        set_rail("test", Rail::GroveI2c, true).unwrap();
        set_rail("test", Rail::Ext5v, false).unwrap();
        let rails = read_rails();
        assert_eq!(rails.grove_5v_out, Some(true));
        assert_eq!(rails.grove_fun, Some(true));
        assert_eq!(rails.ext_5v_out, Some(false));
        assert!(!lock_status().locked);

        let other = CapLock::acquire("cz-loramon").unwrap();
        assert!(
            matches!(set_rail("test", Rail::Grove5v, false), Err(RailError::Busy(m)) if m.contains("cz-loramon"))
        );
        drop(other);
        assert_eq!(read_rails().grove_5v_out, Some(true));

        // The Cap CC1101 + NFC does not keep the rail on when no app uses it.
        fs::create_dir_all(dir.join("dev")).unwrap();
        fs::write(dir.join("dev/spidev0.2"), "").unwrap();
        set_rail("test", Rail::Ext5v, true).unwrap();
        set_rail("test", Rail::Ext5v, false).unwrap();
        assert_eq!(read_rails().ext_5v_out, Some(false));

        // Only the Grove switch works without the bus.
        fs::write(dir.join("dev/i2c-1"), "timeout").unwrap();
        let fault = Err(RailError::Bus(BusFault::SclStuckOrTimeout));
        assert_eq!(set_rail("test", Rail::Ext5v, true), fault);
        assert_eq!(read_rails().ext_5v_out, Some(false));
        set_rail("test", Rail::GroveI2c, false).unwrap();
        // The bus stopped with this switch, so it goes back.
        assert_eq!(set_rail("test", Rail::GroveI2c, true), fault);
        assert_eq!(read_rails().grove_fun, Some(false));

        drop_fake(&dir);
    }

    #[test]
    fn release_reclaims_dead_pid_leases_and_preserves_live_meshtastic_and_manual_holds() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("leases", "0", false);
        use_fake(&dir);

        let mut child = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let dead_pid = child.id();
        let dead_ticks = proc_start_ticks(dead_pid).expect("live child start_ticks");
        assert!(pid_lease_alive(dead_pid, dead_ticks));
        fs::write(dir.join(LED_EXT_5V), "1").unwrap();
        let mut crashed = RailLeases::default();
        crashed.upsert_pid(dead_pid, dead_ticks, "cz-loramon");
        crashed.save(&leases_path());
        let _ = child.kill();
        let _ = child.wait();
        assert!(!pid_lease_alive(dead_pid, dead_ticks));

        let rep = release_ext_5v(false).expect("reclaim dead lease");
        assert_eq!(rep.ext_5v_out, Some(false));
        assert_eq!(rail(&dir), "0");
        assert!(!leases_path().exists());

        fs::create_dir_all(dir.join("run")).unwrap();
        fs::write(dir.join("run/meshtasticd.active"), "").unwrap();
        fs::write(dir.join(LED_EXT_5V), "1").unwrap();
        record_meshtastic_rail_lease();
        assert!(matches!(
            release_ext_5v(false),
            Err(ReleaseError { busy: true, message, .. }) if message.contains("meshtasticd.service")
        ));
        assert_eq!(rail(&dir), "1");
        fs::remove_file(dir.join("run/meshtasticd.active")).unwrap();
        assert_eq!(release_ext_5v(false).unwrap().ext_5v_out, Some(false));
        assert_eq!(rail(&dir), "0");

        set_rail("test", Rail::Ext5v, true).unwrap();
        assert_eq!(rail(&dir), "1");
        assert!(matches!(
            release_ext_5v(false),
            Err(ReleaseError { busy: true, message, .. }) if message.contains("manual override")
        ));
        {
            let mut s = CapSession::acquire_for("cz-nfc", "cc1101-nfc").unwrap();
            s.enable_ext_5v(false).unwrap();
            s.power_off_at_end();
        }
        assert_eq!(rail(&dir), "1", "manual hold must survive CapSession exit");
        assert_eq!(release_ext_5v(true).unwrap().ext_5v_out, Some(false));
        assert_eq!(rail(&dir), "0");

        let mut live = CapSession::acquire_for("cz-subghz", "cc1101-nfc").unwrap();
        live.enable_ext_5v(false).unwrap();
        assert_eq!(rail(&dir), "1");
        assert!(matches!(
            release_ext_5v(false),
            Err(ReleaseError { busy: true, message, .. }) if message.contains("cz-subghz")
        ));
        assert_eq!(rail(&dir), "1");
        drop(live);
        assert_eq!(rail(&dir), "0");

        drop_fake(&dir);
    }
}
