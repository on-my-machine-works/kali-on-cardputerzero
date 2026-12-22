//! nmap `-oX -` fragments -> hosts, plus baseline diffing.

use std::collections::BTreeSet;

use cz_runner::XmlNode;
use serde::{Deserialize, Serialize};

use crate::quick;

/// One open port and what nmap thinks runs on it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub port: u16,
    pub proto: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub product: String,
    #[serde(default)]
    pub version: String,
}

impl Port {
    /// `OpenSSH 10.2p1 Ubuntu…` (product + version).
    pub fn product_version(&self) -> String {
        match (self.product.is_empty(), self.version.is_empty()) {
            (true, _) => String::new(),
            (false, true) => self.product.clone(),
            (false, false) => format!("{} {}", self.product, self.version),
        }
    }
}

/// One host that was up.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub ip: String,
    pub mac: String,
    pub vendor: String,
    pub hostname: String,
    /// Open ports only, ascending.
    pub ports: Vec<Port>,
}

impl Host {
    /// Sort key for IPv4 addresses (others sort after, by text).
    pub fn ip_key(&self) -> (u8, u32, String) {
        match self.ip.parse::<std::net::Ipv4Addr>() {
            Ok(a) => (0, u32::from(a), String::new()),
            Err(_) => (1, 0, self.ip.clone()),
        }
    }

    pub fn port_set(&self) -> BTreeSet<(u16, String)> {
        self.ports.iter().map(|p| (p.port, p.proto.clone())).collect()
    }
}

/// Parse one `<host>...</host>` fragment. `None` for hosts that are down.
pub fn parse_host(xml: &str) -> Option<Host> {
    let n = XmlNode::parse(xml)?;
    if n.child("status").and_then(|s| s.attr("state")).is_some_and(|s| s != "up") {
        return None;
    }
    let mut h = Host::default();
    for a in n.children_named("address") {
        match a.attr("addrtype") {
            Some("ipv4") | Some("ipv6") if h.ip.is_empty() => h.ip = a.attr("addr").unwrap_or("").to_string(),
            Some("mac") => {
                h.mac = a.attr("addr").unwrap_or("").to_string();
                h.vendor = a.attr("vendor").unwrap_or("").to_string();
            }
            _ => {}
        }
    }
    if h.ip.is_empty() {
        return None;
    }
    if let Some(hn) = n.child("hostnames").and_then(|hs| hs.children_named("hostname").next()) {
        h.hostname = hn.attr("name").unwrap_or("").to_string();
    }
    if let Some(ports) = n.child("ports") {
        for p in ports.children_named("port") {
            if p.child("state").and_then(|s| s.attr("state")) != Some("open") {
                continue;
            }
            let svc = p.child("service");
            let a = |k: &str| svc.and_then(|s| s.attr(k)).unwrap_or("").to_string();
            h.ports.push(Port {
                port: p.attr("portid").and_then(|v| v.parse().ok()).unwrap_or(0),
                proto: p.attr("protocol").unwrap_or("tcp").to_string(),
                service: a("name"),
                product: a("product"),
                version: a("version"),
            });
        }
    }
    h.ports.sort_by_key(|p| (p.port, p.proto.clone()));
    Some(h)
}

/// `<taskprogress task=".." percent="37.50" .../>` -> (task, percent).
pub fn parse_progress(xml: &str) -> Option<(String, f32)> {
    let n = XmlNode::parse(xml)?;
    Some((n.attr("task")?.to_string(), n.attr("percent")?.parse().ok()?))
}

/// `<finished ... exit="success"/>` -> whether nmap finished cleanly.
pub fn parse_finished(xml: &str) -> Option<bool> {
    let n = XmlNode::parse(xml)?;
    Some(n.attr("exit") == Some("success"))
}

/// Feeds nmap `-oX -` lines and yields typed events.
pub struct NmapStream {
    rd: cz_runner::XmlIncrementalReader,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NmapEvent {
    Host(Host),
    Progress(String, f32),
    Finished(bool),
}

impl Default for NmapStream {
    fn default() -> Self {
        Self { rd: cz_runner::XmlIncrementalReader::new(&["host", "taskprogress", "finished"]) }
    }
}

impl NmapStream {
    pub fn feed_line(&mut self, line: &str) -> Vec<NmapEvent> {
        self.rd
            .feed_line(line)
            .into_iter()
            .filter_map(|f| match f.name.as_str() {
                "host" => parse_host(&f.xml).map(NmapEvent::Host),
                "taskprogress" => parse_progress(&f.xml).map(|(t, p)| NmapEvent::Progress(t, p)),
                "finished" => parse_finished(&f.xml).map(NmapEvent::Finished),
                _ => None,
            })
            .collect()
    }
}

/// Everything in a whole XML document (tests, imports).
pub fn parse_document(xml: &str) -> (Vec<Host>, Option<bool>) {
    let mut s = NmapStream::default();
    let mut hosts = Vec::new();
    let mut fin = None;
    for l in xml.lines() {
        for e in s.feed_line(l) {
            match e {
                NmapEvent::Host(h) => hosts.push(h),
                NmapEvent::Finished(ok) => fin = Some(ok),
                NmapEvent::Progress(..) => {}
            }
        }
    }
    (hosts, fin)
}

/// A host's change against a baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Change {
    Same,
    New,
    Gone,
    /// Ports opened, and others closed.
    Ports,
    PortsOpened,
    PortsClosed,
}

impl Change {
    pub fn badge(self) -> &'static str {
        match self {
            Change::Same => "",
            Change::New => "[+NEW]",
            Change::Gone => "[-GONE]",
            Change::Ports => "[ΔPORT]",
            Change::PortsOpened => "[+PORT]",
            Change::PortsClosed => "[-PORT]",
        }
    }

    pub fn of_ports(self) -> bool {
        matches!(self, Change::Ports | Change::PortsOpened | Change::PortsClosed)
    }
}

/// The ports that two scans both looked at: only those can have changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compared {
    None,
    All,
    Tcp(Vec<u16>),
}

impl Compared {
    /// For scans with these two presets.
    pub fn of(a: &str, b: &str) -> Self {
        if a == "sn" || b == "sn" {
            return Self::None;
        }
        if a != quick::SLUG && b != quick::SLUG {
            return Self::All;
        }
        // nmap's 100 most common ports have all of the quick ones but ours.
        let fast = a == "F" || b == "F";
        Self::Tcp(quick::SERVICES.iter().map(|(p, _)| *p).filter(|p| !(fast && *p == 8899)).collect())
    }

    fn ports(&self, h: &Host) -> BTreeSet<(u16, String)> {
        let mut set = h.port_set();
        match self {
            Self::None => set.clear(),
            Self::All => {}
            Self::Tcp(only) => set.retain(|(p, proto)| proto == "tcp" && only.contains(p)),
        }
        set
    }
}

/// `current` against `baseline`: every current host with its change, then
/// the baseline hosts that are gone. Only the ports that both scans probed
/// (`compared`) count: a ping sweep says nothing about any.
pub fn diff(current: &[Host], baseline: Option<&[Host]>, compared: &Compared) -> Vec<(Host, Change)> {
    let Some(base) = baseline else {
        return current.iter().cloned().map(|h| (h, Change::Same)).collect();
    };
    let mut out: Vec<(Host, Change)> = current
        .iter()
        .map(|h| {
            let c = match base.iter().find(|b| b.ip == h.ip) {
                None => Change::New,
                Some(b) => {
                    let (was, is) = (compared.ports(b), compared.ports(h));
                    match (is.difference(&was).next().is_some(), was.difference(&is).next().is_some()) {
                        (false, false) => Change::Same,
                        (true, false) => Change::PortsOpened,
                        (false, true) => Change::PortsClosed,
                        (true, true) => Change::Ports,
                    }
                }
            };
            (h.clone(), c)
        })
        .collect();
    for b in base {
        if !current.iter().any(|h| h.ip == b.ip) {
            out.push((b.clone(), Change::Gone));
        }
    }
    out.sort_by_key(|(h, _)| h.ip_key());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    fn fx(n: &str) -> String {
        read_fixture(&format!("netmap/{n}")).unwrap()
    }

    #[test]
    fn hosts_ports_and_vendor() {
        let (hosts, fin) = parse_document(&fx("nmap_F_10.0.20.0_24.xml"));
        assert_eq!(fin, Some(true));
        assert_eq!(hosts.len(), 4);
        let gw = &hosts[0];
        assert_eq!(gw.ip, "10.0.20.1");
        assert_eq!(gw.mac, "00:1A:2B:3C:4D:01");
        assert_eq!(gw.vendor, "Ayecom Technology");
        assert_eq!(gw.hostname, "gw.corp.lan");
        assert!(gw.ports.iter().all(|p| p.proto == "tcp"));
    }

    #[test]
    fn service_versions_and_closed_ports() {
        let (hosts, _) = parse_document(&fx("nmap_sV.xml"));
        let h = &hosts[0];
        assert_eq!(h.ip, "127.0.0.1");
        let ssh = h.ports.iter().find(|p| p.port == 22).unwrap();
        assert_eq!(ssh.product_version(), "OpenSSH 10.2p1 Ubuntu 2ubuntu3.8");
        assert!(h.ports.iter().all(|p| p.port != 53), "closed ports are dropped");
    }

    #[test]
    fn ping_sweep_and_progress_stream() {
        let mut s = NmapStream::default();
        let mut pct = Vec::new();
        let mut hosts = 0;
        for l in fx("nmap_sn_progress.xml").lines() {
            for e in s.feed_line(l) {
                match e {
                    NmapEvent::Progress(_, p) => pct.push(p),
                    NmapEvent::Host(h) => {
                        assert!(h.ports.is_empty());
                        hosts += 1;
                    }
                    NmapEvent::Finished(ok) => assert!(ok),
                }
            }
        }
        assert!(hosts >= 1);
        let (_, fin) = parse_document(&fx("nmap_F_progress.xml"));
        assert_eq!(fin, Some(true));
        let mut s = NmapStream::default();
        let p: Vec<f32> = fx("nmap_F_progress.xml")
            .lines()
            .flat_map(|l| s.feed_line(l))
            .filter_map(|e| if let NmapEvent::Progress(_, p) = e { Some(p) } else { None })
            .collect();
        assert_eq!(p.first(), Some(&15.0));
        assert!(p.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn baseline_diff_badges() {
        let (prev, _) = parse_document(&fx("nmap_F_10.0.20.0_24_prev.xml"));
        let (cur, _) = parse_document(&fx("nmap_F_10.0.20.0_24.xml"));
        let d = diff(&cur, Some(&prev), &Compared::All);
        let get = |ip: &str| d.iter().find(|(h, _)| h.ip == ip).map(|(_, c)| *c);
        assert_eq!(get("10.0.20.23"), Some(Change::Gone));
        assert_eq!(get("10.0.20.77"), Some(Change::New));
        assert_eq!(get("10.0.20.1"), Some(Change::Same));
        assert_eq!(get("10.0.20.15"), Some(Change::PortsOpened));
        // Sorted numerically by address.
        let ips: Vec<&str> = d.iter().map(|(h, _)| h.ip.as_str()).collect();
        assert_eq!(ips.first(), Some(&"10.0.20.1"));
        // A ping sweep never reports port changes.
        assert!(diff(&cur, Some(&prev), &Compared::None).iter().all(|(_, c)| !c.of_ports()));
        assert!(diff(&cur, None, &Compared::All).iter().all(|(_, c)| *c == Change::Same));
    }

    #[test]
    fn only_ports_both_scans_probed_can_change() {
        let host = |ports: &[u16]| {
            let ports = ports.iter().map(|p| Port { port: *p, proto: "tcp".into(), ..Port::default() }).collect();
            vec![Host { ip: "10.0.20.9".into(), ports, ..Host::default() }]
        };
        let change = |a: &str, was: &[u16], b: &str, is: &[u16]| diff(&host(is), Some(&host(was)), &Compared::of(a, b))[0].1;
        assert_eq!(change("F", &[22, 631, 9100], "quick", &[22]), Change::Same, "quick never looks at 631");
        assert_eq!(change("F", &[22, 631], "quick", &[]), Change::PortsClosed);
        assert_eq!(change("F", &[22], "quick", &[22, 8899]), Change::Same, "-F does not look at 8899");
        assert_eq!(change("sV", &[22], "quick", &[22, 8899]), Change::PortsOpened);
        assert_eq!(change("quick", &[22], "quick", &[80]), Change::Ports);
        assert_eq!(change("quick", &[22], "F", &[22, 631]), Change::Same);
        assert_eq!(change("F", &[22], "F", &[22, 631]), Change::PortsOpened);
        assert_eq!(change("sn", &[], "quick", &[22]), Change::Same);
    }
}
