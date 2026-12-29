//! The gadget in configfs, which is a tree of folders and small files that the kernel reads.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cz_os::files::{self, names_in};
use cz_os::run::{checked, output, quiet, quiet_for};
use cz_os::sha256::sha256;

use super::drive::Drive;
use super::{on, Device, Result};

/// The interfaces share one device, so Windows needs a class that says so.
const COMPOSITE_CLASS: [(&str, &str); 3] = [
    ("bDeviceClass", "0xEF"),
    ("bDeviceSubClass", "0x02"),
    ("bDeviceProtocol", "0x01"),
];
const KINDS: [&str; 7] = ["ncm", "ecm", "rndis", "hid", "ffs", "acm", "mass_storage"];
/// A boot keyboard: a byte of modifiers, an unused byte, five lights, and six keys.
#[rustfmt::skip]
const KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x03, 0x95, 0x05, 0x75, 0x01,
    0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x03, 0x95, 0x06,
    0x75, 0x08, 0x15, 0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xc0,
];

pub enum Function<'a> {
    Net,
    Keyboard,
    Serial,
    Files,
    Drive(&'a Drive),
}

impl Device {
    pub fn gadget(&self) -> PathBuf {
        self.path("sys/kernel/config/usb_gadget/kali_cz")
    }

    /// `None` while the port is a host.
    pub fn controller(&self) -> Option<String> {
        let ports = names_in(&self.path("sys/class/udc"));
        Some(ports.first()?.file_name()?.to_string_lossy().into())
    }

    pub fn functions(&self) -> Vec<String> {
        let links = names_in(&self.gadget().join("configs/c.1"));
        let links = links.iter().filter(|path| path.is_symlink());
        let names = links.filter_map(|path| path.file_name()?.to_str());
        let mut found: Vec<_> = names
            .filter_map(|name| {
                let kind = name.split_once('.')?.0;
                let place = KINDS.iter().position(|known| *known == kind)?;
                Some((place, name.to_string()))
            })
            .collect();
        found.sort();
        found.into_iter().map(|(_, name)| name).collect()
    }

    /// A number that stays the same, so that a computer knows the device again.
    pub fn serial(&self) -> String {
        let board = files::text(self.path("sys/firmware/devicetree/base/serial-number"));
        if !board.is_empty() {
            return board.replace('\0', "").trim_end().to_ascii_uppercase();
        }
        match fs::read(self.path("etc/machine-id")) {
            Ok(id) => {
                let [a, b, c, d, ..] = sha256(&id);
                format!("CZFLIP-{a:02X}{b:02X}{c:02X}{d:02X}")
            }
            Err(_) => "CZFLIP0001".into(),
        }
    }

    /// Takes the gadget apart, in the order that the kernel wants. What is not there is fine.
    pub fn stop(&self) {
        self.stop_net();
        let gadget = self.gadget();
        let lun = gadget.join("functions/mass_storage.0/lun.0");
        let eject = lun.join("forced_eject");
        if eject.exists() {
            let _ = self.write(&eject, "1");
        } else if lun.join("file").exists() {
            let _ = self.write(&lun.join("file"), "");
        }
        // The kernel, and systemd with it, waits 15 s for a computer that does not read the serial
        // port, or until the port is gone. A login that the detach ends would start again, so
        // systemd gets its stop first. The job goes on without this systemctl.
        let login = ["systemctl", "stop", "serial-getty@ttyGS0.service"];
        let has_ended = quiet_for(&login, Duration::from_millis(100));
        if gadget.is_dir() {
            let _ = self.write(&gadget.join("UDC"), "");
        }
        if !has_ended {
            quiet(&login);
        }
        // On a link that is up, the controller times out on each endpoint that umtprd leaves.
        self.stop_responder();
        self.unmount_functionfs();
        if gadget.is_dir() {
            let config = gadget.join("configs/c.1");
            for link in names_in(&config) {
                if link.is_symlink() {
                    let _ = fs::remove_file(link);
                }
            }
            let _ = fs::remove_dir(config.join("strings/0x409"));
            let _ = fs::remove_dir(config);
            for function in names_in(&gadget.join("functions")) {
                let _ = fs::remove_dir(function);
            }
            let _ = fs::remove_dir(gadget.join("strings/0x409"));
            let _ = fs::remove_dir(gadget);
        }
        let tunnel = self.path("usr/bin/cz-tunnel");
        if self.path("run/cz-tunnel/state.json").is_file() && files::is_program(&tunnel) {
            quiet(&[&tunnel.to_string_lossy(), "_usb-event", "remove", "usb0"]);
        }
    }

    pub fn start(&self, product: &str, id: &str, functions: &[Function]) -> Result {
        self.make_base(
            product,
            id,
            functions.len() > 1 || matches!(functions, [Function::Net]),
        )?;
        for function in functions {
            match function {
                Function::Net => self.add_net()?,
                Function::Keyboard => self.add_keyboard()?,
                Function::Serial => {
                    self.add("usb_f_acm", "acm.gs0")?;
                    self.link("acm.gs0")?;
                }
                Function::Files => self.add_files()?,
                Function::Drive(drive) => self.add_drive(drive)?,
            }
        }
        self.bind()
    }

    fn make_base(&self, product: &str, id: &str, is_composite: bool) -> Result {
        if !checked(&["modprobe", "libcomposite"]) {
            return Err("ERROR: the kernel module libcomposite did not load".into());
        }
        let configfs = self.path("sys/kernel/config");
        let folder = configfs.to_string_lossy();
        if !self.is_mounted(&configfs, "configfs")
            && !checked(&["mount", "-t", "configfs", "none", &folder])
        {
            return Err(format!("ERROR: {folder} did not mount"));
        }
        let gadget = self.gadget();
        let (strings, config) = (gadget.join("strings/0x409"), gadget.join("configs/c.1"));
        for folder in [&strings, &config.join("strings/0x409")] {
            fs::create_dir_all(folder).map_err(on(folder))?;
        }
        let ids = [
            ("idVendor", "0x1d6b"),
            ("idProduct", id),
            ("bcdDevice", "0x0100"),
            ("bcdUSB", "0x0200"),
        ];
        let class = if is_composite {
            &COMPOSITE_CLASS[..]
        } else {
            &[]
        };
        for (name, value) in ids.iter().chain(class) {
            self.write(&gadget.join(name), value)?;
        }
        self.write(&strings.join("serialnumber"), &self.serial())?;
        self.write(&strings.join("manufacturer"), "Kali Cyberdeck x M5Stack")?;
        self.write(&strings.join("product"), product)?;
        let name = config.join("strings/0x409/configuration");
        self.write(&name, &format!("Config 1: {product}"))?;
        self.write(&config.join("MaxPower"), "250")
    }

    pub fn add(&self, module: &str, name: &str) -> Result<PathBuf> {
        quiet(&["modprobe", module]);
        let folder = self.gadget().join("functions").join(name);
        fs::create_dir_all(&folder).map_err(on(&folder))?;
        Ok(folder)
    }

    pub fn link(&self, name: &str) -> Result {
        let gadget = self.gadget();
        let link = gadget.join("configs/c.1").join(name);
        files::remove(&link).map_err(on(&link))?;
        symlink(gadget.join("functions").join(name), &link).map_err(on(&link))
    }

    fn add_net(&self) -> Result {
        let (folder, name) = match self.add("usb_f_ncm", "ncm.usb0") {
            Ok(folder) => (folder, "ncm.usb0"),
            Err(_) => (self.add("usb_f_ecm", "ecm.usb0")?, "ecm.usb0"),
        };
        let windows = folder.join("os_desc/interface.ncm");
        if windows.is_dir() {
            let _ = self.write(&windows.join("compatible_id"), "WINNCM");
        }
        let [a, b, ..] = sha256(self.serial().as_bytes());
        self.write(
            &folder.join("dev_addr"),
            &format!("02:55:00:00:{a:02x}:{b:02x}"),
        )?;
        self.write(
            &folder.join("host_addr"),
            &format!("02:55:00:01:{a:02x}:{b:02x}"),
        )?;
        self.link(name)
    }

    fn add_keyboard(&self) -> Result {
        let folder = self.add("usb_f_hid", "hid.usb0")?;
        for (name, value) in [("protocol", "1"), ("subclass", "1"), ("report_length", "8")] {
            self.write(&folder.join(name), value)?;
        }
        let keys = folder.join("report_desc");
        fs::write(&keys, KEYBOARD).map_err(on(&keys))?;
        self.link("hid.usb0")
    }

    /// The computer sees the gadget from here on.
    fn bind(&self) -> Result {
        let none = "ERROR: No USB Device Controller (/sys/class/udc) found. Check dtoverlay=dwc2.";
        let mut controller = self.controller().ok_or(none)?;
        // While a hub sleeps, a turn of the HOST/SLAVE switch can hang the controller.
        self.set_power("on");
        // It hangs already when the switch was turned before. A new start of the driver helps.
        if self.is_stuck(&controller) {
            for (step, ms) in [("unbind", 300), ("bind", 600)] {
                let driver = self.path("sys/bus/platform/drivers/dwc2").join(step);
                let _ = self.write(&driver, &controller);
                self.wait(ms);
            }
            controller = self.controller().ok_or(none)?;
        }
        self.write(&self.gadget().join("UDC"), &controller)?;
        // A udev rule gives the keyboard to the group of the user. A script can use it at once.
        if self.path("dev/hidg0").exists() {
            quiet(&["udevadm", "settle", "--timeout=3"]);
        }
        Ok(())
    }

    fn is_stuck(&self, controller: &str) -> bool {
        let state = self.path("sys/class/udc").join(controller).join("state");
        let sign = "Do port resume before switching to device mode";
        files::text(state).trim() == "not attached"
            && !self.path("sys/bus/usb/devices/1-1").is_dir()
            && output(&["dmesg"])
                .is_some_and(|log| log.lines().rev().take(40).any(|line| line.contains(sign)))
    }

    /// The USB port and the hub behind it: `on` keeps them awake, `auto` lets them sleep.
    pub fn set_power(&self, value: &str) {
        for hub in ["usb1", "1-1"] {
            let control = self
                .path("sys/bus/usb/devices")
                .join(hub)
                .join("power/control");
            if control.exists() {
                let _ = self.write(&control, value);
            }
        }
    }

    pub fn is_mounted(&self, folder: &Path, kind: &str) -> bool {
        let entry = format!(" {} {kind} ", folder.display());
        files::text(self.path("proc/mounts"))
            .lines()
            .any(|line| line.contains(&entry))
    }
}
