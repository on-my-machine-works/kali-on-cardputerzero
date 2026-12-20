use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cz_hub::vault::State;
use flipctl_app::{redraw, App, Key, Page, Ui};

const BPF_PRESETS: &[(&str, &str)] = &[
    ("ALL", ""),
    ("DNS/DHCP", "port 53 or port 67 or port 68"),
    ("WEB/TLS", "tcp port 80 or tcp port 443 or tcp port 8080"),
    ("ARP/ICMP", "arp or icmp or icmp6"),
    ("EAPOL", "ether proto 0x888e"),
];

/// The capture helper: it captures for members of the `wireshark` group, which the
/// shell and the apps it starts are, so no root is needed here.
const DUMPCAP: &str = "/usr/bin/dumpcap";

/// Stop a capture of ours: no root, since it runs as this user.
fn stop(pid: u32) {
    let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
}

/// What a recording that ended says.
fn stopped(name: &str, saved: bool, vault: State) -> String {
    match (saved, vault == State::Locked) {
        (true, true) => "Vault locked; capture stopped and saved".into(),
        (false, true) => "Vault locked; capture cut short".into(),
        (true, false) => format!("Saved {name}"),
        (false, false) => "Recording stopped".into(),
    }
}

pub struct PktCapture {
    ifaces: Vec<String>,
    if_idx: usize,
    preset_idx: usize,
    lines: Arc<Mutex<Vec<String>>>,
    child_pid: Arc<Mutex<Option<u32>>>,
    recording: Option<std::process::Child>,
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
            recording: None,
            pcap_name: String::new(),
        }
    }

    fn is_running(&self) -> bool {
        self.child_pid.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    fn stop_stream(&mut self) {
        if let Ok(mut g) = self.child_pid.lock() {
            if let Some(pid) = g.take() {
                stop(pid);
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
            // dumpcap captures; tcpdump only prints what it is handed, which needs no
            // root, in the lines this view has always shown.
            let mut capture = Command::new(DUMPCAP);
            capture.args(["-q", "-P", "-i", &iface, "-w", "-"]);
            if !bpf.is_empty() {
                capture.args(["-f", bpf]);
            }
            capture.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
            let started = capture.spawn().and_then(|mut cap| {
                let pcap = cap.stdout.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
                let print = Command::new("tcpdump")
                    .args(["-l", "-n", "-q", "-t", "-r", "-"])
                    .stdin(Stdio::from(pcap))
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn();
                if print.is_err() {
                    let _ = cap.kill();
                    let _ = cap.wait();
                }
                print.map(|print| (cap, print))
            });
            let Ok((mut cap, mut ch)) = started else {
                if let Ok(mut l) = lines.lock() {
                    l.push("dumpcap unavailable: join the wireshark group".into());
                }
                redraw();
                return;
            };
            if let Ok(mut slot) = child_slot.lock() {
                *slot = Some(cap.id());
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
            let _ = cap.kill();
            let _ = cap.wait();
            let _ = ch.kill();
            let _ = ch.wait();
            if let Ok(mut slot) = child_slot.lock() {
                *slot = None;
            }
            redraw();
        });
    }

    fn toggle_pcap(&mut self) {
        if let Some(mut child) = self.recording.take() {
            let running = matches!(child.try_wait(), Ok(None));
            if running {
                stop(child.id());
            }
            let lines = self.lines.clone();
            let name = std::mem::take(&mut self.pcap_name);
            std::thread::spawn(move || {
                let saved = child.wait().is_ok_and(|s| s.success());
                // A lock stops the recording first, then closes the vault.
                for _ in 0..20 {
                    if running || cz_hub::vault::state() != State::Open {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                if let Ok(mut l) = lines.lock() {
                    l.push(stopped(&name, saved, cz_hub::vault::state()));
                }
                redraw();
            });
            return;
        }
        if cz_hub::vault::check().is_err() {
            if let Ok(mut l) = self.lines.lock() {
                l.push(cz_hub::vault::LOCKED.into());
            }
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
        if let Ok(ch) = Command::new(DUMPCAP)
            .args(["-q", "-P", "-i", &iface, "-w", &path])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            self.recording = Some(ch);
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
        let rec = if self.recording.is_some() { " [REC]" } else { "" };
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
            if self.recording.is_some() { "StopRec" } else { "PCAP" },
        ]
    }

    fn every(&self) -> Option<Duration> {
        self.recording.as_ref().map(|_| Duration::from_secs(1))
    }

    fn tick(&mut self, _: &mut Ui) {
        if self.recording.as_mut().is_some_and(|ch| matches!(ch.try_wait(), Ok(Some(_)))) {
            self.toggle_pcap();
        }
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
        if self.recording.is_some() {
            self.toggle_pcap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_during_a_recording_says_what_happened_to_it() {
        let said = |saved, vault| stopped("/x.pcap", saved, vault);
        assert_eq!(said(true, State::Locked), "Vault locked; capture stopped and saved");
        assert_eq!(said(false, State::Locked), "Vault locked; capture cut short");
        assert_eq!(said(true, State::Open), "Saved /x.pcap");
        assert_eq!(said(true, State::Off), "Saved /x.pcap");
        assert_eq!(said(false, State::Off), "Recording stopped");
    }
}
