#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::net_util::*;
use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};

const BPF_PRESETS: &[(&str, &str)] = &[
    ("ALL", ""),
    ("DNS/DHCP", "port 53 or port 67 or port 68"),
    ("WEB/TLS", "tcp port 80 or tcp port 443 or tcp port 8080"),
    ("ARP/ICMP", "arp or icmp or icmp6"),
    ("EAPOL", "ether proto 0x888e"),
];

pub struct PktCapture {
    ifaces: Vec<String>,
    if_idx: usize,
    preset_idx: usize,
    lines: Arc<Mutex<Vec<String>>>,
    child_pid: Arc<Mutex<Option<u32>>>,
    pcap_pid: Option<u32>,
    pcap_name: String,
}

impl PktCapture {
    pub fn new() -> Self {
        let mut ifaces = Vec::new();
        if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
            for e in rd.flatten() {
                if let Ok(n) = e.file_name().into_string() {
                    if n != "lo" {
                        ifaces.push(n);
                    }
                }
            }
        }
        ifaces.sort();
        ifaces.push("any".into());
        Self {
            ifaces,
            if_idx: 0,
            preset_idx: 0,
            lines: Arc::new(Mutex::new(vec![
                "Press Run (Key 5) to stream packets.".into(),
                "Key 6 cycles filter; Key 7 cycles iface.".into(),
                "Key 8 records .pcap to ~/captures/.".into(),
            ])),
            child_pid: Arc::new(Mutex::new(None)),
            pcap_pid: None,
            pcap_name: String::new(),
        }
    }

    fn is_running(&self) -> bool {
        self.child_pid.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    fn stop_stream(&mut self) {
        if let Ok(mut g) = self.child_pid.lock() {
            if let Some(pid) = g.take() {
                let _ =
                    Command::new("sudo").args(["-n", "kill", "-TERM", &pid.to_string()]).status();
            }
        }
    }

    fn toggle_stream(&mut self) {
        if self.is_running() {
            self.stop_stream();
            return;
        }
        let iface = self.ifaces.get(self.if_idx).cloned().unwrap_or_else(|| "any".into());
        let (_, bpf) = BPF_PRESETS[self.preset_idx];
        if let Ok(mut l) = self.lines.lock() {
            l.clear();
            l.push(format!("Listening on {iface} ({})..", BPF_PRESETS[self.preset_idx].0));
        }
        let lines = Arc::clone(&self.lines);
        let child_slot = Arc::clone(&self.child_pid);
        std::thread::spawn(move || {
            let mut cmd = Command::new("sudo");
            cmd.args(["-n", "tcpdump", "-l", "-n", "-q", "-t", "-i", &iface]);
            for tok in bpf.split_whitespace() {
                cmd.arg(tok);
            }
            cmd.stdout(Stdio::piped()).stderr(Stdio::null());
            let Ok(mut ch) = cmd.spawn() else {
                if let Ok(mut l) = lines.lock() {
                    l.push("tcpdump unavailable or sudo denied".into());
                }
                redraw();
                return;
            };
            if let Ok(mut slot) = child_slot.lock() {
                *slot = Some(ch.id());
            }
            if let Some(out) = ch.stdout.take() {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Ok(mut l) = lines.lock() {
                        let clean: String = line.chars().take(52).collect();
                        l.push(clean);
                        if l.len() > 160 {
                            l.drain(0..40);
                        }
                    }
                    redraw();
                    if child_slot.lock().map(|g| g.is_none()).unwrap_or(true) {
                        break;
                    }
                }
            }
            let _ = ch.kill();
            let _ = ch.wait();
            if let Ok(mut slot) = child_slot.lock() {
                *slot = None;
            }
            redraw();
        });
    }

    fn toggle_pcap(&mut self) {
        if let Some(pid) = self.pcap_pid.take() {
            let _ = Command::new("sudo").args(["-n", "kill", "-TERM", &pid.to_string()]).status();
            if let Ok(mut l) = self.lines.lock() {
                l.push(format!("Saved {}", self.pcap_name));
            }
            self.pcap_name.clear();
            return;
        }
        let cap_dir = flipctl_app::xdg::user_home().join("captures");
        let _ = std::fs::create_dir_all(&cap_dir);
        let iface = self.ifaces.get(self.if_idx).cloned().unwrap_or_else(|| "any".into());
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 100_000)
            .unwrap_or(0);
        let path = cap_dir.join(format!("cap_{iface}_{ts}.pcap")).to_string_lossy().into_owned();
        if let Ok(ch) = Command::new("sudo")
            .args(["-n", "tcpdump", "-U", "-i", &iface, "-w", &path])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            self.pcap_pid = Some(ch.id());
            self.pcap_name = path.clone();
            if let Ok(mut l) = self.lines.lock() {
                l.push(format!("REC -> {path}"));
            }
        }
    }
}

impl App for PktCapture {
    fn page(&self) -> Page {
        let iface = self.ifaces.get(self.if_idx).map(String::as_str).unwrap_or("any");
        let (flt, _) = BPF_PRESETS[self.preset_idx];
        let rec = if self.pcap_pid.is_some() { " [REC]" } else { "" };
        let title = format!("{iface} {flt}{rec}");
        let lines = self.lines.lock().map(|l| l.clone()).unwrap_or_default();
        Page::log(title, lines).id("pkt-log")
    }

    fn buttons(&self) -> [&str; 5] {
        [
            "Close",
            if self.is_running() { "Pause" } else { "Run" },
            "Filter",
            "Iface",
            if self.pcap_pid.is_some() { "StopRec" } else { "PCAP" },
        ]
    }

    fn key(&mut self, key: Key, _: &mut Ui) -> bool {
        match key {
            Key::View | Key::Ok => {
                self.toggle_stream();
                true
            }
            Key::Power => {
                let was = self.is_running();
                if was {
                    self.stop_stream();
                }
                self.preset_idx = (self.preset_idx + 1) % BPF_PRESETS.len();
                if was {
                    self.toggle_stream();
                }
                true
            }
            Key::Edit => {
                let was = self.is_running();
                if was {
                    self.stop_stream();
                }
                if !self.ifaces.is_empty() {
                    self.if_idx = (self.if_idx + 1) % self.ifaces.len();
                }
                if was {
                    self.toggle_stream();
                }
                true
            }
            Key::Run => {
                self.toggle_pcap();
                true
            }
            _ => false,
        }
    }

    fn close(&mut self) {
        self.stop_stream();
        if let Some(pid) = self.pcap_pid.take() {
            let _ = Command::new("sudo").args(["-n", "kill", "-TERM", &pid.to_string()]).status();
        }
    }
}
