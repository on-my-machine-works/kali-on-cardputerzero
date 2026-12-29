use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::io::I2cDev;
use crate::pi4ioe::{is_valid_chip_id, ExpanderRegs, Pi4ioe};
use crate::pins::{I2C_BUS, LED_EXT_5V, PI4IOE_ADDR};
use cz_hub::posture::passive_enabled;

use crate::bus::check_bus;
use crate::lcd::check_lcd;
use crate::power::rail_on;
use crate::sysfs::{lock_status, power_off_header, read_rails, sysfs_root, CapLock};

pub const MESHTASTIC_CONFIG_PATH: &str =
    "/etc/meshtasticd/config.d/cardputerzero-cap-lora1262.yaml";
pub const MESHTASTIC_DROPIN_PATH: &str = "/etc/systemd/system/meshtasticd.service.d/cz-cap.conf";
pub const MESHTASTIC_KEYRING_PATH: &str = "/etc/apt/keyrings/meshtastic.gpg";
pub const MESHTASTIC_LIST_PATH: &str = "/etc/apt/sources.list.d/meshtastic.list";

const OBS_SUITES: &[&str] = &["Debian_13", "Debian_12"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonSetupState {
    pub installed: bool,
    pub bin_path: Option<String>,
    pub service_active: bool,
    pub service_enabled: bool,
    pub config_present: bool,
    pub dropin_present: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageSetupState {
    pub installed: bool,
    pub bin_path: Option<String>,
    pub service_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HcxSetupState {
    pub installed: bool,
    pub hcxdumptool_path: Option<String>,
    pub hcxnmealog_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupPackages {
    pub meshtasticd: DaemonSetupState,
    pub gpsd: PackageSetupState,
    pub hcxdumptool: HcxSetupState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupCheckReport {
    pub ok: bool,
    pub passive: bool,
    pub network_online: bool,
    pub ready_to_install: bool,
    pub usb_serial_nodes: Vec<String>,
    pub packages: SetupPackages,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoraPowerReport {
    pub ok: bool,
    pub ext_5v_out: Option<bool>,
    pub usb_mux_otg: bool,
    pub expander_found: bool,
    pub p0_enabled: bool,
    pub legacy_no_expander: bool,
    pub regs: Option<ExpanderRegs>,
    pub message: String,
}

fn find_bin(candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

pub fn meshtasticd_bin() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("CZ_MESHTASTICD_BIN") {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "none" {
            return None;
        }
        let p = PathBuf::from(trimmed);
        return p.is_file().then_some(p);
    }
    find_bin(&[
        "/usr/sbin/meshtasticd",
        "/usr/bin/meshtasticd",
        "/usr/local/bin/meshtasticd",
    ])
}

/// Whether `cz-cap setup meshtastic` wrote the radio config and the power hook.
pub fn meshtasticd_configured() -> bool {
    Path::new(MESHTASTIC_CONFIG_PATH).is_file() && Path::new(MESHTASTIC_DROPIN_PATH).is_file()
}

pub fn gpsd_bin() -> Option<PathBuf> {
    find_bin(&["/usr/sbin/gpsd", "/usr/bin/gpsd"])
}

pub fn hcxdumptool_bins() -> (Option<PathBuf>, Option<PathBuf>) {
    (
        find_bin(&["/usr/bin/hcxdumptool", "/usr/sbin/hcxdumptool"]),
        find_bin(&["/usr/bin/hcxnmealog", "/usr/sbin/hcxnmealog"]),
    )
}

pub fn usb_serial_nodes() -> Vec<String> {
    let dev_dir = if std::env::var_os("CZ_CAP_SYSFS_ROOT").is_some_and(|s| !s.is_empty()) {
        sysfs_root().join("dev")
    } else {
        PathBuf::from("/dev")
    };
    let Ok(entries) = fs::read_dir(&dev_dir) else {
        return Vec::new();
    };
    let mut nodes: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("ttyACM") || name.starts_with("ttyUSB") {
                Some(format!("/dev/{name}"))
            } else {
                None
            }
        })
        .collect();
    nodes.sort();
    nodes
}

fn iface_has_carrier(iface: &str) -> bool {
    if iface.is_empty() || iface == "lo" {
        return false;
    }
    let base = Path::new("/sys/class/net").join(iface);
    let oper = fs::read_to_string(base.join("operstate"))
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if oper == "up" {
        return true;
    }
    if oper == "unknown" {
        return fs::read_to_string(base.join("carrier"))
            .ok()
            .is_some_and(|c| c.trim() == "1");
    }
    false
}

pub fn network_online() -> bool {
    if let Ok(v) = std::env::var("CZ_NETWORK_ONLINE") {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
    }
    if let Ok(routes) = fs::read_to_string("/proc/net/route") {
        for line in routes.lines().skip(1) {
            let mut cols = line.split_whitespace();
            let Some(iface) = cols.next() else {
                continue;
            };
            let Some(dest) = cols.next() else {
                continue;
            };
            if dest == "00000000" && iface_has_carrier(iface) {
                return true;
            }
        }
    }
    if let Ok(routes6) = fs::read_to_string("/proc/net/ipv6_route") {
        for line in routes6.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 10
                && cols[0] == "00000000000000000000000000000000"
                && cols[1] == "00"
                && iface_has_carrier(cols[9])
            {
                return true;
            }
        }
    }
    false
}

fn systemd_is(action: &str, unit: &str) -> bool {
    Command::new("/usr/bin/systemctl")
        .args([action, "--quiet", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn collect_setup_check() -> SetupCheckReport {
    let passive = passive_enabled();
    let online = network_online();
    let mesh_bin = meshtasticd_bin();
    let gps_bin = gpsd_bin();
    let (hcx_dump, hcx_nmea) = hcxdumptool_bins();

    SetupCheckReport {
        ok: true,
        passive,
        network_online: online,
        ready_to_install: !passive && online,
        usb_serial_nodes: usb_serial_nodes(),
        packages: SetupPackages {
            meshtasticd: DaemonSetupState {
                installed: mesh_bin.is_some(),
                bin_path: mesh_bin.map(|p| p.display().to_string()),
                service_active: systemd_is("is-active", "meshtasticd.service"),
                service_enabled: systemd_is("is-enabled", "meshtasticd.service"),
                config_present: Path::new(MESHTASTIC_CONFIG_PATH).is_file(),
                dropin_present: Path::new(MESHTASTIC_DROPIN_PATH).is_file(),
            },
            gpsd: PackageSetupState {
                installed: gps_bin.is_some(),
                bin_path: gps_bin.map(|p| p.display().to_string()),
                service_active: systemd_is("is-active", "gpsd.service")
                    || systemd_is("is-active", "gpsd.socket"),
            },
            hcxdumptool: HcxSetupState {
                installed: hcx_dump.is_some() && hcx_nmea.is_some(),
                hcxdumptool_path: hcx_dump.map(|p| p.display().to_string()),
                hcxnmealog_path: hcx_nmea.map(|p| p.display().to_string()),
            },
        },
    }
}

/// Idempotent power & LNA setup for systemd `ExecStartPre=+/usr/bin/cz-cap lora-power-on`.
/// Leaves `ext_5v_out=1` active and drives ONLY bit `P0` high on `0x43` (`PI4IOE5V6408`).
/// Safe under root (`uid 0`), service accounts without `/run/user/<uid>` (`User=meshtasticd`),
/// and interactive `kali` (`uid 1000`) sessions without creating root-owned files in `/run/user/1000`.
pub fn lora_power_on() -> Result<LoraPowerReport, String> {
    if passive_enabled() {
        return Err("refused: Passive mode is active".into());
    }
    let lk = lock_status();
    if lk.locked {
        let who = lk.holder.unwrap_or_else(|| lk.path.display().to_string());
        return Err(format!("cz-cap.lock busy: {who}"));
    }
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    let own_rt = PathBuf::from(format!("/run/user/{uid}"));
    let _lock = if std::env::var_os("CZ_CAP_LOCK").is_some() || (uid != 0 && own_rt.is_dir()) {
        Some(CapLock::acquire_with_cap("cz-cap", "lora-power-on").map_err(|e| e.to_string())?)
    } else {
        None
    };
    check_bus().map_err(|e| e.to_string())?;
    let before = read_rails();
    let usb_mux_otg = before.ext_usb_gpio_fun == Some(true);
    if before.ext_5v_out == Some(false) {
        rail_on(&sysfs_root().join(LED_EXT_5V)).map_err(|e| format!("enable ext_5v_out: {e}"))?;
        thread::sleep(Duration::from_millis(35));
        if let Err(fault) = check_bus() {
            let _ = power_off_header();
            return Err(fault.to_string());
        }
        check_lcd();
    }
    let after = read_rails();

    if let Ok(dev) = I2cDev::open(I2C_BUS, PI4IOE_ADDR) {
        let mut exp = Pi4ioe::new(dev);
        if let Ok(st) = exp.read_state() {
            if is_valid_chip_id(st.chip_id) {
                exp.enable_lora_rf_path()
                    .map_err(|e| format!("0x43 P0 enable failed: {e}"))?;
                let regs = exp
                    .read_state()
                    .map_err(|e| format!("0x43 readback failed: {e}"))?;
                let p0_ok = (regs.io_dir & 0x01) == 0x01
                    && (regs.out_hiz & 0x01) == 0x00
                    && (regs.out_state & 0x01) == 0x01;
                return Ok(LoraPowerReport {
                    ok: p0_ok,
                    ext_5v_out: after.ext_5v_out,
                    usb_mux_otg,
                    expander_found: true,
                    p0_enabled: p0_ok,
                    legacy_no_expander: false,
                    regs: Some(regs),
                    message: "ext_5v_out=1 and PI4IOE 0x43 P0=1 LNA enabled".into(),
                });
            }
        }
    }

    Ok(LoraPowerReport {
        ok: true,
        ext_5v_out: after.ext_5v_out,
        usb_mux_otg,
        expander_found: false,
        p0_enabled: false,
        legacy_no_expander: true,
        regs: None,
        message: "ext_5v_out=1 enabled (0x43 expander absent / legacy mode)".into(),
    })
}

/// Official CardputerZero + Cap LoRa-1262 `meshtasticd` hardware configuration snippet.
/// Matches `cardputerzero-v5-overlay.dts` (`&spi0` CS1=`/dev/spidev0.1`), M5's Cap LoRa-1262
/// 3.0 V DIO3 TCXO spec, and `wlan0` MAC identity (CardputerZero has no `eth0`).
/// `/dev/ttyS0` is intentionally left with `gpsd.service` so `cz-mesh`, `cz-timesync`, and
/// `cz-wardrive` can share GNSS without serial port contention.
pub fn cardputerzero_meshtastic_yaml() -> &'static str {
    "\
# CardputerZero + M5Stack Cap LoRa-1262 (SX1262 on /dev/spidev0.1)
# Managed by `sudo cz-cap setup meshtastic`.
# EXT 5V rail + PI4IOE5V6408 (0x43) P0 LNA enable are asserted via systemd ExecStartPre.
Lora:
  Module: sx1262
  spidev: spidev0.1
  gpiochip: 0
  # CS1 (GPIO7) is kernel-driven by spi-bcm2835 on /dev/spidev0.1
  IRQ: 23
  Busy: 22
  Reset: 26
  DIO2_AS_RF_SWITCH: true
  DIO3_TCXO_VOLTAGE: 3.0
  spiSpeed: 1000000

I2C:
  I2CDevice: /dev/i2c-1

General:
  MaxNodes: 200
  MaxMessageQueue: 100
  MACAddressSource: wlan0
"
}

/// Systemd drop-in ensuring `ext_5v_out=1` and `0x43` `P0=1` are set as root (`+`) before
/// unprivileged `User=meshtasticd` opens SPI, and releasing `ext_5v_out` when stopped.
pub fn cardputerzero_meshtastic_dropin() -> &'static str {
    "\
# Managed by `sudo cz-cap setup meshtastic`
[Unit]
StartLimitIntervalSec=30
StartLimitBurst=5

[Service]
ExecCondition=/bin/sh -c '! grep -q \"^PASSIVE_MODE=on\" /etc/default/cz-stealth 2>/dev/null'
ExecStartPre=+/usr/bin/cz-cap lora-power-on
ExecStopPost=-+/usr/bin/cz-cap release
"
}

fn apt_has_candidate(pkg: &str) -> bool {
    let Ok(out) = Command::new("/usr/bin/apt-cache")
        .args(["policy", pkg])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.lines().any(|line| {
        line.trim()
            .strip_prefix("Candidate:")
            .map(str::trim)
            .is_some_and(|cand| !cand.is_empty() && cand != "(none)")
    })
}

fn write_root_file(path: &Path, content: &[u8], mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid path {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        f.write_all(content)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

fn configure_meshtastic_obs_repo() -> Result<&'static str, String> {
    fs::create_dir_all("/etc/apt/keyrings").map_err(|e| format!("mkdir /etc/apt/keyrings: {e}"))?;
    let mut chosen_suite = None;
    for &suite in OBS_SUITES {
        let key_url = format!(
            "https://download.opensuse.org/repositories/network:/Meshtastic:/beta/{suite}/Release.key"
        );
        let Ok(out) = Command::new("/usr/bin/curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "8",
                "--max-time",
                "20",
                &key_url,
            ])
            .stdin(Stdio::null())
            .output()
        else {
            continue;
        };
        if !out.status.success() || out.stdout.is_empty() {
            continue;
        }
        let mut gpg = Command::new("/usr/bin/gpg")
            .args([
                "--batch",
                "--yes",
                "--dearmor",
                "-o",
                MESHTASTIC_KEYRING_PATH,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn gpg: {e}"))?;
        if let Some(mut stdin) = gpg.stdin.take() {
            let _ = stdin.write_all(&out.stdout);
        }
        let res = gpg
            .wait_with_output()
            .map_err(|e| format!("gpg wait: {e}"))?;
        if res.status.success() && Path::new(MESHTASTIC_KEYRING_PATH).is_file() {
            let _ = fs::set_permissions(MESHTASTIC_KEYRING_PATH, fs::Permissions::from_mode(0o644));
            chosen_suite = Some(suite);
            break;
        }
    }
    let suite = chosen_suite.ok_or_else(|| {
        "could not fetch Meshtastic OpenBuildService GPG key over HTTPS".to_string()
    })?;
    let list_line = format!(
        "deb [arch=arm64 signed-by={MESHTASTIC_KEYRING_PATH}] https://download.opensuse.org/repositories/network:/Meshtastic:/beta/{suite}/ /\n"
    );
    write_root_file(Path::new(MESHTASTIC_LIST_PATH), list_line.as_bytes(), 0o644)?;
    Ok(suite)
}

fn run_checked(prog: &str, args: &[&str], envs: &[(&str, &str)]) -> Result<(), String> {
    let mut cmd = Command::new(prog);
    cmd.args(args);
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    let status = cmd
        .status()
        .map_err(|e| format!("failed to run {prog}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{prog} {} exited with {status}", args.join(" ")))
    }
}

/// Interactive root installer and CardputerZero hardware configurator (`sudo cz-cap setup meshtastic`).
/// Intentionally excluded from NOPASSWD sudoers so APT/repo changes require explicit operator `sudo`.
pub fn setup_meshtastic_root() -> Result<(), String> {
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("root privileges required; run `sudo cz-cap setup meshtastic`".into());
    }
    // The node transmits as soon as it runs.
    if passive_enabled() {
        return Err("Passive is on; turn it off before installing packages".into());
    }
    if !network_online() {
        return Err(
            "network uplink is offline; connect Wi-Fi or USB/Ethernet before running setup".into(),
        );
    }

    if meshtasticd_bin().is_none() {
        if !apt_has_candidate("meshtasticd") {
            eprintln!("[*] Configuring official Meshtastic ARM64 HTTPS APT repository...");
            let suite = configure_meshtastic_obs_repo()?;
            eprintln!("[*] Added Meshtastic OBS repository ({suite}) with GPG keyring.");
        }
        eprintln!("[*] Updating APT metadata and installing meshtasticd...");
        run_checked("/usr/bin/apt-get", &["update"], &[("LC_ALL", "C")])?;
        run_checked(
            "/usr/bin/apt-get",
            &["install", "-y", "meshtasticd"],
            &[("DEBIAN_FRONTEND", "noninteractive"), ("LC_ALL", "C")],
        )?;
    } else {
        eprintln!("[*] meshtasticd binary already installed; refreshing CardputerZero config.");
    }

    write_root_file(
        Path::new(MESHTASTIC_CONFIG_PATH),
        cardputerzero_meshtastic_yaml().as_bytes(),
        0o644,
    )?;
    write_root_file(
        Path::new(MESHTASTIC_DROPIN_PATH),
        cardputerzero_meshtastic_dropin().as_bytes(),
        0o644,
    )?;

    let _ = run_checked("/usr/bin/systemctl", &["daemon-reload"], &[]);
    let _ = run_checked(
        "/usr/bin/systemctl",
        &["disable", "--now", "meshtasticd.service"],
        &[],
    );
    let _ = run_checked(
        "/usr/bin/systemctl",
        &["reset-failed", "meshtasticd.service"],
        &[],
    );

    println!("Configured CardputerZero Cap LoRa-1262 for meshtasticd:");
    println!("  Radio config : {MESHTASTIC_CONFIG_PATH}");
    println!("  Power hook   : {MESHTASTIC_DROPIN_PATH} (0x43 P0=1 LNA enable)");
    println!("  Boot safety  : meshtasticd.service disabled at boot (confirm RP-SMA antenna in Mesh app to start)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_meshtastic_yaml_and_dropin_match_cardputerzero_sx1262_wiring() {
        let yaml = cardputerzero_meshtastic_yaml();
        assert!(yaml.contains("Module: sx1262"));
        assert!(yaml.contains("spidev: spidev0.1"));
        assert!(yaml.contains("gpiochip: 0"));
        assert!(yaml.contains("IRQ: 23"));
        assert!(yaml.contains("Busy: 22"));
        assert!(yaml.contains("Reset: 26"));
        assert!(yaml.contains("DIO2_AS_RF_SWITCH: true"));
        assert!(yaml.contains("DIO3_TCXO_VOLTAGE: 3.0"));
        assert!(yaml.contains("spiSpeed: 1000000"));
        assert!(yaml.contains("MACAddressSource: wlan0"));

        let dropin = cardputerzero_meshtastic_dropin();
        assert!(dropin.contains("ExecCondition=/bin/sh -c"));
        assert!(dropin.contains("ExecStartPre=+/usr/bin/cz-cap lora-power-on"));
        assert!(dropin.contains("ExecStopPost=-+/usr/bin/cz-cap release"));
    }

    #[test]
    fn meshtastic_dropin_condition_and_lora_power_on_refuse_passive() {
        let _g = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("cz-mesh-dropin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let conf = dir.join("cz-stealth");

        let dropin = cardputerzero_meshtastic_dropin();
        let cond = dropin
            .lines()
            .find_map(|l| l.strip_prefix("ExecCondition=/bin/sh -c "))
            .expect("ExecCondition line")
            .trim_matches('\'')
            .replace("/etc/default/cz-stealth", &conf.display().to_string());

        for (body, allowed) in [
            ("STEALTH_MODE=off\nPASSIVE_MODE=off\n", true),
            ("STEALTH_MODE=on\nPASSIVE_MODE=off\n", true),
            ("STEALTH_MODE=on\nPASSIVE_MODE=on\n", false),
        ] {
            fs::write(&conf, body).unwrap();
            let ok = Command::new("/bin/sh")
                .args(["-c", &cond])
                .status()
                .unwrap()
                .success();
            assert_eq!(ok, allowed, "{body}");
        }

        std::env::set_var("CZ_STEALTH", "passive");
        let err = lora_power_on().unwrap_err();
        std::env::remove_var("CZ_STEALTH");
        assert!(err.contains("Passive"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_refuses_non_root_without_side_effects() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let err = setup_meshtastic_root().unwrap_err();
            assert!(err.contains("sudo cz-cap setup meshtastic"), "{err}");
        }
    }
}
