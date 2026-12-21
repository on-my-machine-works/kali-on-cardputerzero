//! What the device is doing around an app: Stealth Mode, remote viewers
//! (Web KVM :8899, SSH, VNC :5900) and interface addressing.
//!
//! Every probe reads files only (no subprocess), so it is cheap enough to
//! poll once a second from the UI thread.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

fn env_flag(name: &str) -> Option<bool> {
    let v = std::env::var(name).ok()?;
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}

/// Parse `STEALTH_MODE=on` out of `/etc/default/cz-stealth` text.
pub fn parse_stealth(text: &str) -> bool {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("STEALTH_MODE="))
        .next_back()
        .map(|v| v.trim().trim_matches('"').trim_matches('\'') == "on")
        .unwrap_or(false)
}

/// System Stealth Mode (`cz-stealth on`). Active probe softkeys must render
/// `[LOCKED]` while this is true. Override with `CZ_STEALTH=on|off` or
/// `CZ_STEALTH_FILE=/path`.
pub fn stealth_active() -> bool {
    if let Some(v) = env_flag("CZ_STEALTH") {
        return v;
    }
    let path = std::env::var_os("CZ_STEALTH_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/default/cz-stealth"));
    std::fs::read_to_string(path).map(|t| parse_stealth(&t)).unwrap_or(false)
}

/// TCP sockets from `/proc/net/tcp{,6}` text: (local_port, remote_port, state).
pub fn parse_proc_tcp(text: &str) -> Vec<(u16, u16, u8)> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let _sl = f.next()?;
            let local = f.next()?;
            let remote = f.next()?;
            let st = f.next()?;
            let lp = u16::from_str_radix(local.rsplit(':').next()?, 16).ok()?;
            let rp = u16::from_str_radix(remote.rsplit(':').next()?, 16).ok()?;
            let st = u8::from_str_radix(st, 16).ok()?;
            Some((lp, rp, st))
        })
        .collect()
}

const TCP_ESTABLISHED: u8 = 0x01;
const TCP_LISTEN: u8 = 0x0A;

fn tcp_sockets(proc_root: &Path) -> Vec<(u16, u16, u8)> {
    ["net/tcp", "net/tcp6"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(proc_root.join(f)).ok())
        .flat_map(|t| parse_proc_tcp(&t))
        .collect()
}

/// Which remote-viewing channels are live right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Remote {
    pub ssh: bool,
    pub web_kvm: bool,
    pub vnc: bool,
}

impl Remote {
    pub fn any(&self) -> bool {
        self.ssh || self.web_kvm || self.vnc
    }
}

/// Probe SSH (:22 established), Web KVM (:8899 listening or pref not `off`)
/// and VNC (:5900 established). Override with `CZ_REMOTE=on|off`.
pub fn remote_viewers() -> Remote {
    if let Some(v) = env_flag("CZ_REMOTE") {
        return Remote { ssh: v, web_kvm: v, vnc: v };
    }
    remote_viewers_in(Path::new("/proc"))
}

pub fn remote_viewers_in(proc_root: &Path) -> Remote {
    let socks = tcp_sockets(proc_root);
    let est = |p: u16| socks.iter().any(|&(lp, _, st)| lp == p && st == TCP_ESTABLISHED);
    let listen = |p: u16| socks.iter().any(|&(lp, _, st)| lp == p && st == TCP_LISTEN);
    let kvm_pref = crate::theme::config_pref("web_kvm_mode")
        .map(|v| matches!(v.trim(), "usb" | "lan"))
        .unwrap_or(false);
    Remote {
        ssh: est(22) || std::env::var_os("SSH_CONNECTION").is_some(),
        web_kvm: listen(8899) || kvm_pref,
        vnc: est(5900),
    }
}

/// An interface's IPv4 address and prefix length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfAddr {
    pub name: String,
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

impl IfAddr {
    /// Network in CIDR notation, e.g. `10.0.20.0/24`.
    pub fn cidr(&self) -> String {
        network_cidr(self.addr, self.prefix)
    }
}

/// `10.0.20.42`, 24 -> `10.0.20.0/24`.
pub fn network_cidr(addr: Ipv4Addr, prefix: u8) -> String {
    let p = prefix.min(32);
    let mask: u32 = if p == 0 { 0 } else { u32::MAX << (32 - p) };
    format!("{}/{}", Ipv4Addr::from(u32::from(addr) & mask), p)
}

/// IPv4 addresses of every interface (getifaddrs), loopback excluded.
pub fn ipv4_addrs() -> Vec<IfAddr> {
    let mut out = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 {
            return out;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            if name == "lo" {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let prefix = if ifa.ifa_netmask.is_null() {
                32
            } else {
                let m = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                u32::from_be(m.sin_addr.s_addr).count_ones() as u8
            };
            out.push(IfAddr { name, addr, prefix });
        }
        libc::freeifaddrs(ifap);
    }
    out
}

/// First IPv4 address of `iface`.
pub fn iface_ipv4(iface: &str) -> Option<IfAddr> {
    ipv4_addrs().into_iter().find(|a| a.name == iface)
}

/// Default-route interface from `/proc/net/route` text.
pub fn parse_default_route(text: &str) -> Option<(String, Ipv4Addr)> {
    text.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() > 2 && f[1] == "00000000" {
            let gw = u32::from_str_radix(f[2], 16).ok()?;
            // /proc/net/route stores addresses little-endian on every arch.
            Some((f[0].to_string(), Ipv4Addr::from(gw.swap_bytes())))
        } else {
            None
        }
    })
}

/// The default-route interface and gateway.
pub fn default_route() -> Option<(String, Ipv4Addr)> {
    std::fs::read_to_string("/proc/net/route").ok().and_then(|t| parse_default_route(&t))
}

/// Network interfaces from /sys/class/net (no `lo`), sorted.
pub fn interfaces() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(sys_net())
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n != "lo").collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The built-in Ethernet port. The image names it with
/// `/etc/systemd/network/10-cz-lan0.link`, so a USB adapter plugged in at boot
/// cannot take its name.
pub const LAN: &str = "lan0";

/// `names` in the order a wired tool offers them: the built-in port, other wired
/// ports (`eth*`, `en*`), the USB gadget, Wi-Fi, then the rest. The sort is
/// stable, so each group keeps its own order.
pub fn wired_first(mut names: Vec<String>) -> Vec<String> {
    names.sort_by_key(|n| match n.as_str() {
        LAN => 0,
        n if n.starts_with("lan") || n.starts_with("eth") || n.starts_with("en") => 1,
        n if n.starts_with("usb") => 2,
        n if n.starts_with("wl") => 3,
        _ => 4,
    });
    names
}

fn sys_net() -> PathBuf {
    std::env::var_os("CZ_SYS_NET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/class/net"))
}

/// Read `/sys/class/net/<iface>/<attr>` (override root with `CZ_SYS_NET`).
pub fn sys_attr(iface: &str, attr: &str) -> Option<String> {
    std::fs::read_to_string(sys_net().join(iface).join(attr)).ok().map(|s| s.trim().to_string())
}

/// `/sys/class/net/<iface>/statistics/<counter>`.
pub fn iface_counter(iface: &str, counter: &str) -> Option<u64> {
    sys_attr(iface, &format!("statistics/{counter}"))?.parse().ok()
}

/// Physical link state from sysfs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub carrier: bool,
    pub operstate: String,
    pub speed_mbps: Option<u32>,
    pub duplex: String,
    pub mac: String,
}

impl Link {
    /// `100M Full`, `10M Half`, `No carrier`.
    pub fn summary(&self) -> String {
        if !self.carrier {
            return "No carrier".into();
        }
        let d = match self.duplex.as_str() {
            "full" => "Full",
            "half" => "Half",
            _ => "?",
        };
        match self.speed_mbps {
            Some(s) if s >= 1000 => format!("{}G {d}", s / 1000),
            Some(s) => format!("{s}M {d}"),
            None => format!("Up {d}"),
        }
    }
}

pub fn link(iface: &str) -> Link {
    Link {
        carrier: sys_attr(iface, "carrier").as_deref() == Some("1"),
        operstate: sys_attr(iface, "operstate").unwrap_or_default(),
        speed_mbps: sys_attr(iface, "speed")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|&s| s > 0)
            .map(|s| s as u32),
        duplex: sys_attr(iface, "duplex").unwrap_or_default(),
        mac: sys_attr(iface, "address").unwrap_or_default(),
    }
}

/// `$HOME`, defaulting to the image's `kali` user.
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/home/kali"))
}

/// `~/captures/<sub>`, created on demand.
pub fn captures_dir(sub: &str) -> std::io::Result<PathBuf> {
    let base = match std::env::var_os("CZ_CAPTURES_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            cz_hub::vault::check()?;
            home().join("captures")
        }
    };
    let dir = base.join(sub);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn save_error(what: &str, why: &str, max: usize) -> String {
    if why == cz_hub::vault::LOCKED {
        return why.into();
    }
    crate::fit(&format!("{what}: {why}"), max)
}

/// Compact UTC timestamp for file names: `20261203-153000`.
pub fn stamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    stamp(secs)
}

pub fn stamp(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// RFC 3339 UTC: `2026-12-03T15:30:00Z`.
pub fn rfc3339(unix: u64) -> String {
    let (y, mo, d, h, mi, s) = civil(unix);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Unix seconds -> (year, month, day, hour, min, sec), proleptic Gregorian UTC.
pub fn civil(unix: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    // Howard Hinnant's days_from_civil inverse.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (rem / 3600) as u32, ((rem % 3600) / 60) as u32, (rem % 60) as u32)
}

/// Whether the app is hosted under `czctl` with an active `/keyboard` IPC socket.
pub fn has_host_keyboard() -> bool {
    std::env::var_os("FLIPCTL_SOCKET").is_some_and(|p| !p.is_empty())
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn parse_keyboard_json(body: &str) -> std::io::Result<Option<String>> {
    let trimmed = body.trim();
    let idx = trimmed.find("\"text\"").ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing text field")
    })?;
    let rest = trimmed[idx + 6..].trim_start();
    let rest = rest
        .strip_prefix(':')
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "missing colon"))?
        .trim_start();
    if rest.starts_with("null") {
        return Ok(None);
    }
    let mut chars = rest.chars();
    if chars.next() != Some('"') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "expected string"));
    }
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Ok(Some(out)),
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                    if let Ok(cp) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(cp) {
                            out.push(ch);
                        }
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            other => out.push(other),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "unterminated string"))
}

/// Ask `czctl` over `$FLIPCTL_SOCKET` to display its native 46-key text input
/// overlay. Call from a background thread so the Slint UI thread never blocks.
pub fn request_host_keyboard(title: &str, initial: &str) -> std::io::Result<Option<String>> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let sock = std::env::var_os("FLIPCTL_SOCKET")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "FLIPCTL_SOCKET unset"))?;
    let mut stream = UnixStream::connect(&sock)?;
    let req = format!(
        "POST /keyboard?title={}&text={} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
        percent_encode(title),
        percent_encode(initial),
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    let body = resp.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(resp.as_str());
    parse_keyboard_json(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_keyboard_json_and_encoding() {
        assert_eq!(percent_encode("Send Msg?"), "Send%20Msg%3F");
        assert_eq!(parse_keyboard_json(r#"{"text":null}"#).unwrap(), None);
        assert_eq!(
            parse_keyboard_json(r#"{"text":"hi \"mesh\" \\ ok"}"#).unwrap(),
            Some("hi \"mesh\" \\ ok".into())
        );
    }

    #[test]
    fn a_locked_vault_is_named_in_full() {
        let said = save_error("Freeze", cz_hub::vault::LOCKED, 17);
        assert_eq!(said, cz_hub::vault::LOCKED);
        assert_eq!(
            crate::geometry::fit_title_px(&said, crate::screen::TOAST_PX),
            said,
            "apply_screen cuts it"
        );
        assert_eq!(save_error("Freeze", "No space left on device", 17).chars().count(), 17);
    }

    #[test]
    fn stealth_file() {
        assert!(parse_stealth("# x\nSTEALTH_MODE=on\n"));
        assert!(parse_stealth("STEALTH_MODE=\"on\""));
        assert!(!parse_stealth("STEALTH_MODE=off"));
        assert!(!parse_stealth(""));
        assert!(!parse_stealth("STEALTH_MODE=on\nSTEALTH_MODE=off"));
    }

    #[test]
    fn proc_tcp_parsing() {
        let t = "  sl  local_address rem_address   st\n   0: 0100007F:22C3 00000000:0000 0A 0\n   1: 2A00000A:0016 0500000A:D431 01 0\n";
        let s = parse_proc_tcp(t);
        assert_eq!(s, vec![(8899, 0, 0x0A), (22, 54321, 0x01)]);
    }

    #[test]
    fn default_route_parsing() {
        let t = "Iface\tDestination\tGateway \tFlags\neth0\t00000000\t0114000A\t0003\neth0\t0014000A\t00000000\t0001\n";
        assert_eq!(parse_default_route(t), Some(("eth0".into(), Ipv4Addr::new(10, 0, 20, 1))));
    }

    #[test]
    fn cidr_math() {
        assert_eq!(network_cidr(Ipv4Addr::new(10, 0, 20, 42), 24), "10.0.20.0/24");
        assert_eq!(network_cidr(Ipv4Addr::new(10, 55, 0, 1), 30), "10.55.0.0/30");
        assert_eq!(network_cidr(Ipv4Addr::new(1, 2, 3, 4), 0), "0.0.0.0/0");
    }

    #[test]
    fn clock() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_796_311_800), "2026-12-03T15:30:00Z");
        assert_eq!(stamp(1_796_311_800), "20261203-153000");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn wired_ports_come_first() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let got = wired_first(names(&["eth0", "lan0", "ppp0", "usb0", "wlan0", "enx001122334455"]));
        assert_eq!(got, names(&["lan0", "eth0", "enx001122334455", "usb0", "wlan0", "ppp0"]));
        assert_eq!(wired_first(names(&["wlan0", "usb0"])), names(&["usb0", "wlan0"]));
    }

    #[test]
    fn link_summary() {
        let l = Link {
            carrier: true,
            speed_mbps: Some(100),
            duplex: "full".into(),
            ..Default::default()
        };
        assert_eq!(l.summary(), "100M Full");
        assert_eq!(Link::default().summary(), "No carrier");
    }
}
