use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bus::BusFault;
use crate::gnss;
use crate::io::{I2cDev, Spi};
use crate::loot::{self, LootDir};
use crate::pi4ioe::{self, ExpanderRegs, Pi4ioe};
use crate::pins::{I2C_BUS, PI4IOE_ADDR, SPI_CAP_PRIMARY, SPI_NFC, UART_DEV};
use crate::sysfs::{
    ensure_nfc_spidev, lock_status, read_rails, read_uart, spidev_nfc_present, CapSession,
    LockStatus, RailStatus, UartStatus, RAIL_RAMP,
};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MockCap {
    Lora1262,
    Lora868Legacy,
    Cc1101Nfc,
    None,
}

pub fn parse_mock_value(raw: &str) -> Option<MockCap> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "1" | "true" | "lora1262" | "lora-1262" | "lora" => Some(MockCap::Lora1262),
        "lora868" | "lora-868" | "legacy" => Some(MockCap::Lora868Legacy),
        "cc1101" | "cc1101-nfc" | "cc1101_nfc" | "nfc" | "subghz" => Some(MockCap::Cc1101Nfc),
        "none" | "absent" | "empty" => Some(MockCap::None),
        _ => None,
    }
}

pub fn mock_from_env() -> Option<MockCap> {
    if let Ok(v) = std::env::var("CZ_MOCK_CAP") {
        if let Some(m) = parse_mock_value(&v) {
            return Some(m);
        }
    }
    match std::env::var("CZ_MOCK_HW").ok().as_deref().map(str::trim) {
        Some("1" | "true" | "yes" | "on") => Some(MockCap::Lora1262),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LnaCheck {
    pub before: ExpanderRegs,
    pub enabled: ExpanderRegs,
    pub restored: ExpanderRegs,
    pub p0_only_preserved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum CapKind {
    Lora1262 {
        pi4ioe_chip_id: u8,
        pi4ioe_io_dir: u8,
        pi4ioe_out_state: u8,
        pi4ioe_out_hiz: u8,
        sx1262_status: Option<u8>,
        uart_live: bool,
        nmea_seen: bool,
        nmea_sample: Option<String>,
        lna_check: Option<LnaCheck>,
    },
    Lora868Legacy {
        uart_live: bool,
        nmea_seen: bool,
        nmea_sample: Option<String>,
    },
    Cc1101Nfc {
        cc1101_version: u8,
        st25_identity: Option<u8>,
        nfc_spidev_ready: bool,
        uart_conflict: bool,
    },
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceNodes {
    pub spidev0_1: bool,
    pub spidev0_2: bool,
    pub i2c_1: bool,
    pub tty_s0: bool,
    pub gpiochip0: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapStatus {
    pub rails: RailStatus,
    pub uart: UartStatus,
    pub lock: LockStatus,
    pub nodes: DeviceNodes,
    pub vault_state: String,
    pub loot: Option<LootDir>,
    pub loot_banner: Option<String>,
    pub mock: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReport {
    pub detected: CapKind,
    pub rails_before: RailStatus,
    pub usb_mux_warning: Option<String>,
    pub warnings: Vec<String>,
    pub mock: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ProbeOptions {
    pub mock: Option<MockCap>,
    pub hold_ms: u64,
    pub verify_lna: bool,
    pub skip_nmea: bool,
    pub fast_classify: bool,
}

pub fn lora1262_expander_present() -> bool {
    let Ok(dev) = I2cDev::open(I2C_BUS, PI4IOE_ADDR) else {
        return false;
    };
    let mut exp = Pi4ioe::new(dev);
    exp.read_state()
        .map(|s| pi4ioe::is_valid_chip_id(s.chip_id))
        .unwrap_or(false)
}

pub fn collect_status(mock: Option<MockCap>) -> CapStatus {
    let vault_state = match cz_hub::vault::state() {
        cz_hub::vault::State::Off => "unconfigured",
        cz_hub::vault::State::Locked => "locked",
        cz_hub::vault::State::Open => "unlocked",
    }
    .to_string();
    let loot = loot::resolve("cz-cap").ok();
    let loot_banner = loot.as_ref().and_then(|l| l.banner().map(str::to_string));

    if mock.is_some() {
        return CapStatus {
            rails: RailStatus {
                ext_5v_out: Some(false),
                ext_usb_gpio_fun: Some(false),
                grove_5v_out: Some(false),
                grove_fun: Some(false),
            },
            uart: UartStatus {
                configured: true,
                live: true,
                reboot_pending: false,
            },
            lock: lock_status(),
            nodes: DeviceNodes {
                spidev0_1: true,
                spidev0_2: matches!(mock, Some(MockCap::Cc1101Nfc)),
                i2c_1: true,
                tty_s0: !matches!(mock, Some(MockCap::Cc1101Nfc)),
                gpiochip0: true,
            },
            vault_state,
            loot,
            loot_banner,
            mock: true,
        };
    }

    CapStatus {
        rails: read_rails(),
        uart: read_uart(),
        lock: lock_status(),
        nodes: DeviceNodes {
            spidev0_1: Path::new(SPI_CAP_PRIMARY).exists(),
            spidev0_2: Path::new(SPI_NFC).exists(),
            i2c_1: Path::new(I2C_BUS).exists(),
            tty_s0: Path::new(UART_DEV).exists(),
            gpiochip0: Path::new("/dev/gpiochip0").exists(),
        },
        vault_state,
        loot,
        loot_banner,
        mock: false,
    }
}

fn mock_report(kind: MockCap, verify_lna: bool) -> ProbeReport {
    let detected = match kind {
        MockCap::Lora1262 => {
            let before = ExpanderRegs {
                chip_id: 0xA0,
                io_dir: 0x00,
                out_state: 0x00,
                out_hiz: 0xFF,
            };
            let lna_check = verify_lna.then_some(LnaCheck {
                before,
                enabled: ExpanderRegs {
                    chip_id: 0xA0,
                    io_dir: 0x01,
                    out_state: 0x01,
                    out_hiz: 0xFE,
                },
                restored: before,
                p0_only_preserved: true,
            });
            CapKind::Lora1262 {
                pi4ioe_chip_id: 0xA0,
                pi4ioe_io_dir: 0x00,
                pi4ioe_out_state: 0x00,
                pi4ioe_out_hiz: 0xFF,
                sx1262_status: Some(0x22),
                uart_live: true,
                nmea_seen: true,
                nmea_sample: Some(
                    "$GNGGA,120000.00,3746.4940,N,12225.1640,W,1,09,1.0,15.0,M,,,,*55".into(),
                ),
                lna_check,
            }
        }
        MockCap::Lora868Legacy => CapKind::Lora868Legacy {
            uart_live: true,
            nmea_seen: true,
            nmea_sample: Some(
                "$GPRMC,120000.00,A,3746.4940,N,12225.1640,W,0.0,0.0,211226,,,A*6B".into(),
            ),
        },
        MockCap::Cc1101Nfc => CapKind::Cc1101Nfc {
            cc1101_version: 0x14,
            st25_identity: Some(0x2A),
            nfc_spidev_ready: true,
            uart_conflict: false,
        },
        MockCap::None => CapKind::None,
    };
    let warnings = match kind {
        MockCap::Lora868Legacy => vec![
            "Cap LoRa868 (legacy board without 0x43 expander); LoRa1262 I2C calls disabled".into(),
        ],
        _ => Vec::new(),
    };
    ProbeReport {
        detected,
        rails_before: read_rails(),
        usb_mux_warning: None,
        warnings,
        mock: true,
    }
}

fn cc1101_status_reg(spi: &Spi, addr: u8) -> io::Result<u8> {
    let mut buf = [0xC0 | addr, 0];
    spi.xfer(&mut buf)?;
    Ok(buf[1])
}

fn probe_cc1101() -> Option<u8> {
    let spi = Spi::open(SPI_CAP_PRIMARY, 0, 4_000_000).ok()?;
    let mut nop = [0x3D];
    let _ = spi.xfer(&mut nop);
    thread::sleep(Duration::from_micros(300));
    let part = cc1101_status_reg(&spi, 0x30).ok()?;
    let ver = cc1101_status_reg(&spi, 0x31).ok()?;
    if part == 0x00 && ver != 0x00 && ver != 0xFF {
        let mut sleep_cmd = [0x36];
        let _ = spi.xfer(&mut sleep_cmd);
        thread::sleep(Duration::from_millis(1));
        let mut spwd = [0x39];
        let _ = spi.xfer(&mut spwd);
        Some(ver)
    } else {
        None
    }
}

/// The version of the CC1101, with `GPIO26` high for a Cap that does not answer without it.
fn find_cc1101(session: &mut CapSession) -> Result<Option<u8>, BusFault> {
    let mut ver = probe_cc1101();
    if ver.is_none() && !session.usb_mux_otg() && session.assert_power_en()? {
        ver = probe_cc1101();
    }
    Ok(ver)
}

/// Whether a CC1101 has the chip select of the header, for an app that wants to use it for
/// another chip. The session has turned the rail on. Reads two registers of the CC1101, and sends
/// nothing that changes a flash chip.
pub fn cc1101_present(session: &mut CapSession) -> io::Result<bool> {
    if let Some(cap) = mock_from_env() {
        return Ok(cap == MockCap::Cc1101Nfc);
    }
    let present = find_cc1101(session)?.is_some();
    if !present {
        session.release_power_en();
    }
    Ok(present)
}

fn probe_st25() -> Option<u8> {
    let spi = Spi::open(SPI_NFC, 1, 5_000_000).ok()?;
    for _ in 0..5 {
        let mut buf = [0x40 | 0x3F, 0];
        if spi.xfer(&mut buf).is_ok() && (buf[1] & 0xF8) == 0x28 {
            return Some(buf[1]);
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

fn probe_sx1262() -> Option<u8> {
    let spi = Spi::open(SPI_CAP_PRIMARY, 0, 2_000_000).ok()?;
    let mut buf = [0xC0, 0x00];
    spi.xfer(&mut buf).ok()?;
    let st = buf[1];
    (st != 0x00 && st != 0xFF).then_some(st)
}

fn is_nmea_sentence(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("$GP") || t.starts_with("$GN") || t.starts_with("$BD") || t.starts_with("$GL")
}

fn find_nmea_sample(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| is_nmea_sentence(l))
        .map(str::to_string)
}

/// Opens the GNSS UART without a way to send on it, and only if nobody else reads it.
fn open_nmea_serial(path: &Path) -> Option<File> {
    if gnss::gpsd_active() {
        return None;
    }
    // `read(true)` alone gives `O_RDONLY`: no byte can reach the receiver on GPIO14.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    // SAFETY: `flock` on a valid open fd.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    (rc == 0).then_some(file)
}

fn peek_nmea_serial(timeout: Duration, stop: Option<&AtomicBool>) -> Option<String> {
    let file = open_nmea_serial(Path::new(UART_DEV))?;
    let fd = file.as_raw_fd();
    // SAFETY: configuring raw 115200 8N1 on a valid tty fd.
    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut tio) == 0 {
            libc::cfmakeraw(&mut tio);
            libc::cfsetispeed(&mut tio, libc::B115200);
            libc::cfsetospeed(&mut tio, libc::B115200);
            tio.c_cflag |= libc::CLOCAL | libc::CREAD;
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &tio);
        }
    }
    let start = Instant::now();
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 256];
    let mut f = file;
    while start.elapsed() < timeout && !stopped(stop) {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid stack struct.
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            match f.read(&mut chunk) {
                Ok(n) if n > 0 => {
                    buf.extend_from_slice(&chunk[..n]);
                    let s = String::from_utf8_lossy(&buf);
                    if let Some(sample) = find_nmea_sample(&s) {
                        return Some(sample);
                    }
                    if buf.len() > 2048 {
                        buf.drain(..1024);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn peek_nmea_gpsd(timeout: Duration, stop: Option<&AtomicBool>) -> Option<String> {
    let addr: SocketAddr = "127.0.0.1:2947".parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.write_all(b"?WATCH={\"enable\":true,\"nmea\":true};\n");
    let start = Instant::now();
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 256];
    while start.elapsed() < timeout && !stopped(stop) {
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => {
                buf.extend_from_slice(&chunk[..n]);
                let s = String::from_utf8_lossy(&buf);
                if let Some(sample) = find_nmea_sample(&s) {
                    return Some(sample);
                }
                if buf.len() > 2048 {
                    buf.drain(..1024);
                }
            }
            Ok(_) => break,
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
            }
            Err(_) => break,
        }
    }
    None
}

fn peek_nmea(session: &CapSession, stop: Option<&AtomicBool>) -> Option<String> {
    if !Path::new(UART_DEV).exists() {
        return None;
    }
    peek_nmea_serial(Duration::from_millis(1100), stop).or_else(|| {
        if stopped(stop) {
            return None;
        }
        if !gnss::gpsd_active() {
            // The connection below starts the service.
            session.mark_uses_gpsd();
        }
        peek_nmea_gpsd(Duration::from_millis(450), stop)
    })
}

fn hold_for(ms: u64) {
    if ms > 0 {
        thread::sleep(Duration::from_millis(ms));
    }
}

fn stopped(stop: Option<&AtomicBool>) -> bool {
    stop.is_some_and(|s| s.load(Ordering::Acquire))
}

/// An error can be a `BusFault`.
pub fn run_probe(opts: ProbeOptions) -> io::Result<ProbeReport> {
    run_probe_until(opts, None)
}

/// `run_probe` for a check that may end early. A stopped probe knows nothing about the Cap.
pub(crate) fn run_probe_until(
    opts: ProbeOptions,
    stop: Option<&AtomicBool>,
) -> io::Result<ProbeReport> {
    if opts.mock.is_some() {
        return run_mock_probe(opts);
    }
    let mut session = CapSession::acquire("cz-cap")?;
    let report = run_probe_in(&mut session, opts, stop)?;
    hold_for(opts.hold_ms);
    session.restore();
    Ok(report)
}

fn run_mock_probe(opts: ProbeOptions) -> io::Result<ProbeReport> {
    let kind = opts.mock.unwrap_or(MockCap::None);
    let touch_sysfs = std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some() || opts.hold_ms > 0;
    let mut session = None;
    if touch_sysfs {
        let mut s = CapSession::acquire("cz-cap")?;
        s.enable_ext_5v(false)?;
        session = Some(s);
    }
    let report = mock_report(kind, opts.verify_lna);
    hold_for(opts.hold_ms);
    if let Some(s) = session.as_mut() {
        s.restore();
    }
    Ok(report)
}

/// Classifies the Cap inside a session that the caller keeps, so the rail stays on afterwards.
pub(crate) fn run_probe_in(
    session: &mut CapSession,
    opts: ProbeOptions,
    stop: Option<&AtomicBool>,
) -> io::Result<ProbeReport> {
    if let Some(kind) = opts.mock {
        return Ok(mock_report(kind, opts.verify_lna));
    }

    let rails_before = session.rails_before();
    let mut warnings = Vec::new();
    let usb_mux_warning = session.usb_mux_otg().then(|| {
        "14P USB Mux is on USB (GPIO23/GPIO26 disconnected from 14P header); set GPIO in Cardputer HW"
            .to_string()
    });
    if let Some(w) = &usb_mux_warning {
        warnings.push(w.clone());
    }

    session.power_ext_5v_until(RAIL_RAMP, stop)?;

    let uart = read_uart();
    let detected = if let Ok(dev) = I2cDev::open(I2C_BUS, PI4IOE_ADDR) {
        let mut exp = Pi4ioe::new(dev);
        match exp.read_state() {
            Ok(state) => {
                if !pi4ioe::is_valid_chip_id(state.chip_id) {
                    warnings.push(format!(
                        "0x43 responded with unexpected chip_id=0x{:02x}",
                        state.chip_id
                    ));
                }
                let lna_check = if opts.verify_lna {
                    match exp.enable_lora_rf_path().and_then(|_| exp.read_state()) {
                        Ok(enabled) => {
                            let preserved = (enabled.io_dir & 0xFE) == (state.io_dir & 0xFE)
                                && (enabled.out_hiz & 0xFE) == (state.out_hiz & 0xFE)
                                && (enabled.out_state & 0xFE) == (state.out_state & 0xFE)
                                && (enabled.io_dir & 0x01) == 0x01
                                && (enabled.out_hiz & 0x01) == 0x00
                                && (enabled.out_state & 0x01) == 0x01;
                            let restored = exp
                                .restore_state(&state)
                                .and_then(|_| exp.read_state())
                                .unwrap_or(enabled);
                            Some(LnaCheck {
                                before: state,
                                enabled,
                                restored,
                                p0_only_preserved: preserved,
                            })
                        }
                        Err(e) => {
                            warnings.push(format!("verify-lna failed: {e}"));
                            None
                        }
                    }
                } else {
                    None
                };
                let sx1262_status = probe_sx1262();
                let nmea_sample = if opts.skip_nmea || opts.fast_classify {
                    None
                } else {
                    peek_nmea(session, stop)
                };
                CapKind::Lora1262 {
                    pi4ioe_chip_id: state.chip_id,
                    pi4ioe_io_dir: state.io_dir,
                    pi4ioe_out_state: state.out_state,
                    pi4ioe_out_hiz: state.out_hiz,
                    sx1262_status,
                    uart_live: uart.live,
                    nmea_seen: nmea_sample.is_some(),
                    nmea_sample,
                    lna_check,
                }
            }
            Err(_) => detect_without_expander(session, &uart, opts.skip_nmea, stop, &mut warnings)?,
        }
    } else {
        detect_without_expander(session, &uart, opts.skip_nmea, stop, &mut warnings)?
    };

    Ok(ProbeReport {
        detected,
        rails_before,
        usb_mux_warning,
        warnings,
        mock: false,
    })
}

fn detect_without_expander(
    session: &mut CapSession,
    uart: &UartStatus,
    skip_nmea: bool,
    stop: Option<&AtomicBool>,
    warnings: &mut Vec<String>,
) -> io::Result<CapKind> {
    if let Some(cc1101_version) = find_cc1101(session)? {
        let nfc_spidev_ready = match ensure_nfc_spidev() {
            Ok(ok) => ok,
            Err(e) => {
                warnings.push(e);
                false
            }
        };
        let st25_identity = nfc_spidev_ready.then(probe_st25).flatten();
        let uart_conflict = uart.configured || uart.live;
        if uart_conflict {
            warnings
                .push("14P Cap UART is ON (GPIO14/GPIO15 conflict with CC1101 RF_SW0/GDO0)".into());
        }
        return Ok(CapKind::Cc1101Nfc {
            cc1101_version,
            st25_identity,
            nfc_spidev_ready,
            uart_conflict,
        });
    }

    if spidev_nfc_present() {
        if let Some(st25_id) = probe_st25() {
            let uart_conflict = uart.configured || uart.live;
            if uart_conflict {
                warnings.push(
                    "14P Cap UART is ON (GPIO14/GPIO15 conflict with CC1101 RF_SW0/GDO0)".into(),
                );
            }
            return Ok(CapKind::Cc1101Nfc {
                cc1101_version: 0,
                st25_identity: Some(st25_id),
                nfc_spidev_ready: true,
                uart_conflict,
            });
        }
    }

    // A LoRa Cap resets its radio with this pin.
    session.release_power_en();
    let nmea_sample = if skip_nmea {
        None
    } else {
        peek_nmea(session, stop)
    };
    Ok(if nmea_sample.is_some() {
        warnings.push(
            "Cap LoRa868 (legacy board without 0x43 expander); LoRa1262 I2C calls disabled".into(),
        );
        CapKind::Lora868Legacy {
            uart_live: uart.live,
            nmea_seen: true,
            nmea_sample,
        }
    } else {
        CapKind::None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_parser_accepts_known_aliases() {
        assert_eq!(parse_mock_value("lora1262"), Some(MockCap::Lora1262));
        assert_eq!(parse_mock_value("lora868"), Some(MockCap::Lora868Legacy));
        assert_eq!(parse_mock_value("cc1101-nfc"), Some(MockCap::Cc1101Nfc));
        assert_eq!(parse_mock_value("none"), Some(MockCap::None));
        assert_eq!(parse_mock_value("bogus"), None);
    }

    #[test]
    fn nmea_sample_extraction() {
        let text = "garbage\n$GNGGA,120000.00,,,,,0,00,,,M,,M,,*56\n";
        assert_eq!(
            find_nmea_sample(text).as_deref(),
            Some("$GNGGA,120000.00,,,,,0,00,,,M,,M,,*56")
        );
        assert_eq!(find_nmea_sample("no sentences here\n"), None);
    }

    #[test]
    fn nmea_port_opens_read_only_and_refuses_a_locked_port() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        let path = std::env::temp_dir().join(format!("cz-cap-tty-{}", std::process::id()));
        std::fs::write(&path, "$GNGGA,\n").unwrap();
        let first = open_nmea_serial(&path).unwrap();
        // SAFETY: `F_GETFL` on a valid open fd.
        let flags = unsafe { libc::fcntl(first.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_ACCMODE, libc::O_RDONLY);
        assert_ne!(flags & libc::O_NONBLOCK, 0);
        assert!(open_nmea_serial(&path).is_none());
        drop(first);
        assert!(open_nmea_serial(&path).is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mock_probe_classifies_legacy_board() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        let report = run_probe(ProbeOptions {
            mock: Some(MockCap::Lora868Legacy),
            hold_ms: 0,
            verify_lna: false,
            skip_nmea: false,
            fast_classify: false,
        })
        .unwrap();
        assert!(matches!(
            report.detected,
            CapKind::Lora868Legacy {
                nmea_seen: true,
                ..
            }
        ));
        assert!(report.warnings.iter().any(|w| w.contains("legacy board")));
    }
}
