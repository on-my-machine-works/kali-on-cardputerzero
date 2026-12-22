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

use crate::gnss;
use crate::io::{GpioLine, LineMode};
use crate::pins::{
    GPIO_CC1101_POWER_EN, LCD_SPI_RESET, LED_EXT_5V, LED_EXT_USB_MUX, LED_GROVE_5V, LED_GROVE_FUN,
    NFC_OVERLAY, SPI_NFC, UART_DEV,
};

const SIG_PATH_CAP: usize = 512;
static mut SIG_EXT5V_PATH: [u8; SIG_PATH_CAP] = [0; SIG_PATH_CAP];
static SIG_ACTIVE: AtomicBool = AtomicBool::new(false);
static SIG_RESTORE_ZERO: AtomicBool = AtomicBool::new(false);
static SIG_LOCK_FD: AtomicI32 = AtomicI32::new(-1);
static SIG_STOP_GPSD: AtomicBool = AtomicBool::new(false);
static SIG_INSTALLED: Once = Once::new();

extern "C" fn handle_exit_signal(sig: libc::c_int) {
    if SIG_ACTIVE.load(Ordering::Acquire) {
        if SIG_RESTORE_ZERO.swap(false, Ordering::AcqRel) {
            // SAFETY: `SIG_EXT5V_PATH` is NUL-terminated before `SIG_ACTIVE` is released.
            let path_ptr = std::ptr::addr_of!(SIG_EXT5V_PATH).cast::<libc::c_char>();
            // SAFETY: `open`/`write`/`close` are async-signal-safe POSIX syscalls.
            unsafe {
                let fd = libc::open(path_ptr, libc::O_WRONLY | libc::O_CLOEXEC);
                if fd >= 0 {
                    let _ = libc::write(fd, b"0".as_ptr().cast(), 1);
                    libc::close(fd);
                }
            }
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

/// Non-exiting emergency teardown for GUI `cz_kit::shutdown::on_exit` hooks.
pub fn emergency_teardown() {
    if !SIG_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    if SIG_RESTORE_ZERO.swap(false, Ordering::AcqRel) && !spidev_nfc_present() {
        let path_ptr = std::ptr::addr_of!(SIG_EXT5V_PATH).cast::<libc::c_char>();
        // SAFETY: `SIG_EXT5V_PATH` is NUL-terminated before `SIG_ACTIVE` was published.
        unsafe {
            let fd = libc::open(path_ptr, libc::O_WRONLY | libc::O_CLOEXEC);
            if fd >= 0 {
                let _ = libc::write(fd, b"0".as_ptr().cast(), 1);
                libc::close(fd);
            }
        }
    }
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

pub fn stealth_active() -> bool {
    if let Ok(v) = std::env::var("CZ_STEALTH") {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "on" | "yes" | "true" => return true,
            "0" | "off" | "no" | "false" => return false,
            _ => {}
        }
    }
    let path = std::env::var_os("CZ_STEALTH_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/default/cz-stealth"));
    fs::read_to_string(path).ok().is_some_and(|text| {
        text.lines()
            .filter_map(|l| l.trim().strip_prefix("STEALTH_MODE="))
            .next_back()
            .is_some_and(|v| v.trim().trim_matches('"').trim_matches('\'') == "on")
    })
}

pub fn spidev_nfc_present() -> bool {
    if std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some_and(|s| !s.is_empty()) {
        return sysfs_root().join("dev/spidev0.2").exists();
    }
    Path::new(SPI_NFC).exists()
}

pub fn reset_lcd_panel() -> io::Result<()> {
    let p = sysfs_root().join(LCD_SPI_RESET);
    fs::write(&p, "1")
}

/// If `spidev0.2` (Cap CC1101+NFC) is already loaded while `ext_5v_out == 0`, re-enable
/// the shared rail and pulse the ST7789 panel reset so SPI0 polarity recovers cleanly.
pub fn auto_heal_shared_spi0_rail() -> bool {
    if !spidev_nfc_present() {
        return false;
    }
    if read_rails().ext_5v_out != Some(false) {
        return false;
    }
    let _ = write_ext_5v(true);
    thread::sleep(Duration::from_millis(35));
    let _ = GpioLine::request(GPIO_CC1101_POWER_EN, LineMode::Output(true), "cz-cap-heal");
    let _ = reset_lcd_panel();
    true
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

pub fn write_ext_5v(on: bool) -> io::Result<()> {
    let p = sysfs_root().join(LED_EXT_5V);
    fs::write(&p, if on { "1" } else { "0" })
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
    /// The CC1101 + NFC Cap shares the SPI bus of the display. Without power it freezes the screen.
    SharedSpi,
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
    if rail == Rail::Ext5v && spidev_nfc_present() {
        if !on {
            return Err(RailError::SharedSpi);
        }
        auto_heal_shared_spi0_rail();
    }
    fs::write(sysfs_root().join(rail.led()), if on { "1" } else { "0" })
        .map_err(|e| RailError::Io(e.to_string()))?;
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
        // SAFETY: `flock` operates on a valid open fd.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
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

pub struct CapSession {
    lock: Option<CapLock>,
    ext_5v_path: PathBuf,
    prev_ext_5v: Option<bool>,
    changed_ext_5v: AtomicBool,
    retain_ext_5v: AtomicBool,
    uses_gpsd: AtomicBool,
    usb_mux_otg: bool,
    rails_before: RailStatus,
}

impl CapSession {
    pub fn acquire(app: &str) -> io::Result<Self> {
        Self::acquire_for(app, "auto")
    }

    pub fn acquire_for(app: &str, cap: &str) -> io::Result<Self> {
        install_signal_handlers();
        let lock = CapLock::acquire_with_cap(app, cap)?;
        auto_heal_shared_spi0_rail();
        let rails_before = read_rails();
        let ext_5v_path = sysfs_root().join(LED_EXT_5V);
        let usb_mux_otg = rails_before.ext_usb_gpio_fun == Some(true);
        let retain = spidev_nfc_present();

        if let Ok(cpath) = CString::new(ext_5v_path.as_os_str().as_bytes()) {
            let bytes = cpath.as_bytes_with_nul();
            if bytes.len() <= SIG_PATH_CAP {
                // SAFETY: `SIG_ACTIVE` is false before updating, and `CapLock` serializes sessions.
                unsafe {
                    SIG_EXT5V_PATH[..bytes.len()].copy_from_slice(bytes);
                }
            }
        }
        SIG_RESTORE_ZERO.store(false, Ordering::Release);
        SIG_STOP_GPSD.store(false, Ordering::Release);
        SIG_LOCK_FD.store(lock.fd(), Ordering::Release);
        SIG_ACTIVE.store(true, Ordering::Release);

        Ok(Self {
            lock: Some(lock),
            ext_5v_path,
            prev_ext_5v: rails_before.ext_5v_out,
            changed_ext_5v: AtomicBool::new(false),
            retain_ext_5v: AtomicBool::new(retain),
            uses_gpsd: AtomicBool::new(false),
            usb_mux_otg,
            rails_before,
        })
    }

    pub fn retain_shared_spi0_rail(&self) {
        self.retain_ext_5v.store(true, Ordering::Release);
        SIG_RESTORE_ZERO.store(false, Ordering::Release);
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
        self.power_ext_5v(if wait_ramp {
            Duration::from_millis(30)
        } else {
            Duration::ZERO
        })
    }

    /// Turns the rail on once per session, and waits only when this session turned it on.
    pub fn power_ext_5v(&mut self, settle: Duration) -> io::Result<()> {
        self.power_ext_5v_until(settle, None)
    }

    pub(crate) fn power_ext_5v_until(
        &mut self,
        settle: Duration,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        if self.prev_ext_5v == Some(false) && !self.changed_ext_5v.load(Ordering::Acquire) {
            fs::write(&self.ext_5v_path, "1")?;
            self.changed_ext_5v.store(true, Ordering::Release);
            if !self.retain_ext_5v.load(Ordering::Acquire) && !spidev_nfc_present() {
                SIG_RESTORE_ZERO.store(true, Ordering::Release);
            }
            let started = Instant::now();
            while started.elapsed() < settle {
                if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
                }
                let rem = settle.saturating_sub(started.elapsed());
                thread::sleep(rem.min(Duration::from_millis(10)));
            }
        }
        Ok(())
    }

    /// Turns the rail on again if another process switched it off. Returns whether it was off.
    pub fn reassert_ext_5v(&self) -> io::Result<bool> {
        if read_led(LED_EXT_5V) != Some(false) {
            return Ok(false);
        }
        fs::write(&self.ext_5v_path, "1")?;
        Ok(true)
    }

    pub fn restore(&mut self) {
        if self.changed_ext_5v.swap(false, Ordering::AcqRel) {
            SIG_RESTORE_ZERO.store(false, Ordering::Release);
            if !self.retain_ext_5v.load(Ordering::Acquire) && !spidev_nfc_present() {
                let _ = fs::write(&self.ext_5v_path, "0");
            }
        }
        SIG_ACTIVE.store(false, Ordering::Release);
        SIG_LOCK_FD.store(-1, Ordering::Release);
        SIG_STOP_GPSD.store(false, Ordering::Release);
        self.lock.take();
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

    #[test]
    fn session_restores_rail_without_nfc_and_retains_when_flagged() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("restore", "0", false);
        let lock = dir.join("cz-cap.lock");
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", &lock);

        {
            let mut s = CapSession::acquire_for("test", "lora1262").unwrap();
            s.enable_ext_5v(false).unwrap();
            assert_eq!(
                fs::read_to_string(dir.join(LED_EXT_5V)).unwrap().trim(),
                "1"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.join(LED_EXT_5V)).unwrap().trim(),
            "0"
        );

        {
            let mut s = CapSession::acquire_for("test", "cc1101-nfc").unwrap();
            s.enable_ext_5v(false).unwrap();
            s.retain_shared_spi0_rail();
        }
        assert_eq!(
            fs::read_to_string(dir.join(LED_EXT_5V)).unwrap().trim(),
            "1"
        );

        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_auto_heals_dropped_rail_when_spidev2_present() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("heal", "0", true);
        let lock = dir.join("cz-cap.lock");
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", &lock);

        {
            let s = CapSession::acquire_for("test", "cc1101-nfc").unwrap();
            assert_eq!(s.rails_before().ext_5v_out, Some(true));
            assert_eq!(
                fs::read_to_string(dir.join(LED_EXT_5V)).unwrap().trim(),
                "1"
            );
            assert_eq!(
                fs::read_to_string(dir.join(LCD_SPI_RESET)).unwrap().trim(),
                "1"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.join(LED_EXT_5V)).unwrap().trim(),
            "1"
        );

        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rail_changes_only_while_no_cap_app_needs_it() {
        let _g = ENV_LOCK.lock().unwrap();
        let dir = make_fake_sysfs("rail", "1", false);
        for led in [LED_GROVE_5V, LED_GROVE_FUN] {
            fs::create_dir_all(dir.join(led).parent().unwrap()).unwrap();
            fs::write(dir.join(led), "0").unwrap();
        }
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));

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

        // The CC1101 + NFC Cap keeps its power even when no app uses it.
        fs::write(dir.join(LED_EXT_5V), "1").unwrap();
        fs::create_dir_all(dir.join("dev")).unwrap();
        fs::write(dir.join("dev/spidev0.2"), "").unwrap();
        assert_eq!(
            set_rail("test", Rail::Ext5v, false),
            Err(RailError::SharedSpi)
        );
        assert_eq!(read_rails().ext_5v_out, Some(true));

        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = fs::remove_dir_all(&dir);
    }
}
