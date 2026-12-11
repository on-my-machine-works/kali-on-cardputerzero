#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::net_util::*;
use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};

// ── Bluetooth & BLE Manager (`--bt-deck`) ──────────────────────────────────

#[derive(Clone)]
struct BtDevice {
    mac: String,
    name: String,
    rssi: String,
    paired: bool,
    connected: bool,
    uuids: usize,
}

/// A scan's result once it lands, shared with the thread running it: whether the
/// adapter is powered, and the devices it found.
type ScanResult = Arc<Mutex<Option<(bool, Vec<BtDevice>)>>>;

pub struct BtArsenal {
    powered: bool,
    scanning: Arc<Mutex<bool>>,
    devices: Vec<BtDevice>,
    found: ScanResult,
    detail: Option<usize>,
    note: String,
}

impl BtArsenal {
    pub fn new() -> Self {
        let (powered, devices) = read_bt_snapshot();
        Self {
            powered,
            scanning: Arc::new(Mutex::new(false)),
            devices,
            found: Arc::new(Mutex::new(None)),
            detail: None,
            note: String::new(),
        }
    }

    fn toggle_power(&mut self) {
        let next = !self.powered;
        self.powered = next;
        let found = Arc::clone(&self.found);
        std::thread::spawn(move || {
            if next {
                let _ = Command::new("rfkill").args(["unblock", "bluetooth"]).status();
                let _ =
                    Command::new("sudo").args(["-n", "systemctl", "start", "bluetooth"]).status();
                let _ = Command::new("bluetoothctl").args(["power", "on"]).status();
            } else {
                let _ = Command::new("bluetoothctl").args(["power", "off"]).status();
                let _ = Command::new("rfkill").args(["block", "bluetooth"]).status();
            }
            if let Ok(mut g) = found.lock() {
                *g = Some(read_bt_snapshot());
            }
            redraw();
        });
    }

    fn start_scan(&mut self) {
        if self.scanning.lock().map(|b| *b).unwrap_or(false) {
            return;
        }
        if let Ok(mut b) = self.scanning.lock() {
            *b = true;
        }
        self.powered = true;
        let scanning = Arc::clone(&self.scanning);
        let found = Arc::clone(&self.found);
        std::thread::spawn(move || {
            let _ = Command::new("rfkill").args(["unblock", "bluetooth"]).status();
            let _ = Command::new("sudo").args(["-n", "systemctl", "start", "bluetooth"]).status();
            let _ = Command::new("bluetoothctl").args(["power", "on"]).status();
            let _ = Command::new("bluetoothctl").args(["--timeout", "5", "scan", "on"]).output();
            let snap = read_bt_snapshot();
            if let Ok(mut g) = found.lock() {
                *g = Some(snap);
            }
            if let Ok(mut b) = scanning.lock() {
                *b = false;
            }
            redraw();
        });
    }

    fn act_device(&mut self, idx: usize, subcmd: &'static str) {
        let Some(dev) = self.devices.get(idx) else { return };
        let mac = dev.mac.clone();
        self.note = format!("{subcmd} {mac}..");
        let found = Arc::clone(&self.found);
        std::thread::spawn(move || {
            if subcmd == "connect" {
                let _ = Command::new("bluetoothctl").args(["trust", &mac]).output();
                let _ = Command::new("bluetoothctl").args(["pair", &mac]).output();
            }
            let _ = Command::new("bluetoothctl").args([subcmd, &mac]).output();
            if let Ok(mut g) = found.lock() {
                *g = Some(read_bt_snapshot());
            }
            redraw();
        });
    }

    fn export_report(&mut self) {
        let cap_dir = flipctl_app::xdg::user_home().join("captures");
        let _ = std::fs::create_dir_all(&cap_dir);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 100_000)
            .unwrap_or(0);
        let path = cap_dir.join(format!("bt_devices_{ts}.txt"));
        let mut body = String::from("MAC\tNAME\tRSSI\tPAIRED\tCONNECTED\tUUIDS\n");
        for d in &self.devices {
            body.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                d.mac, d.name, d.rssi, d.paired, d.connected, d.uuids
            ));
        }
        self.note = if std::fs::write(&path, body).is_ok() {
            format!("Saved bt_devices_{ts}.txt")
        } else {
            "Save failed".into()
        };
    }
}

impl App for BtArsenal {
    fn page(&self) -> Page {
        if let Some(idx) = self.detail.filter(|&i| i < self.devices.len()) {
            let d = &self.devices[idx];
            let mut rows = vec![
                heading("Device", &d.name),
                pair("MAC", &d.mac),
                pair("Signal", if d.rssi.is_empty() { "-" } else { &d.rssi }),
                pair(
                    "State",
                    match (d.connected, d.paired) {
                        (true, _) => "Connected",
                        (false, true) => "Paired",
                        _ => "Discovered",
                    },
                ),
                pair("Service UUIDs", d.uuids.to_string()),
            ];
            if !self.note.is_empty() {
                rows.push(rule());
                rows.push(text(&self.note).dim());
            }
            return Page::detail(rows).id("bt-detail");
        }

        let busy = self.scanning.lock().map(|b| *b).unwrap_or(false);
        let state = if busy {
            "SCANNING.."
        } else if self.powered {
            "ON"
        } else {
            "OFF"
        };
        let mut items = vec![item("Adapter hci0").status(state)];
        if !self.note.is_empty() {
            items.push(item(&self.note).dim());
        }
        if self.devices.is_empty() {
            items.push(item("Press Scan (Key 5)").status("0 devs").dim());
        } else {
            for d in &self.devices {
                let tag = if d.connected {
                    "CONN".into()
                } else if d.paired {
                    "PAIRED".into()
                } else if !d.rssi.is_empty() {
                    d.rssi.clone()
                } else {
                    d.mac.get(9..).unwrap_or(&d.mac).to_string()
                };
                items.push(item(&d.name).status(tag));
            }
        }
        Page::menu(items).id("bt-list")
    }

    fn buttons(&self) -> [&str; 5] {
        if let Some(idx) = self.detail.filter(|&i| i < self.devices.len()) {
            let conn = self.devices[idx].connected;
            ["Back", if conn { "Disconn" } else { "Connect" }, "Pair", "Remove", "Refresh"]
        } else {
            let busy = self.scanning.lock().map(|b| *b).unwrap_or(false);
            [
                "Close",
                if busy { "Wait.." } else { "Scan" },
                if self.powered { "PwrOff" } else { "PwrOn" },
                "SaveLog",
                "Info",
            ]
        }
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(800))
    }

    fn tick(&mut self, _: &mut Ui) {
        let snap = self.found.lock().ok().and_then(|mut g| g.take());
        if let Some((p, devs)) = snap {
            self.powered = p;
            self.devices = devs;
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        if let Some(idx) = self.detail {
            match key {
                Key::Escape | Key::Back => {
                    self.detail = None;
                    return true;
                }
                Key::View => {
                    let connected = self.devices.get(idx).is_some_and(|d| d.connected);
                    self.act_device(idx, if connected { "disconnect" } else { "connect" });
                    return true;
                }
                Key::Power => {
                    self.act_device(idx, "pair");
                    return true;
                }
                Key::Edit => {
                    self.act_device(idx, "remove");
                    self.detail = None;
                    return true;
                }
                Key::Run | Key::Ok => {
                    let (p, devs) = read_bt_snapshot();
                    self.powered = p;
                    self.devices = devs;
                    return true;
                }
                _ => return false,
            }
        }
        match key {
            Key::View => {
                self.start_scan();
                true
            }
            Key::Power => {
                self.toggle_power();
                true
            }
            Key::Edit => {
                self.export_report();
                true
            }
            Key::Ok | Key::Run => {
                let sel = ui.selected();
                let hdr_rows = 1 + usize::from(!self.note.is_empty());
                if sel == 0 {
                    self.toggle_power();
                } else if sel >= hdr_rows && sel - hdr_rows < self.devices.len() {
                    self.detail = Some(sel - hdr_rows);
                } else {
                    self.start_scan();
                }
                true
            }
            _ => false,
        }
    }
}

fn read_bt_snapshot() -> (bool, Vec<BtDevice>) {
    let show = Command::new("bluetoothctl")
        .arg("show")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let powered = show.lines().any(|l| l.trim() == "Powered: yes");

    let list = Command::new("bluetoothctl")
        .arg("devices")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let mut devs = Vec::new();
    for line in list.lines() {
        let Some(rest) = line.trim().strip_prefix("Device ") else { continue };
        let Some((mac, name)) = rest.split_once(' ') else { continue };
        let mac = mac.trim().to_string();
        let info = Command::new("bluetoothctl")
            .args(["info", &mac])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let mut rssi = String::new();
        let mut paired = false;
        let mut connected = false;
        let mut uuids = 0usize;
        for il in info.lines().map(str::trim) {
            if il == "Paired: yes" {
                paired = true;
            } else if il == "Connected: yes" {
                connected = true;
            } else if il.starts_with("UUID:") {
                uuids += 1;
            } else if let Some(r) = il.strip_prefix("RSSI:") {
                let dbm = r.split('(').nth(1).and_then(|s| s.strip_suffix(')')).unwrap_or(r.trim());
                rssi = format!("{dbm}dBm").replace(" dBmdBm", "dBm");
            }
        }
        devs.push(BtDevice { mac, name: name.trim().to_string(), rssi, paired, connected, uuids });
    }
    (powered, devs)
}
