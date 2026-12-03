#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};
use crate::net_util::*;

struct LanHost {
    ip: String,
    mac: String,
    ports: Vec<String>,
}

pub struct LanRecon {
    ifaces: Vec<(String, String)>,
    if_idx: usize,
    hosts: Vec<LanHost>,
    detail_idx: Option<usize>,
    sweeping: Arc<Mutex<bool>>,
    found: Arc<Mutex<Option<Vec<LanHost>>>>,
}

impl LanRecon {
    pub fn new() -> Self {
        let mut s = Self {
            ifaces: Vec::new(),
            if_idx: 0,
            hosts: Vec::new(),
            detail_idx: None,
            sweeping: Arc::new(Mutex::new(false)),
            found: Arc::new(Mutex::new(None)),
        };
        s.refresh_ifaces();
        s.hosts = read_arp_hosts();
        s
    }

    fn refresh_ifaces(&mut self) {
        let mut list = Vec::new();
        if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
            let mut names: Vec<String> = rd
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n != "lo")
                .collect();
            names.sort();
            for n in names {
                let cidr = ipv4_of(&n);
                if !cidr.is_empty() {
                    list.push((n, cidr));
                }
            }
        }
        self.ifaces = list;
        if self.if_idx >= self.ifaces.len() {
            self.if_idx = 0;
        }
    }

    fn start_sweep(&mut self) {
        if self.sweeping.lock().map(|b| *b).unwrap_or(false) {
            return;
        }
        self.refresh_ifaces();
        let Some((iface, cidr)) = self.ifaces.get(self.if_idx).cloned() else {
            self.hosts = read_arp_hosts();
            return;
        };
        if let Ok(mut b) = self.sweeping.lock() {
            *b = true;
        }
        let sweeping = Arc::clone(&self.sweeping);
        let found = Arc::clone(&self.found);
        std::thread::spawn(move || {
            let prefix = cidr
                .split('/')
                .next()
                .and_then(|ip| ip.rsplit_once('.').map(|(p, _)| p.to_string()))
                .unwrap_or_default();
            if !prefix.is_empty() {
                let script = format!(
                    "for i in $(seq 1 254); do ping -c1 -W1 -I {} {}.$i >/dev/null 2>&1 & \
                     [ $((i % 32)) -eq 0 ] && wait; done; wait",
                    iface, prefix
                );
                let _ = Command::new("sh").args(["-c", &script]).status();
            }
            let hosts = read_arp_hosts();
            if let Ok(mut out) = found.lock() {
                *out = Some(hosts);
            }
            if let Ok(mut b) = sweeping.lock() {
                *b = false;
            }
            redraw();
        });
    }

    fn probe_ports(&mut self, idx: usize) {
        let Some(host) = self.hosts.get(idx) else { return };
        let ip = host.ip.clone();
        let common = [
            (22u16, "ssh"),
            (53, "dns"),
            (80, "http"),
            (443, "https"),
            (445, "smb"),
            (3389, "rdp"),
            (8080, "http-alt"),
            (8899, "flipctl"),
        ];
        let mut open_ports = Vec::new();
        for (port, svc) in common {
            if let Ok(addr) = format!("{ip}:{port}").parse::<std::net::SocketAddr>() {
                if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok() {
                    open_ports.push(format!("{port}/tcp  {svc}"));
                }
            }
        }
        if open_ports.is_empty() {
            open_ports.push("No common TCP ports open".into());
        }
        if let Some(h) = self.hosts.get_mut(idx) {
            h.ports = open_ports;
        }
        self.detail_idx = Some(idx);
    }
}

impl App for LanRecon {
    fn page(&self) -> Page {
        if let Some(idx) = self.detail_idx.filter(|&i| i < self.hosts.len()) {
            let h = &self.hosts[idx];
            let mut rows = vec![
                heading("Host", &h.ip),
                pair("MAC", &h.mac),
                rule(),
            ];
            for p in &h.ports {
                rows.push(text(p));
            }
            return Page::detail(rows).id("lan-host");
        }

        let busy = self.sweeping.lock().map(|b| *b).unwrap_or(false);
        let iface_hdr = self
            .ifaces
            .get(self.if_idx)
            .map(|(n, c)| format!("{n} {c}"))
            .unwrap_or_else(|| "no active IPv4".into());
        let mut items = vec![
            item(if busy { "Sweeping subnet.." } else { "Active Interface" }).status(iface_hdr),
        ];
        if self.hosts.is_empty() {
            items.push(item("Press Sweep (Key 5)").status("ARP empty").dim());
        } else {
            for h in &self.hosts {
                let tail = h.mac.get(9..).unwrap_or(&h.mac);
                items.push(item(&h.ip).status(tail));
            }
        }
        Page::menu(items).id("lan-list")
    }

    fn buttons(&self) -> [&str; 5] {
        if self.detail_idx.is_some() {
            ["Back", "Rescan", "", "", ""]
        } else {
            ["Close", "Sweep", "Iface", "", "Ports"]
        }
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(800))
    }

    fn tick(&mut self, _: &mut Ui) {
        let taken = self.found.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = taken {
            self.hosts = h;
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        if let Some(idx) = self.detail_idx {
            match key {
                Key::Escape | Key::Back => {
                    self.detail_idx = None;
                    return true;
                }
                Key::View => {
                    self.probe_ports(idx);
                    return true;
                }
                _ => return false,
            }
        }
        match key {
            Key::View => {
                self.start_sweep();
                true
            }
            Key::Power => {
                self.refresh_ifaces();
                if !self.ifaces.is_empty() {
                    self.if_idx = (self.if_idx + 1) % self.ifaces.len();
                }
                true
            }
            Key::Ok | Key::Run => {
                let sel = ui.selected();
                if sel == 0 {
                    self.start_sweep();
                } else if sel - 1 < self.hosts.len() {
                    self.probe_ports(sel - 1);
                }
                true
            }
            _ => false,
        }
    }
}

fn read_arp_hosts() -> Vec<LanHost> {
    let Ok(s) = std::fs::read_to_string("/proc/net/arp") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in s.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let (Some(ip), _, Some(flags), Some(mac)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if flags == "0x0" || mac == "00:00:00:00:00:00" {
            continue;
        }
        out.push(LanHost { ip: ip.to_string(), mac: mac.to_string(), ports: Vec::new() });
    }
    out.sort_by(|a, b| a.ip.cmp(&b.ip));
    out
}
