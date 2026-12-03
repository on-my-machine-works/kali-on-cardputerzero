#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};
use crate::net_util::*;

// ── Wi-Fi Survey & Channel Map (`--wifi-recon`) ────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WifiBss {
    #[allow(dead_code)]
    pub(crate) bssid: String,
    pub(crate) ssid: String,
    pub(crate) channel: u8,
    freq: u16,
    pub(crate) signal_dbm: i32,
    pub(crate) security: String,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum WifiView {
    Aps,
    Channels,
    Detail(usize),
}

pub struct WifiRecon {
    ifaces: Vec<String>,
    if_idx: usize,
    view: WifiView,
    aps: Vec<WifiBss>,
    scanning: Arc<Mutex<bool>>,
    found: Arc<Mutex<Option<Vec<WifiBss>>>>,
}

impl WifiRecon {
    pub fn new() -> Self {
        let mut ifaces = wireless_ifaces();
        if ifaces.is_empty() {
            ifaces.push("wlan0".into());
        }
        Self {
            ifaces,
            if_idx: 0,
            view: WifiView::Aps,
            aps: Vec::new(),
            scanning: Arc::new(Mutex::new(false)),
            found: Arc::new(Mutex::new(None)),
        }
    }

    fn iface(&self) -> &str {
        self.ifaces.get(self.if_idx).map_or("wlan0", String::as_str)
    }

    fn start_scan(&mut self) {
        if self.scanning.lock().map(|b| *b).unwrap_or(false) {
            return;
        }
        if let Ok(mut b) = self.scanning.lock() {
            *b = true;
        }
        let iface = self.iface().to_string();
        let scanning = Arc::clone(&self.scanning);
        let found = Arc::clone(&self.found);
        std::thread::spawn(move || {
            let iw = if Path::new("/usr/sbin/iw").exists() { "/usr/sbin/iw" } else { "iw" };
            let out = Command::new("sudo")
                .args(["-n", iw, "dev", &iface, "scan"])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let parsed = parse_iw_scan(&out);
            if let Ok(mut g) = found.lock() {
                *g = Some(parsed);
            }
            if let Ok(mut b) = scanning.lock() {
                *b = false;
            }
            redraw();
        });
    }
}

impl App for WifiRecon {
    fn page(&self) -> Page {
        match self.view {
            WifiView::Detail(idx) if idx < self.aps.len() => {
                let ap = &self.aps[idx];
                let rows = vec![
                    heading("SSID", if ap.ssid.is_empty() { "<hidden>" } else { &ap.ssid }),
                    pair("BSSID", &ap.bssid),
                    pair("Channel", format!("Ch {} ({} MHz)", ap.channel, ap.freq)),
                    pair("Signal", format!("{} dBm", ap.signal_dbm)),
                    pair("Security", &ap.security),
                ];
                Page::detail(rows).id("wifi-ap")
            }
            WifiView::Channels => {
                let mut rows = vec![heading("2.4 GHz Channels", format!("{} APs", self.aps.len()))];
                for ch in 1u8..=13 {
                    let on_ch: Vec<&WifiBss> =
                        self.aps.iter().filter(|a| a.channel == ch).collect();
                    if on_ch.is_empty() && !matches!(ch, 1 | 6 | 11) {
                        continue;
                    }
                    let best = on_ch
                        .iter()
                        .map(|a| a.signal_dbm)
                        .max()
                        .map_or_else(|| "idle".into(), |s| format!("{s}dBm"));
                    rows.push(pair(format!("Ch {ch:02}"), format!("{} APs ({best})", on_ch.len())));
                }
                Page::detail(rows).id("wifi-ch")
            }
            _ => {
                let busy = self.scanning.lock().map(|b| *b).unwrap_or(false);
                let mut items = vec![
                    item(if busy { "Scanning RF.." } else { "Wireless Interface" })
                        .status(format!("{} ({})", self.iface(), self.aps.len())),
                ];
                if self.aps.is_empty() {
                    items.push(item("Press Scan (Key 5)").status("iw scan").dim());
                } else {
                    for ap in &self.aps {
                        let title = if ap.ssid.is_empty() {
                            format!("<hidden {}>", ap.bssid.get(9..).unwrap_or(&ap.bssid))
                        } else {
                            ap.ssid.clone()
                        };
                        items.push(
                            item(title).status(format!("C{:02} {}dB", ap.channel, ap.signal_dbm)),
                        );
                    }
                }
                Page::menu(items).id("wifi-list")
            }
        }
    }

    fn buttons(&self) -> [&str; 5] {
        match self.view {
            WifiView::Detail(_) => ["Back", "Rescan", "ChMap", "", ""],
            WifiView::Channels => ["Back", "Rescan", "APList", "Iface", ""],
            WifiView::Aps => ["Close", "Scan", "ChMap", "Iface", "Detail"],
        }
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_millis(700))
    }

    fn tick(&mut self, _: &mut Ui) {
        let taken = self.found.lock().ok().and_then(|mut g| g.take());
        if let Some(aps) = taken {
            self.aps = aps;
        }
    }

    fn key(&mut self, key: Key, ui: &mut Ui) -> bool {
        match key {
            Key::Escape | Key::Back if self.view != WifiView::Aps => {
                self.view = WifiView::Aps;
                true
            }
            Key::View => {
                self.start_scan();
                true
            }
            Key::Power => {
                self.view = match self.view {
                    WifiView::Channels => WifiView::Aps,
                    _ => WifiView::Channels,
                };
                true
            }
            Key::Edit => {
                self.ifaces = wireless_ifaces();
                if self.ifaces.is_empty() {
                    self.ifaces.push("wlan0".into());
                }
                self.if_idx = (self.if_idx + 1) % self.ifaces.len();
                true
            }
            Key::Ok | Key::Run if self.view == WifiView::Aps => {
                let sel = ui.selected();
                if sel == 0 {
                    self.start_scan();
                } else if sel - 1 < self.aps.len() {
                    self.view = WifiView::Detail(sel - 1);
                }
                true
            }
            _ => false,
        }
    }
}

fn wireless_ifaces() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/sys/class/net") {
        for e in rd.flatten() {
            if e.path().join("wireless").exists() || e.path().join("phy80211").exists() {
                if let Ok(n) = e.file_name().into_string() {
                    out.push(n);
                }
            }
        }
    }
    out.sort();
    out
}

fn freq_to_channel(freq: u16) -> u8 {
    match freq {
        2484 => 14,
        2412..=2472 => ((freq - 2407) / 5) as u8,
        5180..=5885 => ((freq - 5000) / 5) as u8,
        _ => 0,
    }
}

pub(crate) fn parse_iw_scan(text: &str) -> Vec<WifiBss> {
    let mut out: Vec<WifiBss> = Vec::new();
    let mut cur: Option<WifiBss> = None;
    let mut has_rsn = false;
    let mut has_wpa = false;
    let mut has_sae = false;
    let mut has_wps = false;
    let mut has_priv = false;

    let flush = |cur: &mut Option<WifiBss>,
                 out: &mut Vec<WifiBss>,
                 rsn: bool,
                 wpa: bool,
                 sae: bool,
                 wps: bool,
                 prv: bool| {
        if let Some(mut bss) = cur.take() {
            if bss.channel == 0 && bss.freq != 0 {
                bss.channel = freq_to_channel(bss.freq);
            }
            let mut sec = if sae {
                "WPA3".to_string()
            } else if rsn {
                "WPA2".to_string()
            } else if wpa {
                "WPA".to_string()
            } else if prv {
                "WEP".to_string()
            } else {
                "OPEN".to_string()
            };
            if wps {
                sec.push_str("+WPS");
            }
            bss.security = sec;
            out.push(bss);
        }
    };

    for raw in text.lines() {
        if let Some(rest) = raw.strip_prefix("BSS ") {
            flush(&mut cur, &mut out, has_rsn, has_wpa, has_sae, has_wps, has_priv);
            has_rsn = false;
            has_wpa = false;
            has_sae = false;
            has_wps = false;
            has_priv = false;
            let bssid = rest
                .split(['(', ' '])
                .next()
                .unwrap_or_default()
                .trim()
                .to_uppercase();
            if !bssid.is_empty() {
                cur = Some(WifiBss {
                    bssid,
                    ssid: String::new(),
                    channel: 0,
                    freq: 0,
                    signal_dbm: -100,
                    security: String::new(),
                });
            }
            continue;
        }
        let Some(bss) = cur.as_mut() else { continue };
        let t = raw.trim();
        if let Some(f) = t.strip_prefix("freq:") {
            bss.freq = f.trim().split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
        } else if let Some(s) = t.strip_prefix("signal:") {
            bss.signal_dbm = s
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<f32>().ok())
                .map(|v| v.round() as i32)
                .unwrap_or(-100);
        } else if let Some(ssid) = t.strip_prefix("SSID:") {
            bss.ssid = ssid.trim().to_string();
        } else if let Some(ch) = t.strip_prefix("DS Parameter set: channel") {
            bss.channel = ch.trim().parse().unwrap_or(bss.channel);
        } else if t.starts_with("capability:") && t.contains("Privacy") {
            has_priv = true;
        } else if t.starts_with("RSN:") {
            has_rsn = true;
        } else if t.starts_with("WPA:") {
            has_wpa = true;
        } else if t.contains("SAE") {
            has_sae = true;
        } else if t.starts_with("WPS:") {
            has_wps = true;
        }
    }
    flush(&mut cur, &mut out, has_rsn, has_wpa, has_sae, has_wps, has_priv);
    out.sort_by(|a, b| b.signal_dbm.cmp(&a.signal_dbm));
    out
}
