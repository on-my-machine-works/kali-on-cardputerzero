//! RTL2832U dongles, the state of the 14-pin header, and the installed tools.
//!
//! It only reads. A write to the header lines could disturb the LCD on SPI0.

use std::fs;
use std::path::{Path, PathBuf};

use cz_cap::{LockStatus, RailStatus};
use cz_kit::geometry::fit_px;
use cz_kit::{Kv, Tone};
use serde::{Deserialize, Serialize};

pub const RTL_VID: &str = "0bda";
pub const RTL_PIDS: &[&str] = &["2832", "2838"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdrDevice {
    pub index: usize,
    pub usb_id: String,
    pub busnum: u32,
    pub devnum: u32,
    pub vid: String,
    pub pid: String,
    pub product: String,
    pub serial: String,
    pub dvb_claimed: bool,
}

impl SdrDevice {
    pub fn vid_pid(&self) -> String {
        format!("{}:{}", self.vid, self.pid)
    }

    pub fn chip_label(&self) -> String {
        if self.dvb_claimed {
            "[DVB LOCK]".into()
        } else {
            format!("[RTL {}]", self.pid)
        }
    }

    pub fn summary(&self) -> String {
        if self.dvb_claimed {
            format!("{} ({}) DVB driver busy", self.product, self.vid_pid())
        } else {
            format!("{} ({}) ready", self.product, self.vid_pid())
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolBins {
    pub rtl_433: bool,
    pub rtl_power: bool,
    pub rtl_fm: bool,
    pub rtl_tcp: bool,
    #[serde(default)]
    pub librtlsdr: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HeaderGuidance {
    CapLocked { holder: String },
    SharedSpi0Active,
    NeedsUsbMuxAnd5v,
    NeedsUsbMux,
    NeedsExt5v,
    CapUsbRouted,
    HostSysfsAbsent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareStatus {
    pub devices: Vec<SdrDevice>,
    pub rails: RailStatus,
    pub cap_lock: LockStatus,
    pub spi0_nfc_present: bool,
    pub guidance: HeaderGuidance,
    pub tools: ToolBins,
}

impl HardwareStatus {
    pub fn primary_device(&self) -> Option<&SdrDevice> {
        self.devices.first()
    }

    pub fn has_usable_sdr(&self) -> bool {
        self.devices.iter().any(|d| !d.dvb_claimed)
    }

    pub fn usable_device(&self) -> Option<&SdrDevice> {
        self.devices.iter().find(|d| !d.dvb_claimed)
    }

    pub fn header_items(&self) -> Vec<Kv> {
        let mux_text = match self.rails.ext_usb_gpio_fun {
            Some(true) => ("USB hub (D+/D-)", Tone::Ok),
            Some(false) => ("GPIO23/26 (Host)", Tone::Warn),
            None => ("N/A", Tone::Dim),
        };
        let pwr_text = match self.rails.ext_5v_out {
            Some(true) => ("ON", Tone::Ok),
            Some(false) => ("OFF", Tone::Warn),
            None => ("N/A", Tone::Dim),
        };
        let tuner_line = match self.primary_device() {
            Some(d) if d.dvb_claimed => {
                (fit_px(&format!("{} DVB busy", d.vid_pid()), 230), Tone::Warn)
            }
            Some(d) => (fit_px(&d.summary(), 230), Tone::Ok),
            None => ("None (0bda:2832/2838 absent)".into(), Tone::Warn),
        };
        let (guard_text, guard_tone) = match &self.guidance {
            HeaderGuidance::CapLocked { holder } => {
                (fit_px(&format!("cz-cap: {holder}"), 230), Tone::Bad)
            }
            HeaderGuidance::SharedSpi0Active => {
                ("spidev0.2 active (SPI0 guard)".into(), Tone::Warn)
            }
            _ => ("No conflicting Cap lock".into(), Tone::Ok),
        };
        let (notice_text, notice_tone) = match &self.guidance {
            HeaderGuidance::CapLocked { .. } | HeaderGuidance::SharedSpi0Active => {
                ("Keep 14P rails untouched; use USB-A", Tone::Warn)
            }
            _ => ("NO HOTPLUG: power off to seat Cap", Tone::Warn),
        };
        let action_text = match self.primary_device() {
            Some(d) if d.dvb_claimed => "Blacklist dvb_usb_rtl28xxu & replug",
            Some(_) => "Ready",
            None => match &self.guidance {
                HeaderGuidance::CapLocked { .. } | HeaderGuidance::SharedSpi0Active => {
                    "Plug USB-A RTL-SDR or close Cap app"
                }
                HeaderGuidance::NeedsUsbMuxAnd5v => "HW menu: USB Mux=OTG, EXT 5V=ON",
                HeaderGuidance::NeedsUsbMux => "HW menu: set USB Mux=OTG (D+/D-)",
                HeaderGuidance::NeedsExt5v => "HW menu: turn EXT 5V=ON",
                HeaderGuidance::CapUsbRouted => "Power off, seat Cap SDR or use USB-A",
                HeaderGuidance::HostSysfsAbsent => "Plug in an RTL2832U USB dongle",
            },
        };
        let bins = format!(
            "433:{} pwr:{} fm:{} tcp:{}",
            yes_no(self.tools.rtl_433),
            yes_no(self.tools.rtl_power),
            yes_no(self.tools.rtl_fm),
            yes_no(self.tools.rtl_tcp)
        );
        let bins_tone = if self.tools.rtl_433
            && self.tools.rtl_power
            && self.tools.rtl_fm
            && self.tools.rtl_tcp
        {
            Tone::Ok
        } else {
            Tone::Warn
        };
        vec![
            Kv::new("Tuner", tuner_line.0).tone(tuner_line.1),
            Kv::new("USB-A", "Direct dongle plug OK (no mux req)").tone(Tone::Dim),
            Kv::new("14P Mux", mux_text.0).tone(mux_text.1),
            Kv::new("EXT 5V", pwr_text.0).tone(pwr_text.1),
            Kv::new("Guard", guard_text).tone(guard_tone),
            Kv::new("Notice", notice_text).tone(notice_tone),
            Kv::new("Action", fit_px(action_text, 230)).tone(Tone::Accent),
            Kv::new("Tools", bins).tone(bins_tone),
        ]
    }
}

fn yes_no(ok: bool) -> &'static str {
    if ok { "OK" } else { "NO" }
}

pub fn can_adjust_cap_usb_rails(lock: &LockStatus, spi0_nfc: bool) -> Result<(), String> {
    if lock.locked {
        let holder = lock
            .owner
            .as_ref()
            .map(cz_cap::LockOwner::summary)
            .or_else(|| lock.holder.clone())
            .unwrap_or_else(|| "active Cap app".into());
        return Err(format!("14P header held by {holder}; rails locked"));
    }
    if spi0_nfc {
        return Err(
            "spidev0.2 active: ext_5v_out/G26 protect shared SPI0 LCD polarity".into(),
        );
    }
    Ok(())
}

pub fn classify_header(rails: RailStatus, lock: &LockStatus, spi0_nfc: bool) -> HeaderGuidance {
    if lock.locked {
        let holder = lock
            .owner
            .as_ref()
            .map(cz_cap::LockOwner::summary)
            .or_else(|| lock.holder.clone())
            .unwrap_or_else(|| "active Cap app".into());
        return HeaderGuidance::CapLocked { holder };
    }
    if spi0_nfc {
        return HeaderGuidance::SharedSpi0Active;
    }
    match (rails.ext_usb_gpio_fun, rails.ext_5v_out) {
        (Some(false), Some(false)) => HeaderGuidance::NeedsUsbMuxAnd5v,
        (Some(false), _) => HeaderGuidance::NeedsUsbMux,
        (Some(true), Some(false)) => HeaderGuidance::NeedsExt5v,
        (Some(true), Some(true) | None) => HeaderGuidance::CapUsbRouted,
        (None, _) => HeaderGuidance::HostSysfsAbsent,
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_dvb_driver(dev_dir: &Path, dev_name: &str) -> bool {
    let parent = dev_dir.parent().unwrap_or(dev_dir);
    for suffix in [":1.0", ":1.1"] {
        let driver_link = parent.join(format!("{dev_name}{suffix}")).join("driver");
        if let Ok(target) = fs::read_link(driver_link) {
            let name = target
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if name.contains("dvb_usb_rtl28xxu") || name.contains("rtl2832") || name.contains("rtl2830") {
                return true;
            }
        }
    }
    false
}

pub fn scan_usb_devices_in(usb_devices_dir: &Path) -> Vec<SdrDevice> {
    let Ok(entries) = fs::read_dir(usb_devices_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains(':') {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(vid) = read_trimmed(&dir.join("idVendor")).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if vid != RTL_VID {
            continue;
        }
        let Some(pid) = read_trimmed(&dir.join("idProduct")).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if !RTL_PIDS.contains(&pid.as_str()) {
            continue;
        }
        let busnum = read_trimmed(&dir.join("busnum"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let devnum = read_trimmed(&dir.join("devnum"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let product = read_trimmed(&dir.join("product")).unwrap_or_else(|| "RTL2832U".into());
        let serial = read_trimmed(&dir.join("serial")).unwrap_or_default();
        let dvb_claimed = is_dvb_driver(&dir, &name);
        found.push(SdrDevice {
            index: 0,
            usb_id: name,
            busnum,
            devnum,
            vid,
            pid,
            product,
            serial,
            dvb_claimed,
        });
    }
    found.sort_by(|a, b| (a.busnum, a.devnum, &a.usb_id).cmp(&(b.busnum, b.devnum, &b.usb_id)));
    for (idx, dev) in found.iter_mut().enumerate() {
        dev.index = idx;
    }
    found
}

fn mock_sdr(dvb_claimed: bool) -> SdrDevice {
    SdrDevice {
        index: 0,
        usb_id: "1-1.2".into(),
        busnum: 1,
        devnum: 2,
        vid: RTL_VID.into(),
        pid: "2838".into(),
        product: "RTL2838UHIDIR".into(),
        serial: "00000001".into(),
        dvb_claimed,
    }
}

fn resolve_cap_lock() -> LockStatus {
    if let Ok(raw) = std::env::var("CZ_RADIO_MOCK_CAP_LOCK") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "none") {
            return LockStatus {
                locked: true,
                holder: Some(trimmed.to_string()),
                owner: None,
                path: cz_cap::lock_path(),
            };
        }
    }
    cz_cap::lock_status()
}

fn bin_in_path(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

pub fn discover_tools() -> ToolBins {
    if let Ok(mock) = std::env::var("CZ_RADIO_MOCK_BINS") {
        match mock.trim().to_ascii_lowercase().as_str() {
            "all" | "1" | "on" | "true" => {
                return ToolBins {
                    rtl_433: true,
                    rtl_power: true,
                    rtl_fm: true,
                    rtl_tcp: true,
                    librtlsdr: true,
                };
            }
            "fallback" | "rtl_fm" => {
                return ToolBins {
                    rtl_433: true,
                    rtl_power: true,
                    rtl_fm: true,
                    rtl_tcp: true,
                    librtlsdr: false,
                };
            }
            "none" | "0" | "off" | "false" => {
                return ToolBins::default();
            }
            _ => {}
        }
    }
    if cz_runner::fixture_mode() {
        return ToolBins {
            rtl_433: true,
            rtl_power: true,
            rtl_fm: true,
            rtl_tcp: true,
            librtlsdr: true,
        };
    }
    let librtlsdr = crate::rtlsdr::is_available();
    ToolBins {
        rtl_433: bin_in_path("rtl_433"),
        rtl_power: bin_in_path("rtl_power"),
        rtl_fm: bin_in_path("rtl_fm") || librtlsdr,
        rtl_tcp: bin_in_path("rtl_tcp"),
        librtlsdr,
    }
}

pub fn discover_hardware() -> HardwareStatus {
    let devices = if let Ok(mock) = std::env::var("CZ_RADIO_MOCK_SDR") {
        match mock.trim().to_ascii_lowercase().as_str() {
            "none" | "0" | "absent" | "missing" => Vec::new(),
            "dvb" | "dvb-claimed" => vec![mock_sdr(true)],
            "1" | "ready" | "0bda:2838" => vec![mock_sdr(false)],
            _ => Vec::new(),
        }
    } else if let Some(usb_dir) = std::env::var_os("CZ_RADIO_USB_SYSFS").filter(|s| !s.is_empty()) {
        scan_usb_devices_in(&PathBuf::from(usb_dir))
    } else if let Some(sys_root) = std::env::var_os("CZ_CAP_SYSFS_ROOT").filter(|s| !s.is_empty()) {
        scan_usb_devices_in(&PathBuf::from(sys_root).join("sys/bus/usb/devices"))
    } else {
        let live = scan_usb_devices_in(Path::new("/sys/bus/usb/devices"));
        if live.is_empty() && cz_runner::fixture_mode() {
            vec![mock_sdr(false)]
        } else {
            live
        }
    };

    let rails = cz_cap::read_rails();
    let cap_lock = resolve_cap_lock();
    let spi0_nfc_present = cz_cap::spidev_nfc_present();
    let guidance = classify_header(rails, &cap_lock, spi0_nfc_present);
    let tools = discover_tools();

    HardwareStatus {
        devices,
        rails,
        cap_lock,
        spi0_nfc_present,
        guidance,
        tools,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn scans_usb_sysfs_and_detects_dvb_claim() {
        let tmp = std::env::temp_dir().join(format!("cz-radio-usb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let dev1 = tmp.join("1-1.2");
        let dev1_if = tmp.join("1-1.2:1.0");
        let dev2 = tmp.join("1-1.3");
        let other = tmp.join("1-1.1");
        let drv_dir = tmp.join("drivers/dvb_usb_rtl28xxu");
        for d in [&dev1, &dev1_if, &dev2, &other, &drv_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(dev1.join("idVendor"), "0BDA\n").unwrap();
        fs::write(dev1.join("idProduct"), "2838\n").unwrap();
        fs::write(dev1.join("busnum"), "1\n").unwrap();
        fs::write(dev1.join("devnum"), "4\n").unwrap();
        fs::write(dev1.join("product"), "RTL2838UHIDIR\n").unwrap();
        fs::write(dev1.join("serial"), "00000001\n").unwrap();
        symlink(&drv_dir, dev1_if.join("driver")).unwrap();

        fs::write(dev2.join("idVendor"), "0bda\n").unwrap();
        fs::write(dev2.join("idProduct"), "2832\n").unwrap();
        fs::write(dev2.join("busnum"), "1\n").unwrap();
        fs::write(dev2.join("devnum"), "2\n").unwrap();

        fs::write(other.join("idVendor"), "0fe6\n").unwrap();
        fs::write(other.join("idProduct"), "9900\n").unwrap();

        let devs = scan_usb_devices_in(&tmp);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].pid, "2832");
        assert_eq!(devs[0].index, 0);
        assert!(!devs[0].dvb_claimed);
        assert_eq!(devs[1].pid, "2838");
        assert_eq!(devs[1].index, 1);
        assert!(devs[1].dvb_claimed);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn header_guidance_and_spi0_guard() {
        let free = LockStatus {
            locked: false,
            holder: None,
            owner: None,
            path: PathBuf::from("/tmp/none.lock"),
        };
        let held = LockStatus {
            locked: true,
            holder: Some("cz-loramon (pid 99)".into()),
            owner: None,
            path: PathBuf::from("/tmp/none.lock"),
        };

        assert!(can_adjust_cap_usb_rails(&free, false).is_ok());
        assert!(can_adjust_cap_usb_rails(&held, false)
            .unwrap_err()
            .contains("cz-loramon"));
        assert!(can_adjust_cap_usb_rails(&free, true)
            .unwrap_err()
            .contains("SPI0"));

        let both_off = RailStatus {
            ext_5v_out: Some(false),
            ext_usb_gpio_fun: Some(false),
            ..Default::default()
        };
        assert_eq!(
            classify_header(both_off, &free, false),
            HeaderGuidance::NeedsUsbMuxAnd5v
        );
        assert_eq!(
            classify_header(both_off, &free, true),
            HeaderGuidance::SharedSpi0Active
        );
        assert_eq!(
            classify_header(both_off, &held, false),
            HeaderGuidance::CapLocked {
                holder: "cz-loramon (pid 99)".into()
            }
        );

        let mux_only = RailStatus {
            ext_5v_out: Some(true),
            ext_usb_gpio_fun: Some(false),
            ..Default::default()
        };
        assert_eq!(
            classify_header(mux_only, &free, false),
            HeaderGuidance::NeedsUsbMux
        );
        let pwr_only = RailStatus {
            ext_5v_out: Some(false),
            ext_usb_gpio_fun: Some(true),
            ..Default::default()
        };
        assert_eq!(
            classify_header(pwr_only, &free, false),
            HeaderGuidance::NeedsExt5v
        );
        let ready = RailStatus {
            ext_5v_out: Some(true),
            ext_usb_gpio_fun: Some(true),
            ..Default::default()
        };
        assert_eq!(
            classify_header(ready, &free, false),
            HeaderGuidance::CapUsbRouted
        );
        assert_eq!(
            classify_header(RailStatus::default(), &free, false),
            HeaderGuidance::HostSysfsAbsent
        );
    }
}
