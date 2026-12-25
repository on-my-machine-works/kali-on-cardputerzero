//! Which I2C buses and serial ports are free, and who holds the others.

use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PinLockReason {
    CzCap(String),
    Gpsd,
    Console,
    BluetoothHci,
    ProcessBusy(String),
}

impl PinLockReason {
    pub fn chip_label(&self) -> &'static str {
        match self {
            Self::CzCap(_) => "[CAP LOCKED]",
            Self::Gpsd => "[GPSD LOCK]",
            Self::Console => "[CONSOLE]",
            Self::BluetoothHci => "[BT HCI]",
            Self::ProcessBusy(_) => "[BUSY]",
        }
    }

    pub fn owner_text(&self) -> String {
        match self {
            Self::CzCap(holder) => holder.clone(),
            Self::Gpsd => "gpsd GNSS service".into(),
            Self::Console => "Kernel serial console".into(),
            Self::BluetoothHci => "Bluetooth HCI UART".into(),
            Self::ProcessBusy(holder) => holder.clone(),
        }
    }
}

impl fmt::Display for PinLockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.owner_text())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct I2cBusInfo {
    pub bus: u32,
    pub adapter: String,
    pub present: bool,
}

impl I2cBusInfo {
    pub fn dev_path(&self) -> String {
        format!("/dev/i2c-{}", self.bus)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UartPortInfo {
    pub path: String,
    pub name: String,
    pub kind_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedUartPort {
    pub path: String,
    pub name: String,
    pub reason: PinLockReason,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UartDiscovery {
    pub usable: Vec<UartPortInfo>,
    pub skipped: Vec<SkippedUartPort>,
}

fn env_path(name: &str, default: &str) -> PathBuf {
    std::env::var_os(name)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn dev_root() -> PathBuf {
    env_path("CZ_PROBE_DEV_ROOT", "/dev")
}

fn sysfs_root() -> PathBuf {
    env_path("CZ_PROBE_SYSFS_ROOT", "/sys")
}

fn mock_hw_enabled() -> bool {
    std::env::var("CZ_MOCK_HW").ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn mock_cap_lock() -> Option<String> {
    std::env::var("CZ_PROBE_MOCK_CAP_LOCK")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn mock_csv_set(name: &str) -> Vec<String> {
    std::env::var(name)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

pub fn cap_lock_holder() -> Option<String> {
    if let Some(holder) = mock_cap_lock() {
        return Some(holder);
    }
    let st = cz_cap::lock_status();
    if st.locked {
        let holder = st
            .owner
            .as_ref()
            .map(cz_cap::LockOwner::summary)
            .or(st.holder)
            .unwrap_or_else(|| "active Cap app".into());
        return Some(holder);
    }
    None
}

/// The primary bus, `i2c-1`, comes first.
pub fn enumerate_i2c_buses() -> Vec<I2cBusInfo> {
    let dev = dev_root();
    let sys = sysfs_root();
    let mut buses = Vec::new();
    if let Ok(entries) = fs::read_dir(&dev) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(num_str) = name.strip_prefix("i2c-") else {
                continue;
            };
            let Ok(bus) = num_str.parse::<u32>() else {
                continue;
            };
            let adapter = fs::read_to_string(sys.join(format!("class/i2c-adapter/i2c-{bus}/name")))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("i2c-{bus}"));
            buses.push(I2cBusInfo {
                bus,
                adapter,
                present: true,
            });
        }
    }
    buses.sort_by_key(|b| (u8::from(b.bus != 1), b.bus));
    if buses.is_empty() {
        if cz_runner::fixture_mode() || mock_hw_enabled() {
            buses.push(I2cBusInfo {
                bus: 1,
                adapter: "bcm2835-i2c1".into(),
                present: true,
            });
        } else {
            buses.push(I2cBusInfo {
                bus: 1,
                adapter: "i2c-dev absent".into(),
                present: false,
            });
        }
    }
    buses
}

/// Cap apps share buses 0 and 1.
pub fn check_i2c_bus_arbitration(bus: u32) -> Result<(), PinLockReason> {
    if bus <= 1 {
        if let Some(holder) = cap_lock_holder() {
            return Err(PinLockReason::CzCap(holder));
        }
    }
    Ok(())
}

/// `Ok(None)` when the bus needs no lock, or there is no place to keep one.
pub fn try_acquire_i2c_guard(bus: u32) -> Result<Option<cz_cap::CapLock>, PinLockReason> {
    check_i2c_bus_arbitration(bus)?;
    if bus > 1 || cz_runner::fixture_mode() || mock_hw_enabled() {
        return Ok(None);
    }
    match cz_cap::CapLock::acquire_with_cap(crate::APP, &format!("i2c-{bus}")) {
        Ok(lock) => Ok(Some(lock)),
        Err(err) if err.kind() == ErrorKind::WouldBlock => {
            let holder = cap_lock_holder().unwrap_or_else(|| "active Cap app".into());
            Err(PinLockReason::CzCap(holder))
        }
        Err(err)
            if err.kind() == ErrorKind::PermissionDenied || err.kind() == ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}

fn uart_sort_key(name: &str) -> (u8, u32, String) {
    let (rank, rest) = if let Some(r) = name.strip_prefix("ttyUSB") {
        (0, r)
    } else if let Some(r) = name.strip_prefix("ttyACM") {
        (1, r)
    } else if let Some(r) = name.strip_prefix("ttyS") {
        (2, r)
    } else if let Some(r) = name.strip_prefix("ttyAMA") {
        (3, r)
    } else {
        (4, name)
    };
    let num = rest.parse::<u32>().unwrap_or(u32::MAX);
    (rank, num, name.to_string())
}

fn uart_kind_label(name: &str) -> &'static str {
    if name.starts_with("ttyUSB") {
        "USB UART"
    } else if name.starts_with("ttyACM") {
        "USB CDC"
    } else if name.starts_with("ttyS") {
        "14P UART"
    } else if name.starts_with("ttyAMA") {
        "PL011 UART"
    } else {
        "Serial"
    }
}

fn is_candidate_uart_name(name: &str) -> bool {
    name.starts_with("ttyUSB")
        || name.starts_with("ttyACM")
        || name.starts_with("ttyS")
        || name.starts_with("ttyAMA")
}

fn is_phantom_8250(sys: &Path, name: &str) -> bool {
    if !name.starts_with("ttyS") {
        return false;
    }
    let ty_path = sys.join(format!("class/tty/{name}/type"));
    fs::read_to_string(ty_path)
        .ok()
        .is_some_and(|s| s.trim() == "0")
}

fn is_console_tty(dev: &Path, sys: &Path, name: &str) -> bool {
    let mock = mock_csv_set("CZ_PROBE_MOCK_CONSOLES");
    if mock
        .iter()
        .any(|c| c == name || c.ends_with(&format!("/{name}")))
    {
        return true;
    }
    let active_path = sys.join("class/tty/console/active");
    let Ok(active) = fs::read_to_string(active_path) else {
        return false;
    };
    let serial0_target = fs::read_link(dev.join("serial0"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
    for tok in active.split_whitespace() {
        let base = tok.rsplit('/').next().unwrap_or(tok);
        if base == name {
            return true;
        }
        if base == "serial0" && serial0_target.as_deref() == Some(name) {
            return true;
        }
    }
    false
}

fn is_bluetooth_hci_tty(sys: &Path, name: &str) -> bool {
    let hci_dev = fs::canonicalize(sys.join("class/bluetooth/hci0/device")).ok();
    let tty_dev = fs::canonicalize(sys.join(format!("class/tty/{name}/device"))).ok();
    if let (Some(h), Some(t)) = (hci_dev, tty_dev) {
        if h == t || h.starts_with(&t) {
            return true;
        }
    }
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let pid_name = entry.file_name();
            if !pid_name
                .to_string_lossy()
                .chars()
                .all(|c| c.is_ascii_digit())
            {
                continue;
            }
            let p = entry.path();
            let Ok(comm) = fs::read_to_string(p.join("comm")) else {
                continue;
            };
            let comm = comm.trim();
            if comm != "btattach" && comm != "hciattach" && comm != "btuart" {
                continue;
            }
            if let Ok(raw) = fs::read(p.join("cmdline")) {
                let cmd = String::from_utf8_lossy(&raw);
                if cmd.contains(name) {
                    return true;
                }
            }
        }
    }
    false
}

fn parse_gpsd_default_devices(text: &str) -> Vec<String> {
    for line in text.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("DEVICES=") else {
            continue;
        };
        let inner = rest.trim().trim_matches('"').trim_matches('\'');
        return inner
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    Vec::new()
}

fn gpsd_devices_socket_query() -> Vec<String> {
    let Ok(sock) = "127.0.0.1:2947".parse::<SocketAddr>() else {
        return Vec::new();
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&sock, Duration::from_millis(150)) else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
    if stream.write_all(b"?DEVICES;\n").is_err() {
        return Vec::new();
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(250) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) {
                    if v.get("class").and_then(|c| c.as_str()) == Some("DEVICES") {
                        if let Some(arr) = v.get("devices").and_then(|d| d.as_array()) {
                            return arr
                                .iter()
                                .filter_map(|d| d.get("path").and_then(|p| p.as_str()))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(String::from)
                                .collect();
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    Vec::new()
}

fn gpsd_owns_node(node_path: &str, name: &str, allow_net_query: bool) -> bool {
    let mocked = mock_csv_set("CZ_PROBE_MOCK_GPSD_DEVS");
    if mocked
        .iter()
        .any(|p| p == node_path || p.ends_with(&format!("/{name}")))
    {
        return true;
    }
    let mut gpsd_pids = Vec::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let pid_name = entry.file_name();
            if !pid_name
                .to_string_lossy()
                .chars()
                .all(|c| c.is_ascii_digit())
            {
                continue;
            }
            let p = entry.path();
            if let Ok(comm) = fs::read_to_string(p.join("comm")) {
                if comm.trim() == "gpsd" {
                    gpsd_pids.push(p);
                }
            }
        }
    }
    // A connection to port 2947 would make systemd start gpsd.
    if gpsd_pids.is_empty() {
        return false;
    }
    for p in &gpsd_pids {
        if let Ok(raw) = fs::read(p.join("cmdline")) {
            let cmd = String::from_utf8_lossy(&raw);
            if cmd.contains(node_path) || cmd.contains(&format!("/{name}")) {
                return true;
            }
        }
    }
    if let Ok(cfg) = fs::read_to_string("/etc/default/gpsd") {
        if parse_gpsd_default_devices(&cfg)
            .iter()
            .any(|p| p == node_path || p.ends_with(&format!("/{name}")))
        {
            return true;
        }
    }
    if allow_net_query {
        return gpsd_devices_socket_query()
            .iter()
            .any(|p| p == node_path || p.ends_with(&format!("/{name}")));
    }
    false
}

fn uucp_lock_owner(name: &str) -> Option<String> {
    for dir in ["/run/lock", "/var/lock"] {
        let p = Path::new(dir).join(format!("LCK..{name}"));
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(pid) = raw.trim().parse::<i32>() else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        // SAFETY: signal 0 checks process existence without delivering any signal.
        let rc = unsafe { libc::kill(pid, 0) };
        let alive = rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if alive {
            return Some(format!("lockfile (pid {pid})"));
        }
    }
    None
}

pub fn check_uart_node_arbitration(
    path: &Path,
    allow_net_query: bool,
) -> Result<(), PinLockReason> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let display = format!("/dev/{name}");
    let dev = dev_root();
    let sys = sysfs_root();

    if is_console_tty(&dev, &sys, &name) {
        return Err(PinLockReason::Console);
    }
    if is_bluetooth_hci_tty(&sys, &name) {
        return Err(PinLockReason::BluetoothHci);
    }
    if name == "ttyS0" {
        if let Some(holder) = cap_lock_holder() {
            return Err(PinLockReason::CzCap(holder));
        }
        if std::env::var_os("CZ_PROBE_DEV_ROOT").is_none()
            && cz_cap::spidev_nfc_present()
            && cz_cap::read_grove_pins() != Some(false)
        {
            return Err(PinLockReason::CzCap("Cap CC1101+NFC (GPIO14/15)".into()));
        }
    }
    if gpsd_owns_node(&display, &name, allow_net_query) {
        return Err(PinLockReason::Gpsd);
    }
    if let Some(holder) = uucp_lock_owner(&name) {
        return Err(PinLockReason::ProcessBusy(holder));
    }
    Ok(())
}

pub fn discover_uart_ports(allow_net_query: bool) -> UartDiscovery {
    let dev = dev_root();
    let sys = sysfs_root();
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(&dev) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if is_candidate_uart_name(&name) && !is_phantom_8250(&sys, &name) {
                names.push(name);
            }
        }
    }
    names.sort_by_key(|n| uart_sort_key(n));
    let mut out = UartDiscovery::default();
    for name in names {
        let path = format!("/dev/{name}");
        match check_uart_node_arbitration(Path::new(&path), allow_net_query) {
            Ok(()) => out.usable.push(UartPortInfo {
                path,
                kind_label: uart_kind_label(&name).into(),
                name,
            }),
            Err(reason) => out.skipped.push(SkippedUartPort { path, name, reason }),
        }
    }
    if out.usable.is_empty()
        && out.skipped.is_empty()
        && std::env::var_os("CZ_PROBE_DEV_ROOT").is_none()
        && (cz_runner::fixture_mode() || mock_hw_enabled())
    {
        out.usable.push(UartPortInfo {
            path: "/dev/ttyUSB0".into(),
            name: "ttyUSB0".into(),
            kind_label: "USB UART".into(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn clear_env() {
        for k in [
            "CZ_PROBE_DEV_ROOT",
            "CZ_PROBE_SYSFS_ROOT",
            "CZ_PROBE_MOCK_CAP_LOCK",
            "CZ_PROBE_MOCK_GPSD_DEVS",
            "CZ_PROBE_MOCK_CONSOLES",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn cap_lock_blocks_shared_i2c_and_ttys0() {
        let _g = ENV_LOCK.lock().unwrap();
        clear_env();
        let tmp = std::env::temp_dir().join(format!("cz-probe-arb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let dev = tmp.join("dev");
        let sys = tmp.join("sys");
        fs::create_dir_all(dev.clone()).unwrap();
        fs::create_dir_all(sys.join("class/tty/ttyS0")).unwrap();
        fs::create_dir_all(sys.join("class/tty/ttyS1")).unwrap();
        fs::create_dir_all(sys.join("class/tty/console")).unwrap();
        fs::write(dev.join("i2c-1"), "").unwrap();
        fs::write(dev.join("i2c-2"), "").unwrap();
        fs::write(dev.join("ttyS0"), "").unwrap();
        fs::write(dev.join("ttyS1"), "").unwrap();
        fs::write(dev.join("ttyAMA0"), "").unwrap();
        fs::write(dev.join("ttyUSB0"), "").unwrap();
        fs::write(sys.join("class/tty/ttyS0/type"), "4\n").unwrap();
        fs::write(sys.join("class/tty/ttyS1/type"), "0\n").unwrap();
        fs::write(sys.join("class/tty/console/active"), "ttyAMA0\n").unwrap();

        std::env::set_var("CZ_PROBE_DEV_ROOT", &dev);
        std::env::set_var("CZ_PROBE_SYSFS_ROOT", &sys);
        std::env::set_var("CZ_PROBE_MOCK_CAP_LOCK", "cz-loramon (pid 1234)");
        std::env::set_var("CZ_PROBE_MOCK_GPSD_DEVS", "/dev/ttyUSB0");

        let buses = enumerate_i2c_buses();
        assert_eq!(buses.len(), 2);
        assert_eq!(buses[0].bus, 1);
        assert_eq!(
            check_i2c_bus_arbitration(1),
            Err(PinLockReason::CzCap("cz-loramon (pid 1234)".into()))
        );
        assert!(check_i2c_bus_arbitration(2).is_ok());

        let disc = discover_uart_ports(false);
        assert!(disc.usable.is_empty(), "{disc:?}");
        assert!(
            disc.skipped.iter().all(|p| p.name != "ttyS1"),
            "phantom 8250 must be hidden"
        );
        assert!(disc
            .skipped
            .iter()
            .any(|p| p.name == "ttyS0" && matches!(p.reason, PinLockReason::CzCap(_))));
        assert!(disc
            .skipped
            .iter()
            .any(|p| p.name == "ttyAMA0" && p.reason == PinLockReason::Console));
        assert!(disc
            .skipped
            .iter()
            .any(|p| p.name == "ttyUSB0" && p.reason == PinLockReason::Gpsd));

        clear_env();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_gpsd_default_devices_line() {
        let cfg = "DEVICES=\"/dev/ttyS0 /dev/ttyACM0\"\nGPSD_OPTIONS=\"-s 115200\"\n";
        assert_eq!(
            parse_gpsd_default_devices(cfg),
            vec!["/dev/ttyS0".to_string(), "/dev/ttyACM0".to_string()]
        );
    }
}
