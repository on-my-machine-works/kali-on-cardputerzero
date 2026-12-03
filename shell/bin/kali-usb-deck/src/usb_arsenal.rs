#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};
use crate::net_util::*;

#[derive(Copy, Clone, PartialEq, Eq)]
enum Tab {
    Modes,
    Isos,
    Payloads,
    Log,
}

#[derive(Clone, Default)]
struct JobState {
    running: bool,
    title: String,
    lines: Vec<String>,
}

pub struct UsbArsenal {
    tab: Tab,
    prev_tab: Tab,
    isos: Vec<PathBuf>,
    payloads: Vec<PathBuf>,
    job: Arc<Mutex<JobState>>,
}

const MODES: &[(&str, &str, &[&str])] = &[
    ("Combo (Net+HID)", "10.55.0.1 + hidg0", &["combo"]),
    ("MTP + Serial", "$HOME + ttyGS0", &["mtp"]),
    ("USB Net Only", "10.55.0.1/24", &["net"]),
    ("Router LAN", "usb0 -> br-lan", &["router-lan"]),
    ("Make 64M Loot", "FAT32 .img", &["create-loot", "64"]),
    ("Disable (Host)", "OTG off", &["off"]),
];

impl UsbArsenal {
    pub fn new() -> Self {
        let mut app = Self {
            tab: Tab::Modes,
            prev_tab: Tab::Modes,
            isos: Vec::new(),
            payloads: Vec::new(),
            job: Arc::new(Mutex::new(JobState::default())),
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        let home = flipctl_app::xdg::user_home();
        let home_isos = home.join("isos").to_string_lossy().into_owned();
        let home_payloads = home.join("payloads").to_string_lossy().into_owned();
        self.isos = scan_files(
            &[&home_isos, "/root/isos"],
            &["iso", "img"],
        );
        self.payloads = scan_files(
            &[&home_payloads, "/usr/share/czctl/payloads", "/usr/share/flipctl/payloads"],
            &["duck", "txt"],
        );
    }

    pub(crate) fn active_gadget_summary() -> String {
        let udc = std::fs::read_to_string("/sys/kernel/config/usb_gadget/kali_cz/UDC")
            .unwrap_or_default();
        let udc = udc.trim();
        if udc.is_empty() {
            return "HOST".into();
        }
        let funcs = std::fs::read_dir("/sys/kernel/config/usb_gadget/kali_cz/configs/c.1")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let has = |p: &str| funcs.iter().any(|f| f.starts_with(p));
        if has("ffs.mtp") {
            "MTP+NET".into()
        } else if has("mass_storage.") {
            "ISO+NET".into()
        } else if has("hid.") && (has("ncm.") || has("ecm.")) {
            "COMBO".into()
        } else if has("hid.") {
            "HID".into()
        } else if has("ncm.") || has("ecm.") {
            "NET".into()
        } else {
            "ACTIVE".into()
        }
    }

    fn current_lun_file() -> String {
        std::fs::read_to_string(
            "/sys/kernel/config/usb_gadget/kali_cz/functions/mass_storage.0/lun.0/file",
        )
        .unwrap_or_default()
        .trim()
        .to_string()
    }

    fn spawn_job(&mut self, title: impl Into<String>, prog: &str, args: Vec<String>) {
        {
            let Ok(mut st) = self.job.lock() else { return };
            if st.running {
                return;
            }
            st.running = true;
            st.title = title.into();
            st.lines = vec![format!("$ {} {}", prog, args.join(" "))];
        }
        self.prev_tab = if self.tab == Tab::Log { self.prev_tab } else { self.tab };
        self.tab = Tab::Log;

        let job = self.job.clone();
        let prog = prog.to_string();
        std::thread::spawn(move || {
            let mut cmd = if unsafe { libc_euid() } == 0 || prog.ends_with("/cz-badusb") {
                let mut c = Command::new(&prog);
                c.args(&args);
                c
            } else {
                let mut c = Command::new("sudo");
                c.arg("-n").arg(&prog).args(&args);
                c
            };
            cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());

            match cmd.spawn() {
                Ok(mut child) => {
                    let out = child.stdout.take();
                    let err = child.stderr.take();
                    let (tx, rx) = std::sync::mpsc::channel::<String>();
                    if let Some(out) = out {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            for line in BufReader::new(out).lines().map_while(Result::ok) {
                                let _ = tx.send(line);
                            }
                        });
                    }
                    if let Some(err) = err {
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            for line in BufReader::new(err).lines().map_while(Result::ok) {
                                let _ = tx.send(line);
                            }
                        });
                    }
                    drop(tx);
                    for line in rx {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(mut st) = job.lock() {
                            st.lines.push(line);
                        }
                        redraw();
                    }
                    let status = child.wait();
                    if let Ok(mut st) = job.lock() {
                        match status {
                            Ok(s) if s.success() => st.lines.push("[OK] Completed.".into()),
                            Ok(s) => st.lines.push(format!("[ERR] Exited with {s}")),
                            Err(e) => st.lines.push(format!("[ERR] {e}")),
                        }
                        st.running = false;
                    }
                }
                Err(e) => {
                    if let Ok(mut st) = job.lock() {
                        st.lines.push(format!("[ERR] Failed to launch {prog}: {e}"));
                        st.running = false;
                    }
                }
            }
            redraw();
        });
    }

    fn activate_selected(&mut self, sel: usize) {
        let gadget_bin = flipctl_app::xdg::cz_bin_str("cz-flipper-gadget");
        let badusb_bin = flipctl_app::xdg::cz_bin_str("cz-badusb");
        match self.tab {
            Tab::Modes => {
                if let Some((label, _, args)) = MODES.get(sel) {
                    let vec_args = args.iter().map(|s| (*s).to_string()).collect();
                    self.spawn_job(*label, &gadget_bin, vec_args);
                }
            }
            Tab::Isos => {
                if sel < self.isos.len() {
                    let path = self.isos[sel].clone();
                    let name = file_label(&path);
                    let is_loot = name.to_ascii_lowercase().contains("loot");
                    let subcmd = if is_loot { "loot" } else { "iso" };
                    self.spawn_job(
                        format!("Mount {name}"),
                        &gadget_bin,
                        vec![subcmd.into(), path.to_string_lossy().into_owned()],
                    );
                } else {
                    self.spawn_job(
                        "Create 64MB Loot IMG",
                        &gadget_bin,
                        vec!["create-loot".into(), "64".into()],
                    );
                }
            }
            Tab::Payloads => {
                if let Some(path) = self.payloads.get(sel).cloned() {
                    let name = file_label(&path);
                    self.spawn_job(
                        format!("BadUSB: {name}"),
                        &badusb_bin,
                        vec![path.to_string_lossy().into_owned()],
                    );
                }
            }
            Tab::Log => {
                let running = self.job.lock().map(|s| s.running).unwrap_or(false);
                if !running {
                    self.rescan();
                    self.tab = self.prev_tab;
                }
            }
        }
    }
}

impl App for UsbArsenal {
    fn page(&self) -> Page {
        match self.tab {
            Tab::Modes => {
                let active = Self::active_gadget_summary();
                let items: Vec<Item> = MODES
                    .iter()
                    .enumerate()
                    .map(|(idx, (label, desc, _))| {
                        let st = if idx == 0 {
                            active.as_str()
                        } else {
                            *desc
                        };
                        item(*label).status(st)
                    })
                    .collect();
                Page::menu(items).id("modes")
            }
            Tab::Isos => {
                let mounted = Self::current_lun_file();
                let mut items: Vec<Item> = self
                    .isos
                    .iter()
                    .map(|p| {
                        let name = file_label(p);
                        let active = !mounted.is_empty() && Path::new(&mounted) == p.as_path();
                        let st = if active {
                            "MOUNTED".into()
                        } else {
                            human_bytes(p.metadata().map(|m| m.len()).unwrap_or(0))
                        };
                        item(name).status(st)
                    })
                    .collect();
                items.push(item("+ Create Loot 64MB").status("FAT32"));
                Page::menu(items).id("isos")
            }
            Tab::Payloads => {
                let items: Vec<Item> = if self.payloads.is_empty() {
                    vec![item("No .duck in ~/payloads").dim()]
                } else {
                    self.payloads
                        .iter()
                        .map(|p| {
                            let name = file_label(p);
                            let lines = std::fs::read_to_string(p)
                                .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
                                .unwrap_or(0);
                            item(name).status(format!("{lines}L"))
                        })
                        .collect()
                };
                Page::menu(items).id("payloads")
            }
            Tab::Log => {
                let (title, lines) = self
                    .job
                    .lock()
                    .map(|s| (s.title.clone(), s.lines.clone()))
                    .unwrap_or_else(|_| ("Output".into(), Vec::new()));
                Page::log(title, lines).id("log")
            }
        }
    }

    fn buttons(&self) -> [&str; 5] {
        match self.tab {
            Tab::Modes => ["Close", "[Modes]", "ISOs", "BadUSB", "Apply"],
            Tab::Isos => ["Close", "Modes", "[ISOs]", "BadUSB", "Mount"],
            Tab::Payloads => ["Close", "Modes", "ISOs", "[BadUSB]", "Fire"],
            Tab::Log => {
                let running = self.job.lock().map(|s| s.running).unwrap_or(false);
                if running {
                    ["", "", "", "", "Running"]
                } else {
                    ["Back", "Modes", "ISOs", "BadUSB", "Done"]
                }
            }
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        match key {
            Key::Escape if self.tab == Tab::Log => {
                let running = self.job.lock().map(|s| s.running).unwrap_or(false);
                if !running {
                    self.rescan();
                    self.tab = self.prev_tab;
                }
                true
            }
            Key::View => {
                self.rescan();
                self.tab = Tab::Modes;
                true
            }
            Key::Power => {
                self.rescan();
                self.tab = Tab::Isos;
                true
            }
            Key::Edit => {
                self.rescan();
                self.tab = Tab::Payloads;
                true
            }
            Key::Ok | Key::Run => {
                self.activate_selected(ui.selected());
                true
            }
            Key::Left | Key::Right if self.tab != Tab::Log => {
                let order = [Tab::Modes, Tab::Isos, Tab::Payloads];
                let pos = order.iter().position(|t| *t == self.tab).unwrap_or(0);
                let next = if key == Key::Right {
                    (pos + 1) % order.len()
                } else {
                    (pos + order.len() - 1) % order.len()
                };
                self.rescan();
                self.tab = order[next];
                true
            }
            _ => false,
        }
    }
}
