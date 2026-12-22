//! The network interfaces that Wireshark on the host can capture from.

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
