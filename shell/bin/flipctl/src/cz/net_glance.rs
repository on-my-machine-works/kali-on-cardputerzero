//! The network at a glance, for `Network -> Links & Radios -> Routing info`: each link's
//! address, the tunnel, and how many neighbors and listening sockets there are.
//! Everything is read from the kernel and `/run/cz-tunnel`, with no subprocess.

use std::time::Duration;

use flipper_ui::leds::cz as hw;
use flipper_ui::status::ipv4_cidr;
use flipper_ui::sysinfo::Route;
use flipper_ui::ui::DetailRow;
use flipper_ui::watch::Watch;

use super::net_share::{dim, divider, row, text};

#[derive(Clone, Default, PartialEq)]
pub struct Glance {
    wlan: String,
    /// The USB link's address, or the gadget's mode while it has none.
    usb: String,
    /// The access point's bridge. Empty unless there is one.
    bridge: String,
    tunnel: String,
    neighbors: usize,
    listening: usize,
}

pub fn watch() -> Watch<Glance> {
    Watch::spawn("watch-glance", Duration::from_secs(2), read(), read)
}

fn read() -> Glance {
    if super::render_demo::on() {
        return Glance {
            wlan: "192.168.42.13/24".into(),
            usb: "10.55.0.1/24".into(),
            tunnel: "OFF".into(),
            neighbors: 6,
            listening: 4,
            ..Glance::default()
        };
    }
    let file = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    Glance {
        wlan: ipv4_cidr("wlan0").unwrap_or_else(|| "No address".into()),
        usb: ipv4_cidr("usb0").unwrap_or_else(|| hw::usb_gadget_mode().to_uppercase()),
        bridge: ipv4_cidr("br-lan").unwrap_or_default(),
        tunnel: super::tunnel::summary_status(),
        neighbors: neighbors(&file("/proc/net/arp")),
        listening: listening(&file("/proc/net/tcp")) + listening(&file("/proc/net/tcp6")),
    }
}

/// The hosts in `/proc/net/arp` that answered: flags `0x0` is one that did not.
fn neighbors(arp: &str) -> usize {
    arp.lines().skip(1).filter(|l| l.split_whitespace().nth(2).is_some_and(|f| f != "0x0")).count()
}

/// The sockets in `/proc/net/tcp` in state `0A`, which is LISTEN.
fn listening(tcp: &str) -> usize {
    tcp.lines().skip(1).filter(|l| l.split_whitespace().nth(3) == Some("0A")).count()
}

/// The Routing info page: the links, the default gateways, then the counts.
pub fn rows(g: &Glance, routes: &[Route]) -> Vec<DetailRow> {
    let mut out = vec![row("wlan0", &g.wlan), row("usb0", &g.usb)];
    if !g.bridge.is_empty() {
        out.push(row("br-lan", &g.bridge));
    }
    out.push(row("Tunnel", &g.tunnel));
    out.push(divider());
    out.push(text("Default gateways:"));
    if routes.is_empty() {
        out.push(dim("No default routes", ""));
    }
    for r in routes {
        out.push(row(&format!("{} via {}", r.family, r.dev), &r.gateway));
        if let Some(m) = r.metric {
            out.push(dim("metric", &m.to_string()));
        }
    }
    out.push(divider());
    out.push(row("ARP neighbors", &g.neighbors.to_string()));
    out.push(row("TCP listening", &g.listening.to_string()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_come_from_the_kernels_tables() {
        let arp =
            "IP address       HW type     Flags       HW address            Mask     Device\n\
            10.0.0.1         0x1         0x2         aa:bb:cc:dd:ee:ff     *        wlan0\n\
            10.0.0.9         0x1         0x0         00:00:00:00:00:00     *        wlan0\n";
        assert_eq!((neighbors(arp), neighbors("")), (1, 0));
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue\n\
            0: 00000000:0016 00000000:0000 0A 00000000:00000000\n\
            1: 0100007F:0B83 0100007F:9C40 01 00000000:00000000\n";
        assert_eq!((listening(tcp), listening("")), (1, 0));
    }

    /// Everything the Net Matrix app showed is on this page.
    #[test]
    fn the_page_has_the_links_the_tunnel_the_gateway_and_the_counts() {
        let g = Glance {
            wlan: "10.0.0.5".into(),
            usb: "NET".into(),
            bridge: "10.42.0.1".into(),
            tunnel: "WG (Shield)".into(),
            neighbors: 3,
            listening: 2,
        };
        let route = Route {
            family: "IPv4",
            gateway: "10.0.0.1".into(),
            dev: "wlan0".into(),
            metric: Some(600),
        };
        let shown = rows(&g, &[route]);
        let find = |l: &str| shown.iter().find(|r| r.label == l).map(|r| r.value.to_string());
        for (label, value) in [
            ("wlan0", "10.0.0.5"),
            ("usb0", "NET"),
            ("br-lan", "10.42.0.1"),
            ("Tunnel", "WG (Shield)"),
            ("IPv4 via wlan0", "10.0.0.1"),
            ("ARP neighbors", "3"),
            ("TCP listening", "2"),
        ] {
            assert_eq!(find(label).as_deref(), Some(value), "{label}");
        }
        let quiet = rows(&Glance::default(), &[]);
        assert!(!quiet.iter().any(|r| r.label == "br-lan"));
        assert!(quiet.iter().any(|r| r.label == "No default routes"));
    }
}
