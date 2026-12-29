use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bus::{check_bus, BusFault};
use crate::gnss::gpsd_addr;
use crate::mesh::link::port_has_client;
use crate::mesh::proto::encode_heartbeat;
use crate::pins::UART_DEV;
use crate::probe::{mock_from_env, run_probe_in, run_probe_until, CapKind, ProbeOptions};
use crate::setup::{
    gpsd_bin, meshtasticd_bin, meshtasticd_configured, network_online, usb_serial_nodes,
};
use crate::sysfs::{
    lock_status, read_rails, read_uart, spidev_nfc_present, sysfs_root, CapSession,
};

const GPS_CAP: &str = "Cap LoRa-1262 (GPS)";
/// A Cap that goes in or out while the header has power can stop the keyboard bus.
const POWER_OFF_FIRST: &str = "Power off before attaching a Cap";
const RESEAT: &str = "Power off, then re-seat the Cap";
const CAP_OR_USB_NODE: &str = "USB node, or power off & attach Cap";
const GPSD_SERVICE: &str = "gpsd service (127.0.0.1:2947)";
/// Long enough for `gpsd.socket` to start the service on the CM0.
const GPSD_START: Duration = Duration::from_millis(3000);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpectedHardware {
    Cc1101Nfc,
    Cc1101Subghz,
    Lora1262,
    GnssUart,
    WardriveGnss,
    MeshtasticDaemon,
    WifiBle,
}

impl ExpectedHardware {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cc1101Nfc | Self::Cc1101Subghz => "Cap CC1101 + NFC",
            Self::Lora1262 => "Cap LoRa-1262",
            Self::GnssUart | Self::WardriveGnss => "Cap LoRa-1262 (GPS)",
            Self::MeshtasticDaemon => "Meshtastic Service",
            Self::WifiBle => "Onboard Wi-Fi & BLE",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeshStage0 {
    #[default]
    Generic,
    WrongHardware,
    NoHardware,
    SetupNeeded,
    ServiceStopped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightCheck {
    pub ready: bool,
    pub expected: String,
    pub detected: String,
    pub fix_hint: String,
    pub can_pause_mesh: bool,
    #[serde(default)]
    pub mesh_stage: MeshStage0,
    #[serde(default)]
    pub online_ready: bool,
    #[serde(default)]
    pub wifi_ready: bool,
    /// The keyboard bus stopped. A retry cannot help while the fault is there.
    #[serde(default)]
    pub bus_fault: Option<BusFault>,
}

impl PreflightCheck {
    pub fn bus_conflict(fault: BusFault) -> Self {
        Self {
            bus_fault: Some(fault),
            ..Self::blocked(
                "Keyboard bus i2c-1 free",
                fault.to_string(),
                "Power off, check Cap and its Grove",
            )
        }
    }

    /// For an error of a session or a probe.
    fn failed(expected: impl Into<String>, err: &std::io::Error) -> Self {
        match BusFault::of(err) {
            Some(fault) => Self::bus_conflict(fault),
            None => Self::blocked(expected, err.to_string(), RESEAT),
        }
    }

    fn blocked(
        expected: impl Into<String>,
        detected: impl Into<String>,
        fix_hint: impl Into<String>,
    ) -> Self {
        Self {
            expected: expected.into(),
            detected: detected.into(),
            fix_hint: fix_hint.into(),
            ..Self::default()
        }
    }

    pub fn ok(hw: ExpectedHardware) -> Self {
        Self {
            ready: true,
            expected: hw.label().into(),
            detected: format!("{} ready", hw.label()),
            wifi_ready: matches!(
                hw,
                ExpectedHardware::WifiBle | ExpectedHardware::WardriveGnss
            ),
            ..Self::default()
        }
    }

    pub fn checking(hw: ExpectedHardware) -> Self {
        Self::blocked(hw.label(), "Checking hardware...", "")
    }
}

fn mock_preflight(hw: ExpectedHardware, raw: &str) -> PreflightCheck {
    let val = raw.trim().to_ascii_lowercase();
    let wardrive = matches!(hw, ExpectedHardware::WardriveGnss);
    match val.as_str() {
        "ok" | "ready" => PreflightCheck::ok(hw),
        "no-wifi" => PreflightCheck::blocked(
            "Wireless adapter (wlan0)",
            "No Wi-Fi adapter found",
            "Enable Wi-Fi or attach USB adapter",
        ),
        "wrong-cap" | "wrong" => {
            if matches!(hw, ExpectedHardware::MeshtasticDaemon) {
                return PreflightCheck {
                    mesh_stage: MeshStage0::WrongHardware,
                    ..PreflightCheck::blocked(
                        "Cap LoRa-1262 (or USB node)",
                        "Cap CC1101 + NFC",
                        "Power off, attach LoRa Cap or USB node",
                    )
                };
            }
            if matches!(
                hw,
                ExpectedHardware::GnssUart | ExpectedHardware::WardriveGnss
            ) {
                return PreflightCheck {
                    wifi_ready: wardrive,
                    ..PreflightCheck::blocked(
                        "Cap LoRa-1262 (GPS)",
                        "Cap CC1101 + NFC (no GPS)",
                        "Power off & attach LoRa-1262 Cap",
                    )
                };
            }
            let other = match hw {
                ExpectedHardware::Cc1101Nfc | ExpectedHardware::Cc1101Subghz => "Cap LoRa-1262",
                _ => "Cap CC1101 + NFC",
            };
            PreflightCheck::blocked(
                format!("{} on 14-pin port", hw.label()),
                format!("{other} attached"),
                "Power off, swap 14-pin Cap & retry",
            )
        }
        "uart-conflict" => PreflightCheck::blocked(
            "14P Cap UART OFF (GPIO14 RF switch)",
            "14P Cap UART is ON (pin conflict)",
            "Turn OFF 14P Cap UART in Settings",
        ),
        "setup-needed" | "setup-online" => PreflightCheck {
            mesh_stage: MeshStage0::SetupNeeded,
            online_ready: true,
            ..PreflightCheck::blocked(
                "Cap LoRa-1262 detected",
                "Ready to install over Wi-Fi",
                "sudo cz-cap setup meshtastic",
            )
        },
        "setup-offline" => PreflightCheck {
            mesh_stage: MeshStage0::SetupNeeded,
            ..PreflightCheck::blocked(
                "Cap LoRa-1262 detected",
                "Connect Wi-Fi & disable Passive first",
                "sudo cz-cap setup meshtastic",
            )
        },
        "uart-off" | "no-uart" => PreflightCheck {
            wifi_ready: wardrive,
            ..PreflightCheck::blocked(
                "14-pin GPS serial port enabled",
                "14P Cap UART is OFF",
                "Enable 14P Cap UART in Settings -> HW",
            )
        },
        "bus-scl" => PreflightCheck::bus_conflict(BusFault::SclStuckOrTimeout),
        "bus-sda" => PreflightCheck::bus_conflict(BusFault::SdaStuckLow),
        "usb-otg" => PreflightCheck::blocked(
            "USB-C port set to Host mode",
            "USB-C Mux is set to OTG",
            "Set USB-C Host in Settings -> HW",
        ),
        "lock-busy" | "busy" => {
            let can_pause_mesh = matches!(hw, ExpectedHardware::Lora1262);
            PreflightCheck {
                can_pause_mesh,
                mesh_stage: MeshStage0::NoHardware,
                wifi_ready: wardrive,
                ..PreflightCheck::blocked(
                    format!("Exclusive access to {}", hw.label()),
                    if can_pause_mesh {
                        "Radio held by meshtasticd / Mesh"
                    } else {
                        "Another Cap app is using this radio"
                    },
                    if can_pause_mesh {
                        "Pause Meshtastic to inspect raw RF"
                    } else {
                        "Close the other Cap app & retry"
                    },
                )
            }
        }
        "mesh-offline" | "service-stopped" => PreflightCheck {
            mesh_stage: MeshStage0::ServiceStopped,
            online_ready: true,
            ..PreflightCheck::blocked(
                "Cap LoRa-1262 ready",
                "meshtasticd service is stopped",
                "Attach the RP-SMA antenna first",
            )
        },
        _ if matches!(hw, ExpectedHardware::MeshtasticDaemon) => PreflightCheck {
            mesh_stage: MeshStage0::NoHardware,
            ..PreflightCheck::blocked(
                "Cap LoRa-1262 (or USB node)",
                "No LoRa Cap or USB node detected",
                CAP_OR_USB_NODE,
            )
        },
        _ if matches!(hw, ExpectedHardware::WifiBle) => PreflightCheck::blocked(
            "Wireless adapter (wlan0)",
            "No Wi-Fi adapter found",
            "Enable Wi-Fi or attach USB adapter",
        ),
        _ if matches!(
            hw,
            ExpectedHardware::GnssUart | ExpectedHardware::WardriveGnss
        ) =>
        {
            PreflightCheck {
                wifi_ready: wardrive,
                ..PreflightCheck::blocked(
                    "Cap LoRa-1262 (GPS)",
                    "No GPS Cap detected",
                    POWER_OFF_FIRST,
                )
            }
        }
        _ => PreflightCheck::blocked(
            format!("{} on 14-pin port", hw.label()),
            "No Cap detected",
            POWER_OFF_FIRST,
        ),
    }
}

/// Asks `gpsd` which receivers it reads. `None` means no answer, and an empty list means that
/// `gpsd` runs without a receiver. The first connection starts the service, so allow for that.
fn gpsd_devices_at(addr: &str, stop: Option<&AtomicBool>) -> Option<Vec<String>> {
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return None;
    }
    let sock = addr.parse::<SocketAddr>().ok()?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_millis(250)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(40)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    stream.write_all(b"?DEVICES;\n").ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let start = Instant::now();
    while start.elapsed() < GPSD_START {
        if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
            return None;
        }
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return None,
            Ok(_) => {
                if let Some(paths) = parse_gpsd_devices_line(&String::from_utf8_lossy(&line)) {
                    return Some(paths);
                }
                line.clear();
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return None,
        }
    }
    None
}

fn parse_gpsd_devices_line(line: &str) -> Option<Vec<String>> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("class").and_then(|c| c.as_str()) != Some("DEVICES") {
        return None;
    }
    let arr = v.get("devices").and_then(|d| d.as_array())?;
    let paths = arr
        .iter()
        .filter_map(|dev| dev.get("path").and_then(|p| p.as_str()))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    Some(paths)
}

/// Verify an active Meshtastic `FromRadio` stream (`0x94 0xC3`) on `addr`, rejecting
/// idle proxy wrappers (such as `meshzerod` when no LoRa radio is running) that accept
/// TCP `:4403` and immediately close with `EOF`.
fn meshtastic_stream_alive_at(addr: &str) -> bool {
    let Ok(sock) = addr.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&sock, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    if stream.write_all(&encode_heartbeat()).is_err() {
        return false;
    }
    let mut magic = [0u8; 2];
    stream.read_exact(&mut magic).is_ok() && magic == [0x94, 0xC3]
}

fn meshtastic_radio_live() -> bool {
    if spidev_nfc_present() && usb_serial_nodes().is_empty() {
        return false;
    }
    // The service would end the connection of that client for ours.
    port_has_client(4403) || meshtastic_stream_alive_at("127.0.0.1:4403")
}

fn cap_kind_name(kind: &CapKind) -> &'static str {
    match kind {
        CapKind::Lora1262 { .. } => "Cap LoRa-1262",
        CapKind::Lora868Legacy { .. } => "Cap LoRa868 (legacy)",
        CapKind::Cc1101Nfc { .. } => "Cap CC1101 + NFC",
        CapKind::None => "No Cap detected",
    }
}

fn any_wireless_adapter_present() -> bool {
    if Path::new("/sys/class/net/wlan0").exists() {
        return true;
    }
    std::fs::read_dir("/sys/class/net")
        .ok()
        .is_some_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().join("wireless").exists())
        })
}

fn no_wifi() -> PreflightCheck {
    PreflightCheck::blocked(
        "Wireless adapter (wlan0)",
        "No Wi-Fi adapter found",
        "Enable Wi-Fi or attach USB adapter",
    )
}

fn no_gps_on_cc1101() -> PreflightCheck {
    PreflightCheck::blocked(
        GPS_CAP,
        "Cap CC1101 + NFC (no GPS)",
        "Power off & attach LoRa-1262 Cap",
    )
}

/// `gpsd` keeps a configured device in its list after the device is unplugged.
fn gps_device_present(dev: &str) -> bool {
    !dev.starts_with("/dev/") || sysfs_root().join(dev.trim_start_matches('/')).exists()
}

fn is_header_uart(dev: &str) -> bool {
    dev == UART_DEV || std::fs::canonicalize(dev).is_ok_and(|p| p == Path::new(UART_DEV))
}

/// Checks the GNSS receiver and hands over the session that did it. The rail stays on between
/// the check and the caller's use: a receiver that loses power for a moment starts again without
/// a fix. The session is `None` when the check fails, and in mock mode.
pub fn open_gnss(app: &str, hw: ExpectedHardware) -> (PreflightCheck, Option<CapSession>) {
    open_gnss_until(app, hw, None)
}

pub(crate) fn open_gnss_until(
    app: &str,
    hw: ExpectedHardware,
    stop: Option<&AtomicBool>,
) -> (PreflightCheck, Option<CapSession>) {
    if let Some(raw) = mock_preflight_env() {
        return (mock_preflight(hw, &raw), None);
    }
    let wardrive = matches!(hw, ExpectedHardware::WardriveGnss);
    if wardrive && !any_wireless_adapter_present() {
        return (no_wifi(), None);
    }
    let mut result = open_gnss_at(app, hw, &gpsd_addr(), stop);
    result.0.wifi_ready = wardrive;
    result
}

fn open_gnss_at(
    app: &str,
    hw: ExpectedHardware,
    addr: &str,
    stop: Option<&AtomicBool>,
) -> (PreflightCheck, Option<CapSession>) {
    let mut session = match CapSession::acquire_gnss_until(app, stop) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::Interrupted => {
            return (PreflightCheck::checking(hw), None);
        }
        Err(e) => return (gnss_lock_error(hw, &e), None),
    };
    match check_gnss(&mut session, hw, addr, stop) {
        Ok(check) => (check, Some(session)),
        Err(check) => (check, None),
    }
}

fn gnss_lock_error(hw: ExpectedHardware, err: &std::io::Error) -> PreflightCheck {
    if err.kind() != ErrorKind::WouldBlock {
        return PreflightCheck::failed(GPS_CAP, err);
    }
    let lock = lock_status();
    if lock
        .owner
        .as_ref()
        .is_some_and(|o| o.cap.contains("cc1101") || o.cap.contains("nfc"))
    {
        return no_gps_on_cc1101();
    }
    let holder = lock
        .owner
        .as_ref()
        .map(|o| o.summary())
        .or(lock.holder)
        .unwrap_or_else(|| "another Cap app".into());
    PreflightCheck::blocked(
        format!("Exclusive access to {}", hw.label()),
        format!("Busy: {holder}"),
        "Close the other Cap app & retry",
    )
}

fn check_gnss(
    session: &mut CapSession,
    hw: ExpectedHardware,
    addr: &str,
    stop: Option<&AtomicBool>,
) -> Result<PreflightCheck, PreflightCheck> {
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return Err(PreflightCheck::checking(hw));
    }
    let ask_gpsd = |session: &CapSession| {
        session.mark_uses_gpsd();
        gpsd_devices_at(addr, stop).map(|mut devs| {
            devs.retain(|d| gps_device_present(d));
            devs
        })
    };
    let ready = |detected: &str| PreflightCheck {
        detected: detected.into(),
        ..PreflightCheck::ok(hw)
    };

    if !usb_serial_nodes().is_empty()
        && ask_gpsd(session).is_some_and(|devs| devs.iter().any(|d| !is_header_uart(d)))
    {
        return Ok(ready("External USB GPS ready"));
    }
    let mock = mock_from_env();
    if spidev_nfc_present() && mock.is_none() {
        return Err(no_gps_on_cc1101());
    }

    let uart = read_uart();
    let probe = run_probe_in(
        session,
        ProbeOptions {
            mock,
            hold_ms: 0,
            verify_lna: false,
            skip_nmea: !uart.live,
            fast_classify: true,
        },
        stop,
    )
    .map_err(|e| PreflightCheck::failed(GPS_CAP, &e))?;
    match probe.detected {
        CapKind::Cc1101Nfc { .. } => return Err(no_gps_on_cc1101()),
        CapKind::None => {
            return Err(PreflightCheck::blocked(
                GPS_CAP,
                "No GPS Cap detected",
                POWER_OFF_FIRST,
            ))
        }
        CapKind::Lora1262 { .. } | CapKind::Lora868Legacy { .. } => {}
    }

    if !uart.live {
        return Err(if uart.configured {
            PreflightCheck::blocked(
                "14-pin GPS serial (/dev/ttyS0)",
                "14P Cap UART awaits reboot",
                "Reboot to activate /dev/ttyS0",
            )
        } else {
            PreflightCheck::blocked(
                "14-pin GPS serial port enabled",
                "14P Cap UART is OFF",
                "Enable 14P Cap UART in Settings -> HW",
            )
        });
    }
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return Err(PreflightCheck::checking(hw));
    }

    match ask_gpsd(session) {
        Some(devs) if !devs.is_empty() => Ok(ready("Cap LoRa-1262 (GPS) ready")),
        Some(_) => Err(PreflightCheck::blocked(
            "gpsd reads /dev/ttyS0",
            "gpsd has no GPS device",
            "Set DEVICES in /etc/default/gpsd",
        )),
        None if gpsd_bin().is_none() => Err(PreflightCheck::blocked(
            GPSD_SERVICE,
            "gpsd package is not installed",
            "Install with: sudo apt install gpsd",
        )),
        None => Err(PreflightCheck::blocked(
            GPSD_SERVICE,
            "gpsd does not answer",
            "Run: sudo systemctl start gpsd.socket",
        )),
    }
}

fn cc1101_uart_conflict() -> PreflightCheck {
    PreflightCheck::blocked(
        "14P Cap UART OFF (GPIO14 RF switch)",
        "14P Cap UART is ON (pin conflict)",
        "Turn OFF 14P Cap UART in Settings",
    )
}

fn mock_preflight_env() -> Option<String> {
    std::env::var("CZ_MOCK_PREFLIGHT")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// The checks that read state only: no rail, no overlay, no traffic to the Cap. `None` means
/// that nothing speaks against opening the Cap.
pub fn passive_preflight(hw: ExpectedHardware) -> Option<PreflightCheck> {
    // Each read of a rail takes seconds on a blocked bus.
    if let Err(fault) = check_bus() {
        return Some(PreflightCheck::bus_conflict(fault));
    }
    let rails = read_rails();
    if rails.ext_usb_gpio_fun == Some(true)
        && matches!(
            hw,
            ExpectedHardware::Cc1101Nfc
                | ExpectedHardware::Cc1101Subghz
                | ExpectedHardware::Lora1262
        )
    {
        return Some(PreflightCheck::blocked(
            "USB-C port set to Host mode",
            "USB-C Mux is set to OTG",
            "Set USB-C Host in Settings -> HW",
        ));
    }

    let lock = lock_status();
    if lock.locked {
        let is_self = lock
            .owner
            .as_ref()
            .is_some_and(|o| o.pid == std::process::id());
        if !is_self {
            let holder = lock
                .owner
                .as_ref()
                .map(|o| o.summary())
                .or(lock.holder)
                .unwrap_or_else(|| "another Cap app".into());
            let is_mesh = lock
                .owner
                .as_ref()
                .map_or(holder.as_str(), |o| o.app.as_str())
                .to_ascii_lowercase()
                .contains("mesh");
            let can_pause_mesh = is_mesh && matches!(hw, ExpectedHardware::Lora1262);
            return Some(PreflightCheck {
                can_pause_mesh,
                ..PreflightCheck::blocked(
                    format!("Exclusive access to {}", hw.label()),
                    format!("Busy: {holder}"),
                    if can_pause_mesh {
                        "Pause Meshtastic to inspect raw RF"
                    } else {
                        "Close the other Cap app & retry"
                    },
                )
            });
        }
    }

    if matches!(hw, ExpectedHardware::Lora1262) && meshtastic_radio_live() {
        return Some(PreflightCheck {
            can_pause_mesh: true,
            ..PreflightCheck::blocked(
                "Exclusive access to Cap LoRa-1262",
                "Radio held by meshtasticd",
                "Pause Meshtastic to inspect raw RF",
            )
        });
    }
    if matches!(hw, ExpectedHardware::Cc1101Subghz) && spidev_nfc_present() && read_uart().live {
        return Some(cc1101_uart_conflict());
    }
    None
}

/// One complete check. For the GNSS receiver, `open_gnss` also keeps the session it used.
pub fn check_preflight(hw: ExpectedHardware, mock: bool) -> PreflightCheck {
    check_preflight_until(hw, mock, None)
}

/// A check that ends early once `stop` is set. Its answer is then only `checking`.
pub fn check_preflight_until(
    hw: ExpectedHardware,
    mock: bool,
    stop: Option<&AtomicBool>,
) -> PreflightCheck {
    if let Some(raw) = mock_preflight_env() {
        return mock_preflight(hw, &raw);
    }
    let check = full_check(hw, mock, stop);
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return PreflightCheck::checking(hw);
    }
    check
}

fn full_check(hw: ExpectedHardware, mock: bool, stop: Option<&AtomicBool>) -> PreflightCheck {
    if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
        return PreflightCheck::checking(hw);
    }
    if mock {
        return PreflightCheck::ok(hw);
    }

    if matches!(hw, ExpectedHardware::WifiBle) {
        if any_wireless_adapter_present() {
            return PreflightCheck::ok(hw);
        }
        return no_wifi();
    }

    if matches!(hw, ExpectedHardware::MeshtasticDaemon) {
        return check_mesh_waterfall(stop);
    }

    if matches!(
        hw,
        ExpectedHardware::GnssUart | ExpectedHardware::WardriveGnss
    ) {
        return open_gnss_until("cz-cap", hw, stop).0;
    }

    if let Some(blocked) = passive_preflight(hw) {
        return blocked;
    }

    let uart = read_uart();
    let opts = ProbeOptions {
        mock: mock_from_env(),
        hold_ms: 0,
        verify_lna: false,
        skip_nmea: !uart.live,
        fast_classify: true,
    };
    match run_probe_until(opts, stop) {
        Ok(report) => match (hw, &report.detected) {
            (
                ExpectedHardware::Cc1101Nfc,
                CapKind::Cc1101Nfc {
                    nfc_spidev_ready,
                    st25_identity,
                    ..
                },
            ) => {
                if !nfc_spidev_ready || st25_identity.is_none() {
                    PreflightCheck::blocked(
                        "ST25R3916 NFC on /dev/spidev0.2",
                        "NFC chip did not respond",
                        RESEAT,
                    )
                } else {
                    PreflightCheck::ok(hw)
                }
            }
            (ExpectedHardware::Cc1101Subghz, CapKind::Cc1101Nfc { cc1101_version, .. }) => {
                if *cc1101_version == 0 {
                    PreflightCheck::blocked(
                        "CC1101 radio on /dev/spidev0.1",
                        "CC1101 did not respond",
                        RESEAT,
                    )
                } else if uart.live {
                    cc1101_uart_conflict()
                } else {
                    PreflightCheck::ok(hw)
                }
            }
            (
                ExpectedHardware::Lora1262,
                CapKind::Lora1262 { .. } | CapKind::Lora868Legacy { .. },
            ) => PreflightCheck::ok(hw),
            (_, CapKind::None) => PreflightCheck::blocked(
                format!("{} on 14-pin port", hw.label()),
                "No Cap detected",
                POWER_OFF_FIRST,
            ),
            (_, other) => PreflightCheck::blocked(
                format!("{} on 14-pin port", hw.label()),
                format!("{} attached", cap_kind_name(other)),
                "Power off, swap 14-pin Cap & retry",
            ),
        },
        Err(e) => PreflightCheck::failed(format!("{} on 14-pin port", hw.label()), &e),
    }
}

fn mesh_setup_needed(installed: bool, configured: bool, usb_node: bool) -> bool {
    !installed || (!configured && !usb_node)
}

/// 4-step asynchronous preflight waterfall for `cz-mesh`:
/// 1. Fast-path active `127.0.0.1:4403` daemon without touching SPI/I2C.
/// 2. Probe 14-pin Cap (`cz-cap`) + USB serial nodes.
/// 3. Check `meshtasticd` binary presence and its Cap config (`SetupNeeded` if missing).
/// 4. Report `ServiceStopped` when LoRa hardware + binary exist while `:4403` is inactive.
fn check_mesh_waterfall(stop: Option<&AtomicBool>) -> PreflightCheck {
    // Active daemon fast-path (verifies live FromRadio 0x94 0xC3 stream).
    if meshtastic_radio_live() {
        return PreflightCheck::ok(ExpectedHardware::MeshtasticDaemon);
    }

    // Physical hardware check (USB serial node or 14-pin LoRa Cap).
    let usb_nodes = usb_serial_nodes();
    let hw_label = if let Some(usb) = usb_nodes.first() {
        format!("USB Mesh node ({usb})")
    } else {
        if let Err(fault) = check_bus() {
            return PreflightCheck {
                mesh_stage: MeshStage0::NoHardware,
                ..PreflightCheck::bus_conflict(fault)
            };
        }
        if read_rails().ext_usb_gpio_fun == Some(true) {
            return PreflightCheck {
                mesh_stage: MeshStage0::NoHardware,
                ..PreflightCheck::blocked(
                    "USB-C port set to Host mode",
                    "USB-C Mux is set to OTG",
                    "Set USB-C Host in Settings -> HW",
                )
            };
        }
        let lock = lock_status();
        if lock.locked {
            let holder = lock
                .owner
                .as_ref()
                .map(|o| o.summary())
                .or(lock.holder)
                .unwrap_or_else(|| "another Cap app".into());
            return PreflightCheck {
                mesh_stage: MeshStage0::NoHardware,
                ..PreflightCheck::blocked(
                    "Cap LoRa-1262 (or USB node)",
                    format!("Radio busy: {holder}"),
                    "Close the other Cap app & retry",
                )
            };
        }
        let opts = ProbeOptions {
            mock: mock_from_env(),
            hold_ms: 0,
            verify_lna: false,
            skip_nmea: !read_uart().live,
            fast_classify: true,
        };
        match run_probe_until(opts, stop) {
            Ok(rep) => match rep.detected {
                CapKind::Lora1262 { .. } => "Cap LoRa-1262 detected".into(),
                CapKind::Lora868Legacy { .. } => "Cap LoRa868 (legacy) detected".into(),
                CapKind::Cc1101Nfc { .. } => {
                    return PreflightCheck {
                        mesh_stage: MeshStage0::WrongHardware,
                        ..PreflightCheck::blocked(
                            "Cap LoRa-1262 (or USB node)",
                            "Cap CC1101 + NFC",
                            "Power off, attach LoRa Cap or USB node",
                        )
                    };
                }
                CapKind::None => {
                    return PreflightCheck {
                        mesh_stage: MeshStage0::NoHardware,
                        ..PreflightCheck::blocked(
                            "Cap LoRa-1262 (or USB node)",
                            "No LoRa Cap or USB node detected",
                            CAP_OR_USB_NODE,
                        )
                    };
                }
            },
            Err(e) => {
                return PreflightCheck {
                    mesh_stage: MeshStage0::NoHardware,
                    ..PreflightCheck::failed("Cap LoRa-1262 (or USB node)", &e)
                };
            }
        }
    };

    // For the Cap, the config of `cz-cap setup` counts too: without it the service does not know
    // the radio.
    if mesh_setup_needed(
        meshtasticd_bin().is_some(),
        meshtasticd_configured(),
        !usb_nodes.is_empty(),
    ) {
        let online_ready = !cz_hub::posture::passive_enabled() && network_online();
        return PreflightCheck {
            mesh_stage: MeshStage0::SetupNeeded,
            online_ready,
            ..PreflightCheck::blocked(
                hw_label,
                if online_ready {
                    "Ready to install over Wi-Fi"
                } else {
                    "Connect Wi-Fi & disable Passive first"
                },
                "sudo cz-cap setup meshtastic",
            )
        };
    }

    // Hardware + binary present, service inactive.
    PreflightCheck {
        mesh_stage: MeshStage0::ServiceStopped,
        online_ready: !cz_hub::posture::passive_enabled(),
        ..PreflightCheck::blocked(
            hw_label,
            "meshtasticd service is stopped",
            "Attach the RP-SMA antenna first",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_check_gives_the_cap_back() {
        let _g = crate::ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cz-cap-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for led in ["ext_5v_out", "ext_usb_gpio_fun"] {
            let led = dir.join("sys/class/leds").join(led);
            std::fs::create_dir_all(&led).unwrap();
            std::fs::write(led.join("brightness"), "0").unwrap();
        }
        let rail = dir.join("sys/class/leds/ext_5v_out/brightness");
        std::env::remove_var("CZ_MOCK_CAP");
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", dir.join("cz-cap.lock"));

        let hw = ExpectedHardware::Cc1101Subghz;
        // Stopped while the rail comes up: the flag goes up when the check has turned it on.
        let stop = AtomicBool::new(false);
        let check = std::thread::scope(|s| {
            s.spawn(|| {
                let start = std::time::Instant::now();
                while start.elapsed().as_secs() < 5 {
                    if std::fs::read_to_string(&rail).is_ok_and(|v| v.trim() == "1") {
                        break;
                    }
                }
                stop.store(true, Ordering::Release);
            });
            check_preflight_until(hw, false, Some(&stop))
        });
        let (value, locked) = (
            std::fs::read_to_string(&rail).unwrap(),
            crate::lock_status().locked,
        );
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(check.detected, PreflightCheck::checking(hw).detected);
        assert_eq!(value.trim(), "0", "the rail stayed on");
        assert!(!locked, "the lock stayed");
    }

    #[test]
    fn mock_preflight_variants_return_plain_english() {
        let wrong = mock_preflight(ExpectedHardware::Cc1101Nfc, "wrong-cap");
        assert!(!wrong.ready);
        assert!(wrong.detected.contains("Cap LoRa-1262"));

        let gps_wrong = mock_preflight(ExpectedHardware::GnssUart, "wrong-cap");
        assert!(!gps_wrong.ready);
        assert_eq!(gps_wrong.detected, "Cap CC1101 + NFC (no GPS)");

        let wd_wrong = mock_preflight(ExpectedHardware::WardriveGnss, "wrong-cap");
        assert!(!wd_wrong.ready);
        assert!(wd_wrong.wifi_ready);
        assert_eq!(wd_wrong.detected, "Cap CC1101 + NFC (no GPS)");

        let sub_uart = mock_preflight(ExpectedHardware::Cc1101Subghz, "uart-conflict");
        assert!(!sub_uart.ready);
        assert!(sub_uart.detected.contains("14P Cap UART is ON"));

        let busy = mock_preflight(ExpectedHardware::Lora1262, "lock-busy");
        assert!(!busy.ready);
        assert!(busy.can_pause_mesh);

        let uart = mock_preflight(ExpectedHardware::GnssUart, "uart-off");
        assert!(!uart.ready);
        assert!(uart.fix_hint.contains("14P Cap UART"));

        let ok = mock_preflight(ExpectedHardware::Cc1101Nfc, "ready");
        assert!(ok.ready);

        let mesh_wrong = mock_preflight(ExpectedHardware::MeshtasticDaemon, "wrong-cap");
        assert_eq!(mesh_wrong.mesh_stage, MeshStage0::WrongHardware);
        assert_eq!(mesh_wrong.detected, "Cap CC1101 + NFC");

        let mesh_setup = mock_preflight(ExpectedHardware::MeshtasticDaemon, "setup-needed");
        assert_eq!(mesh_setup.mesh_stage, MeshStage0::SetupNeeded);
        assert!(mesh_setup.online_ready);
        assert_eq!(mesh_setup.fix_hint, "sudo cz-cap setup meshtastic");

        let mesh_stopped = mock_preflight(ExpectedHardware::MeshtasticDaemon, "service-stopped");
        assert_eq!(mesh_stopped.mesh_stage, MeshStage0::ServiceStopped);
    }

    #[test]
    fn mesh_setup_is_needed_without_the_service_or_the_cap_config() {
        assert!(mesh_setup_needed(false, false, false));
        assert!(mesh_setup_needed(false, true, true));
        assert!(mesh_setup_needed(true, false, false));
        assert!(
            !mesh_setup_needed(true, false, true),
            "a USB node has no Cap"
        );
        assert!(!mesh_setup_needed(true, true, false));
    }

    #[test]
    fn parses_gpsd_devices_response_empty_and_populated() {
        use std::net::TcpListener;
        use std::thread;

        assert_eq!(
            parse_gpsd_devices_line(r#"{"class":"VERSION","release":"3.27.5"}"#),
            None
        );
        assert_eq!(
            parse_gpsd_devices_line(r#"{"class":"DEVICES","devices":[]}"#),
            Some(Vec::<String>::new())
        );
        assert_eq!(
            parse_gpsd_devices_line(
                r#"{"class":"DEVICES","devices":[{"class":"DEVICE","path":"/dev/ttyS0","driver":"CASIC"}]}"#
            ),
            Some(vec!["/dev/ttyS0".to_string()])
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let t = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 10];
            let _ = conn.read_exact(&mut req);
            conn.write_all(
                b"{\"class\":\"VERSION\",\"release\":\"3.28\"}\r\n{\"class\":\"DEVICES\",\"devices\":[{\"class\":\"DEVICE\",\"path\":\"/dev/ttyACM0\"}]}\r\n",
            )
            .unwrap();
        });
        assert_eq!(
            gpsd_devices_at(&addr, None),
            Some(vec!["/dev/ttyACM0".to_string()])
        );
        t.join().unwrap();
    }

    #[test]
    fn meshtastic_stream_probe_rejects_eof_proxy_and_accepts_framed_from_radio() {
        use std::net::TcpListener;
        use std::thread;

        // Dead proxy (accept + immediate EOF, like meshzerod without a radio).
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead.local_addr().unwrap().to_string();
        let t1 = thread::spawn(move || {
            let (_conn, _) = dead.accept().unwrap();
        });
        assert!(!meshtastic_stream_alive_at(&dead_addr));
        t1.join().unwrap();

        // Live FromRadio responder (0x94 0xC3 magic header).
        let live = TcpListener::bind("127.0.0.1:0").unwrap();
        let live_addr = live.local_addr().unwrap().to_string();
        let t2 = thread::spawn(move || {
            let (mut conn, _) = live.accept().unwrap();
            let mut req = [0u8; 6];
            conn.read_exact(&mut req).unwrap();
            assert_eq!(req, [0x94, 0xC3, 0, 2, 0x3A, 0], "a request for the config takes texts");
            conn.write_all(&[0x94, 0xC3, 0x00, 0x02, 0x08, 0x01])
                .unwrap();
        });
        assert!(meshtastic_stream_alive_at(&live_addr));
        t2.join().unwrap();
    }

    #[test]
    fn passive_preflight_ignores_own_lock_and_does_not_misidentify_other_apps_as_mesh() {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::fd::AsRawFd;

        let _g = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cz-preflight-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/class/leds/ext_5v_out")).unwrap();
        std::fs::create_dir_all(dir.join("sys/class/leds/ext_usb_gpio_fun")).unwrap();
        std::fs::write(dir.join("sys/class/leds/ext_5v_out/brightness"), "0").unwrap();
        std::fs::write(dir.join("sys/class/leds/ext_usb_gpio_fun/brightness"), "0").unwrap();
        let lock_path = dir.join("cz-cap.lock");
        std::env::set_var("CZ_CAP_SYSFS_ROOT", &dir);
        std::env::set_var("CZ_CAP_LOCK", &lock_path);

        let own = crate::CapLock::acquire("cz-loramon").unwrap();
        let own_chk = passive_preflight(ExpectedHardware::Lora1262);
        assert!(
            own_chk.as_ref().is_none_or(|c| !c.detected.starts_with("Busy:")),
            "own CapLock must not report busy: {own_chk:?}"
        );
        drop(own);

        let mut foreign = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&lock_path)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(foreign.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        writeln!(
            foreign,
            "{{\"pid\":999999,\"app\":\"cz-loramon\",\"cap\":\"lora1262\",\"ts\":1}}"
        )
        .unwrap();
        foreign.flush().unwrap();
        let chk = passive_preflight(ExpectedHardware::Lora1262).expect("blocked by foreign lock");
        assert!(!chk.can_pause_mesh, "{chk:?}");
        assert!(chk.detected.contains("cz-loramon"), "{}", chk.detected);
        assert_eq!(chk.fix_hint, "Close the other Cap app & retry");

        foreign.set_len(0).unwrap();
        writeln!(
            foreign,
            "{{\"pid\":999999,\"app\":\"meshtasticd\",\"cap\":\"lora1262\",\"ts\":1}}"
        )
        .unwrap();
        foreign.flush().unwrap();
        let mesh_chk = passive_preflight(ExpectedHardware::Lora1262).expect("blocked by mesh lock");
        assert!(mesh_chk.can_pause_mesh, "{mesh_chk:?}");
        assert_eq!(mesh_chk.fix_hint, "Pause Meshtastic to inspect raw RF");

        unsafe {
            libc::flock(foreign.as_raw_fd(), libc::LOCK_UN);
        }
        drop(foreign);
        std::env::remove_var("CZ_CAP_SYSFS_ROOT");
        std::env::remove_var("CZ_CAP_LOCK");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
