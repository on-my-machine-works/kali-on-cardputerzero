//! The network interfaces that Wireshark on the host can capture from, and the ones that the
//! Web KVM listens on in USB mode.

use std::ffi::{CStr, CString};
use std::net::Ipv4Addr;
use std::path::Path;

use serde_json::json;

/// The page puts the name into a shell command.
pub fn is_valid_iface_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || name == "." || name == ".." || bytes[0] == b'-' {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub const USB_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 55, 0, 1);

/// An address of an interface that USB mode trusts. With a new index or address it is another
/// one, as a socket stays bound to the interface that is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Private {
    pub device: CString,
    pub index: u32,
    pub ip: Ipv4Addr,
    pub is_tunnel: bool,
}

impl Private {
    pub fn loopback() -> Self {
        Self { device: c"lo".into(), index: 1, ip: Ipv4Addr::LOCALHOST, is_tunnel: false }
    }

    /// `None` for Wi-Fi, Ethernet and modems. They stay closed in USB mode.
    fn new(device: &CStr, index: u32, ip: Ipv4Addr, is_hardware: bool) -> Option<Self> {
        let name = device.to_str().ok()?;
        let is_tunnel = ["wg", "tun", "tailscale", "ligolo"].iter().any(|t| name.starts_with(t));
        let is_trusted = match name {
            "usb0" => ip == USB_ADDRESS,
            _ => is_tunnel && !is_hardware,
        };
        is_trusted.then(|| Self { device: device.into(), index, ip, is_tunnel })
    }
}

/// The USB port and each tunnel that is up. Loopback is not in it.
pub fn private_addresses() -> Vec<Private> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list` on success, and freeifaddrs below takes it back.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut next = list;
    // SAFETY: each node, its name and its address stay valid until freeifaddrs. An address is
    // read as IPv4 only when its family says so.
    while let Some(node) = unsafe { next.as_ref() } {
        next = node.ifa_next;
        let is_up = node.ifa_flags & libc::IFF_UP as libc::c_uint != 0;
        let is_ipv4 = !node.ifa_addr.is_null()
            && i32::from(unsafe { (*node.ifa_addr).sa_family }) == libc::AF_INET;
        if !is_up || !is_ipv4 {
            continue;
        }
        let device = unsafe { CStr::from_ptr(node.ifa_name) };
        let address = unsafe { (*node.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr };
        let index = unsafe { libc::if_nametoindex(node.ifa_name) };
        let hardware = Path::new("/sys/class/net").join(&*device.to_string_lossy()).join("device");
        let ip = Ipv4Addr::from(address.to_ne_bytes());
        found.extend(Private::new(device, index, ip, hardware.exists()).filter(|_| index != 0));
    }
    // SAFETY: `list` came from getifaddrs, and nothing points into it any more.
    unsafe { libc::freeifaddrs(list) };
    found
}

/// A computer is on the USB cable, and the network port is up. In HOST mode `usb0` can keep its
/// address, so the address alone does not tell.
pub fn is_usb_connected() -> bool {
    is_configured(Path::new("/sys/class/udc"))
        && private_addresses().iter().any(|p| p.ip == USB_ADDRESS && !p.is_tunnel)
}

fn is_configured(controllers: &Path) -> bool {
    std::fs::read_dir(controllers).into_iter().flatten().flatten().any(|udc| {
        std::fs::read_to_string(udc.path().join("state")).is_ok_and(|s| s.trim() == "configured")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetInterface {
    pub name: String,
    pub group: &'static str,
    pub kind: &'static str,
    pub operstate: String,
    pub up: bool,
}

fn is_local_diagnostic(name: &str) -> bool {
    matches!(name, "usb0" | "flipusb0" | "lo")
}

fn local_order(name: &str) -> u8 {
    match name {
        "usb0" => 0,
        "flipusb0" => 1,
        "lo" => 2,
        _ => 3,
    }
}

fn read_arp_type(dir: &Path) -> Option<u32> {
    std::fs::read_to_string(dir.join("type")).ok()?.trim().parse().ok()
}

fn read_iff_up(dir: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(dir.join("flags")) else {
        return false;
    };
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")).unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).is_ok_and(|flags| (flags & 0x1) != 0)
}

fn classify_network(name: &str, dir: &Path) -> &'static str {
    let arp_type = read_arp_type(dir);
    if name.ends_with("mon") || matches!(arp_type, Some(801..=803)) {
        "monitor"
    } else if name.starts_with("wlan") || dir.join("wireless").is_dir() {
        "wifi"
    } else if name.starts_with("lan") || name.starts_with("eth") || name.starts_with("en") {
        "ethernet"
    } else if name.starts_with("wg") || name.starts_with("tun") || name.starts_with("tap") {
        "tunnel"
    } else {
        "other"
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "monitor" => 0,
        "wifi" => 1,
        "ethernet" => 2,
        "tunnel" => 3,
        _ => 4,
    }
}

pub fn enumerate_interfaces_in(root: &Path) -> Vec<NetInterface> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut ifaces = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_valid_iface_name(&name) {
            continue;
        }
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let operstate = std::fs::read_to_string(dir.join("operstate"))
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("unknown"));
        let iff_up = read_iff_up(&dir);
        let up = operstate == "up" || (operstate == "unknown" && iff_up);

        let (group, kind) = if is_local_diagnostic(&name) {
            ("local", if name == "lo" { "loopback" } else { "usb" })
        } else {
            ("network", classify_network(&name, &dir))
        };

        ifaces.push(NetInterface { name, group, kind, operstate, up });
    }

    ifaces.sort_by(|a, b| {
        let ga = u8::from(a.group == "local");
        let gb = u8::from(b.group == "local");
        ga.cmp(&gb).then_with(|| {
            if ga == 0 {
                (!a.up)
                    .cmp(&!b.up)
                    .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
                    .then_with(|| a.name.cmp(&b.name))
            } else {
                local_order(&a.name).cmp(&local_order(&b.name)).then_with(|| a.name.cmp(&b.name))
            }
        })
    });
    ifaces
}

pub fn interfaces_json_in(root: &Path) -> String {
    let items: Vec<_> = enumerate_interfaces_in(root)
        .into_iter()
        .map(|iface| {
            json!({
                "name": iface.name,
                "group": iface.group,
                "kind": iface.kind,
                "operstate": iface.operstate,
                "up": iface.up,
            })
        })
        .collect();
    json!({ "interfaces": items }).to_string()
}

pub fn interfaces_json() -> String {
    interfaces_json_in(Path::new("/sys/class/net"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iface_name_validation_rejects_shell_metacharacters_and_flags() {
        for ok in ["wlan0", "wlan0mon", "eth0.100", "wg-0", "tun_1", "usb0", "flipusb0", "lo"] {
            assert!(is_valid_iface_name(ok), "should accept {ok}");
        }
        for bad in ["", ".", "..", "-i", "wlan0;id", "eth0$(id)", "a/b", "wlan 0", "eth0'"] {
            assert!(!is_valid_iface_name(bad), "should reject {bad}");
        }
    }

    #[test]
    fn usb_mode_trusts_the_usb_port_and_tunnels_only() {
        let role = |name: &CStr, ip: [u8; 4], is_hardware| {
            Private::new(name, 7, ip.into(), is_hardware).map(|p| p.is_tunnel)
        };
        assert_eq!(role(c"usb0", [10, 55, 0, 1], true), Some(false));
        assert_eq!(role(c"usb0", [192, 168, 1, 5], true), None, "an address of somebody else");
        for name in [c"wg0", c"wg-home", c"tun0", c"tun66", c"tailscale0", c"ligolo1"] {
            assert_eq!(role(name, [10, 9, 0, 2], false), Some(true), "{name:?}");
            assert_eq!(role(name, [10, 9, 0, 2], true), None, "{name:?} is a network card");
        }
        for name in [c"wlan0", c"wlx00", c"lan0", c"eth0", c"enp1s0", c"wwan0", c"ppp0", c"usb1"] {
            assert_eq!(role(name, [10, 55, 0, 1], false), None, "{name:?}");
        }
        assert_eq!(role(c"lo", [127, 0, 0, 1], false), None);
    }

    #[test]
    fn only_a_configured_controller_has_a_computer() {
        let udc = std::env::temp_dir().join(format!("cz-udc-test-{}", std::process::id()));
        assert!(!is_configured(&udc), "no controller");
        std::fs::create_dir_all(udc.join("3f980000.usb")).unwrap();
        for (state, is_connected) in
            [("configured\n", true), ("not attached\n", false), ("suspended\n", false), ("", false)]
        {
            std::fs::write(udc.join("3f980000.usb/state"), state).unwrap();
            assert_eq!(is_configured(&udc), is_connected, "{state}");
        }
        std::fs::remove_dir_all(&udc).unwrap();
    }

    #[test]
    fn enumerates_and_prioritizes_active_network_and_monitor_interfaces() {
        let td = std::env::temp_dir().join(format!("cz-netif-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&td);
        std::fs::create_dir_all(&td).unwrap();

        let make = |name: &str, operstate: &str, flags: &str, arp_type: Option<&str>| {
            let d = td.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("operstate"), format!("{operstate}\n")).unwrap();
            std::fs::write(d.join("flags"), format!("{flags}\n")).unwrap();
            if let Some(t) = arp_type {
                std::fs::write(d.join("type"), format!("{t}\n")).unwrap();
            }
        };

        make("lo", "unknown", "0x9", Some("772"));
        make("usb0", "up", "0x1003", Some("1"));
        make("flipusb0", "down", "0x1002", Some("1"));
        make("eth0", "down", "0x1002", Some("1"));
        make("wlan0", "up", "0x1003", Some("1"));
        make("wlan0mon", "unknown", "0x1003", Some("803"));
        make("wg0", "unknown", "0xd1", Some("65534"));
        make("bad;iface", "up", "0x1003", Some("1"));

        let list = enumerate_interfaces_in(&td);
        let names: Vec<&str> = list.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["wlan0mon", "wlan0", "wg0", "eth0", "usb0", "flipusb0", "lo"]);
        assert_eq!(list[0].group, "network");
        assert_eq!(list[0].kind, "monitor");
        assert!(list[0].up);
        assert_eq!(list[1].kind, "wifi");
        assert!(list[1].up);
        assert_eq!(list[2].kind, "tunnel");
        assert!(list[2].up);
        assert_eq!(list[3].kind, "ethernet");
        assert!(!list[3].up);
        assert_eq!(list[4].group, "local");
        assert_eq!(list[5].group, "local");
        assert_eq!(list[6].group, "local");

        let _ = std::fs::remove_dir_all(&td);
    }
}
