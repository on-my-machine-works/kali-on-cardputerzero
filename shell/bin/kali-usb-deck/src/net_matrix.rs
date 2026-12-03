#![allow(unused_imports)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use flipctl_app::{heading, item, pair, redraw, rule, text, App, Item, Key, Page, Row, Ui};
use crate::net_util::*;
use crate::usb_arsenal::UsbArsenal;

pub struct NetMatrix {
    rows: Vec<Row>,
}

impl NetMatrix {
    pub fn new() -> Self {
        let mut n = Self { rows: Vec::new() };
        n.refresh();
        n
    }

    fn refresh(&mut self) {
        let wlan = ipv4_of("wlan0");
        let usb = ipv4_of("usb0");
        let br = ipv4_of("br-lan");
        let gw = default_gateway();
        let arp = arp_neighbors();
        let tcp = tcp_listening_count();
        let gadget = UsbArsenal::active_gadget_summary();

        let mut rows = Vec::new();
        rows.push(pair("wlan0", if wlan.is_empty() { "down" } else { &wlan }));
        rows.push(pair("usb0 OTG", if usb.is_empty() { &gadget } else { &usb }));
        if !br.is_empty() {
            rows.push(pair("br-lan AP", &br));
        }
        rows.push(rule());
        rows.push(pair("Gateway", if gw.is_empty() { "none" } else { &gw }));
        rows.push(pair("ARP Hosts", arp.to_string()));
        rows.push(pair("TCP Listen", tcp.to_string()));
        rows.push(text("Press Tab for Flipper App Switcher").dim());
        self.rows = rows;
    }
}

impl App for NetMatrix {
    fn page(&self) -> Page {
        Page::detail(self.rows.clone()).id("netmatrix")
    }

    fn buttons(&self) -> [&str; 5] {
        ["Close", "Refresh", "USB Net", "Combo", ""]
    }

    fn every(&self) -> Option<Duration> {
        Some(Duration::from_secs(2))
    }

    fn tick(&mut self, _: &mut Ui) {
        self.refresh();
    }

    fn key(&mut self, key: Key, _: &mut Ui) -> bool {
        match key {
            Key::View => {
                self.refresh();
                true
            }
            Key::Power => {
                let bin = flipctl_app::xdg::cz_bin_str("cz-flipper-gadget");
                let _ = Command::new("sudo")
                    .args(["-n", &bin, "net"])
                    .status();
                self.refresh();
                true
            }
            Key::Edit => {
                let bin = flipctl_app::xdg::cz_bin_str("cz-flipper-gadget");
                let _ = Command::new("sudo")
                    .args(["-n", &bin, "combo"])
                    .status();
                self.refresh();
                true
            }
            _ => false,
        }
    }
}
