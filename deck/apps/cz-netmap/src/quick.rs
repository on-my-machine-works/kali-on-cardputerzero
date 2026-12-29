//! The quick sweep: ping the range, take what the kernel resolved meanwhile,
//! and try eight common TCP ports on every host that is up. No nmap, no root.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cz_kit::system::Neighbor;
use cz_runner::{Event, Spec};

use crate::scan::{Host, NmapEvent, Port};

/// Its preset slug, also in the history.
pub const SLUG: &str = "quick";
pub const SERVICES: [(u16, &str); 8] = [
    (22, "ssh"),
    (53, "dns"),
    (80, "http"),
    (443, "https"),
    (445, "smb"),
    (3389, "rdp"),
    (8080, "http-alt"),
    (8899, "czctl"),
];
const CONNECT: Duration = Duration::from_millis(120);
/// How long the kernel needs to give up on a neighbor that no longer answers:
/// five seconds of delay, then three probes a second apart.
const SETTLE: Duration = Duration::from_secs(9);
/// Hosts whose ports are tried at a time.
const WORKERS: usize = 8;

/// `ping` for every argument, 32 at a time: `up <ip>` or `no <ip>` as each ends.
const PING: &str = r#"command -v ping >/dev/null || { echo "ping: not installed" >&2; exit 127; }
printf '%s\n' "$@" | xargs -P 32 -n 1 sh -c 'if ping -n -q -c 1 -W 1 "$1" >/dev/null 2>&1; then echo "up $1"; else echo "no $1"; fi' ping"#;

/// The addresses of one sweep, never more than a /24.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    /// `10.0.20.0/24`, or a single address.
    pub name: String,
    pub hosts: Vec<Ipv4Addr>,
}

impl Range {
    /// `target` as a range. Of a larger network, the /24 this device is in.
    pub fn parse(target: &str, own: &[Ipv4Addr]) -> Result<Self, &'static str> {
        if let Ok(ip) = target.parse::<Ipv4Addr>() {
            return Ok(Self { name: ip.to_string(), hosts: vec![ip] });
        }
        const WANTED: &str = "Quick: IPv4 only";
        let (ip, bits) = target.split_once('/').ok_or(WANTED)?;
        let ip = u32::from(ip.parse::<Ipv4Addr>().map_err(|_| WANTED)?);
        let bits: u32 = bits.parse().ok().filter(|b| *b <= 32).ok_or(WANTED)?;
        let mask = |bits: u32| u32::MAX.checked_shl(32 - bits).unwrap_or(0);
        let (ip, bits) = if bits < 24 {
            let inside = own.iter().map(|o| u32::from(*o)).find(|o| o & mask(bits) == ip & mask(bits));
            (inside.ok_or("Quick: /24 at most")?, 24)
        } else {
            (ip, bits)
        };
        let first = ip & mask(bits);
        let last = first | !mask(bits);
        // The network and broadcast addresses, where there are any.
        let edge = u32::from(bits < 31);
        Ok(Self {
            name: format!("{}/{bits}", Ipv4Addr::from(first)),
            hosts: (first + edge..=last - edge).map(Ipv4Addr::from).collect(),
        })
    }

    /// What the sweep does, for the preview and the history.
    pub fn command(&self) -> String {
        format!("ping {} + tcp {}", self.name, SERVICES.map(|(p, _)| p.to_string()).join(","))
    }
}

/// How a host answered on one port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Open,
    /// Closed, but there is a host.
    Refused,
    None,
}

/// What a sweep asks the system. Tests replace it.
pub struct Net {
    pub arp: Box<dyn Fn() -> Vec<Neighbor> + Send + Sync>,
    pub connect: Box<dyn Fn(Ipv4Addr, u16) -> Reply + Send + Sync>,
    pub settle: Duration,
}

impl Net {
    pub fn system() -> Self {
        if cz_runner::fixture_mode() {
            return Self::replay();
        }
        Self {
            arp: Box::new(cz_kit::system::arp_neighbors),
            connect: Box::new(|ip, port| match TcpStream::connect_timeout(&SocketAddr::new(IpAddr::V4(ip), port), CONNECT) {
                Ok(_) => Reply::Open,
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => Reply::Refused,
                Err(_) => Reply::None,
            }),
            settle: SETTLE,
        }
    }

    /// Answers from `netmap/quick_ports.txt` (`<ip> <port>...` lines).
    fn replay() -> Self {
        let open: HashSet<(Ipv4Addr, u16)> = cz_runner::fixture::read_fixture("netmap/quick_ports.txt")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut f = l.split_whitespace();
                let ip: Ipv4Addr = f.next()?.parse().ok()?;
                Some(f.filter_map(|p| p.parse().ok()).map(|p| (ip, p)).collect::<Vec<_>>())
            })
            .flatten()
            .collect();
        Self {
            arp: Box::new(cz_kit::system::arp_neighbors),
            connect: Box::new(move |ip, port| if open.contains(&(ip, port)) { Reply::Open } else { Reply::None }),
            settle: Duration::ZERO,
        }
    }
}

/// Stops the sweep when dropped.
pub struct Sweep {
    cancel: Arc<AtomicBool>,
    pings: Arc<Mutex<Option<cz_runner::Job>>>,
}

impl Drop for Sweep {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.pings.lock() {
            *g = None;
        }
    }
}

/// Sweep `range` on its own thread. `on` gets hosts and progress as they come
/// and `Finished` last, unless the sweep is stopped; `failed` a reason it ended.
pub fn spawn(range: Range, net: Net, on: impl Fn(NmapEvent) + Send + Sync + 'static, ended: impl FnOnce(Option<String>) + Send + 'static) -> Sweep {
    let cancel = Arc::new(AtomicBool::new(false));
    let pings = Arc::new(Mutex::new(None));
    let flag = cancel.clone();
    let pings_slot = pings.clone();
    std::thread::spawn(move || {
        let r = sweep(&range, &net, &flag, &pings_slot, &on);
        if let Ok(mut g) = pings_slot.lock() {
            *g = None;
        }
        if flag.load(Ordering::SeqCst) {
            return;
        }
        if r.is_ok() {
            on(NmapEvent::Finished(true));
        }
        ended(r.err());
    });
    Sweep { cancel, pings }
}

/// A host that answered on a port, or `None` when nothing did and that matters.
fn probe(ip: Ipv4Addr, known_up: bool, mac: Option<&String>, net: &Net, cancel: &AtomicBool) -> Option<Host> {
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    let replies: Vec<Reply> = std::thread::scope(|s| {
        let tries: Vec<_> = SERVICES
            .iter()
            .map(|(port, _)| {
                s.spawn(move || {
                    if cancel.load(Ordering::SeqCst) {
                        Reply::None
                    } else {
                        (net.connect)(ip, *port)
                    }
                })
            })
            .collect();
        tries.into_iter().map(|t| t.join().unwrap_or(Reply::None)).collect()
    });
    if cancel.load(Ordering::SeqCst) {
        return None;
    }
    if !known_up && replies.iter().all(|r| *r == Reply::None) {
        return None;
    }
    Some(Host {
        ip: ip.to_string(),
        mac: mac.map(|m| m.to_uppercase()).unwrap_or_default(),
        ports: SERVICES
            .iter()
            .zip(&replies)
            .filter(|(_, r)| **r == Reply::Open)
            .map(|((port, service), _)| Port {
                port: *port,
                proto: "tcp".into(),
                service: service.to_string(),
                ..Port::default()
            })
            .collect(),
        ..Host::default()
    })
}

fn sweep(
    range: &Range,
    net: &Net,
    cancel: &AtomicBool,
    pings_slot: &Mutex<Option<cz_runner::Job>>,
    on: &(impl Fn(NmapEvent) + Sync),
) -> Result<(), String> {
    let began = Instant::now();
    let wanted: HashSet<Ipv4Addr> = range.hosts.iter().copied().collect();
    let table = || -> HashMap<Ipv4Addr, String> {
        (net.arp)().into_iter().filter(|n| wanted.contains(&n.ip)).map(|n| (n.ip, n.mac)).collect()
    };
    let before = table();
    // The known ones first: that gives the kernel the most time to notice that
    // one of them left.
    let mut order = range.hosts.clone();
    order.sort_by_key(|ip| !before.contains_key(ip));
    if cancel.load(Ordering::SeqCst) {
        return Ok(());
    }

    let (tx, rx) = channel();
    let spec = Spec::new("sh")
        .args(["-c", PING, "ping"].map(String::from).into_iter().chain(order.iter().map(|ip| ip.to_string())))
        .fixture("netmap/quick_ping.txt");
    let pings = cz_runner::spawn(spec, move |ev| {
        let _ = tx.send(ev);
    });
    if let Ok(mut g) = pings_slot.lock() {
        if cancel.load(Ordering::SeqCst) {
            drop(pings);
            return Ok(());
        }
        *g = Some(pings);
    }

    // A port attempt starts as soon as its host answers.
    let (work, jobs) = channel::<(Ipv4Addr, bool)>();
    let jobs = Mutex::new(jobs);
    let found = Mutex::new(HashSet::new());
    let stopped = || cancel.load(Ordering::SeqCst);
    std::thread::scope(|s| {
        for _ in 0..WORKERS.min(range.hosts.len()) {
            s.spawn(|| loop {
                let job = jobs.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok((ip, known_up)) = job else { break };
                if stopped() {
                    continue;
                }
                let macs = table();
                if let Some(h) = probe(ip, known_up, macs.get(&ip), net, cancel) {
                    if found.lock().unwrap_or_else(|e| e.into_inner()).insert(ip) && !stopped() {
                        on(NmapEvent::Host(h));
                    }
                }
            });
        }

        let mut up = HashSet::new();
        let (mut done, mut error) = (0usize, None);
        let code = loop {
            if stopped() {
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Event::Line(l)) => {
                    let Some((state, ip)) = l.split_once(' ') else { continue };
                    let Ok(ip) = ip.trim().parse::<Ipv4Addr>() else { continue };
                    done += 1;
                    on(NmapEvent::Progress("Ping".into(), done as f32 * 100.0 / order.len().max(1) as f32));
                    if state == "up" && up.insert(ip) {
                        let _ = work.send((ip, true));
                    }
                }
                Ok(Event::Stderr(l)) if error.is_none() => error = Some(cz_kit::fit(l.trim(), 52)),
                Ok(Event::Exit(code)) => break code,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };
        if code != Some(0) {
            return Err(error.unwrap_or_else(|| format!("ping exited {code:?}")));
        }

        // Some hosts drop pings but had to answer ARP. An address that the
        // kernel resolved during the sweep is there. One it knew before may be
        // a memory: a port decides, or the kernel's own check.
        let mut unsure = Vec::new();
        for ip in table().into_keys().filter(|ip| !up.contains(ip)) {
            let fresh = !before.contains_key(&ip);
            let _ = work.send((ip, fresh));
            if !fresh {
                unsure.push(ip);
            }
        }
        // Off this link there is no ARP; for one named host, try its ports.
        if let [ip] = range.hosts[..] {
            if !up.contains(&ip) {
                let _ = work.send((ip, false));
            }
        }
        if !unsure.is_empty() {
            on(NmapEvent::Progress("Checking".into(), 99.0));
            while began.elapsed() < net.settle {
                if stopped() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let now = table();
            for ip in unsure.into_iter().filter(|ip| now.contains_key(ip)) {
                let _ = work.send((ip, true));
            }
        }
        // The workers finish what is queued, then the scope ends.
        drop(work);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn ranges_stay_within_a_24() {
        let own = [ip("172.16.5.9")];
        let r = Range::parse("10.0.20.0/24", &own).unwrap();
        assert_eq!((r.hosts.len(), r.hosts[0], r.hosts[253]), (254, ip("10.0.20.1"), ip("10.0.20.254")));
        assert_eq!(r.command(), "ping 10.0.20.0/24 + tcp 22,53,80,443,445,3389,8080,8899");
        let r = Range::parse("10.0.20.77/29", &own).unwrap();
        assert_eq!((r.name.as_str(), r.hosts.len()), ("10.0.20.72/29", 6));
        assert_eq!(Range::parse("10.0.0.4/31", &own).unwrap().hosts.len(), 2);
        assert_eq!(Range::parse("10.0.0.4/32", &own).unwrap().hosts, [ip("10.0.0.4")]);
        assert_eq!(Range::parse("10.0.0.4", &own).unwrap().name, "10.0.0.4");
        assert_eq!(Range::parse("255.255.255.0/24", &own).unwrap().hosts.len(), 254);
        // A larger network: the part this device is in, or none.
        assert_eq!(Range::parse("172.16.0.0/12", &own).unwrap().name, "172.16.5.0/24");
        assert_eq!(Range::parse("0.0.0.0/0", &own).unwrap().name, "172.16.5.0/24");
        assert!(Range::parse("10.0.0.0/16", &own).is_err());
        for bad in ["kali.org", "fe80::1", "2001:db8::/64", "10.0.0.0/33"] {
            assert!(Range::parse(bad, &own).is_err(), "{bad}");
        }
    }

    /// Runs the real script on a stand-in for `ping`.
    #[test]
    fn ping_script_reports_every_address() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cz-netmap-ping-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ping = dir.join("ping");
        std::fs::write(&ping, "#!/bin/sh\nfor a; do last=$a; done\n[ \"$last\" = 10.0.20.1 ]\n").unwrap();
        std::fs::set_permissions(&ping, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let out = std::process::Command::new("sh")
            .args(["-c", PING, "ping", "10.0.20.1", "10.0.20.2", "10.0.20.3"])
            .env("PATH", path)
            .output()
            .unwrap();
        let mut lines: Vec<String> = String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect();
        lines.sort();
        assert_eq!(lines, ["no 10.0.20.2", "no 10.0.20.3", "up 10.0.20.1"]);
        assert!(out.status.success());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ports_make_a_silent_host_count() {
        let live = AtomicBool::new(false);
        let stopped = AtomicBool::new(true);
        let net = |reply: fn(u16) -> Reply| Net { arp: Box::new(Vec::new), connect: Box::new(move |_, p| reply(p)), settle: Duration::ZERO };
        let none = net(|_| Reply::None);
        assert!(probe(ip("10.0.0.1"), false, None, &none, &live).is_none());
        assert!(probe(ip("10.0.0.1"), true, None, &none, &live).unwrap().ports.is_empty());
        let refused = net(|p| if p == 22 { Reply::Refused } else { Reply::None });
        assert!(probe(ip("10.0.0.1"), false, None, &refused, &live).unwrap().ports.is_empty());
        let open = net(|p| if p == 22 || p == 8899 { Reply::Open } else { Reply::None });
        let h = probe(ip("10.0.0.1"), false, Some(&"aa:bb:cc:00:11:22".into()), &open, &live).unwrap();
        assert_eq!(h.ports.iter().map(|p| (p.port, p.service.as_str())).collect::<Vec<_>>(), [(22, "ssh"), (8899, "czctl")]);
        assert_eq!(h.mac, "AA:BB:CC:00:11:22", "as nmap writes it");
        assert!(probe(ip("10.0.0.1"), true, None, &open, &stopped).is_none());
    }
}
