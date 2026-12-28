//! Full `tshark -T ek` frames -> what a switch port tells a silent listener:
//! LLDP / CDP neighbours, 802.1Q tags, STP root, EAPOL, ARP senders, DHCP.

use serde::Serialize;
use serde_json::Value;

/// Longer than `state::EAPOL_WAIT_S`, with room for a slow start of tshark.
pub const CAPTURE_DURATION_S: &str = "65";
pub const CAPTURE_MAX_PACKETS: &str = "4000";
/// `tshark -M`: forget the dissection state this often, so its memory stays small.
pub const TSHARK_RESET_PACKETS: &str = "500";
pub const DUMPCAP_FILESIZE_KB: &str = "2048";

/// Read-only capture filter: LLDP, CDP, EAPOL, STP, ARP and DHCP, untagged or
/// tagged. (STP is 802.3/LLC, so it needs its own `ether dst` clause.)
pub const CAPTURE_FILTER: &str = "ether proto 0x88cc or ether host 01:00:0c:cc:cc:cc or ether proto 0x888e \
or ether dst 01:80:c2:00:00:00 or arp or udp port 67 or udp port 68 \
or (vlan and (ether proto 0x88cc or ether host 01:00:0c:cc:cc:cc or ether proto 0x888e \
or ether dst 01:80:c2:00:00:00 or arp or udp port 67 or udp port 68))";

/// `tshark` argv: passive (`-n`, no name lookups), full EK records.
pub fn tshark_argv(iface: &str) -> Vec<String> {
    [
        "tshark",
        "-i",
        iface,
        "-n",
        "-l",
        "-Q",
        "-M",
        TSHARK_RESET_PACKETS,
        "-a",
        &format!("duration:{CAPTURE_DURATION_S}"),
        "-c",
        CAPTURE_MAX_PACKETS,
        "-o",
        "tcp.desegment_tcp_streams:FALSE",
        "-o",
        "ip.defragment:FALSE",
        "-f",
        CAPTURE_FILTER,
        "-T",
        "ek",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// A 2 MiB `.pcapng` snippet of the same frames, for `Save`.
pub fn dumpcap_argv(iface: &str, path: &str) -> Vec<String> {
    [
        "dumpcap",
        "-q",
        "-i",
        iface,
        "-f",
        CAPTURE_FILTER,
        "-a",
        &format!("duration:{CAPTURE_DURATION_S}"),
        "-a",
        &format!("filesize:{DUMPCAP_FILESIZE_KB}"),
        "-c",
        CAPTURE_MAX_PACKETS,
        "-w",
        path,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// A neighbour switch as LLDP or CDP describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Neighbor {
    pub proto: &'static str,
    pub name: String,
    pub chassis: String,
    pub port_id: String,
    pub port_desc: String,
    pub mgmt_ip: String,
    pub native_vlan: Option<u16>,
    pub vlan_name: String,
    pub voice_vlan: Option<u16>,
    pub caps: String,
    pub platform: String,
    pub vtp_domain: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Stp {
    pub version: &'static str,
    pub root_prio: u32,
    pub root_ext: u32,
    pub root_mac: String,
    pub bridge_prio: u32,
    pub bridge_mac: String,
    pub root_cost: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Dhcp {
    /// 2 offer, 5 ack, 6 nak, 1 discover, 3 request.
    pub msg: u8,
    pub server: String,
    pub your_ip: String,
    pub mask: String,
    pub router: String,
    pub dns: String,
    pub lease_s: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub t: f64,
    pub src_mac: String,
    pub dst_mac: String,
    pub vlan: Option<u16>,
    pub lldp: Option<Neighbor>,
    pub cdp: Option<Neighbor>,
    pub stp: Option<Stp>,
    /// (EAPOL version, EAP code, EAP type)
    pub eapol: Option<(u8, Option<u8>, Option<u8>)>,
    /// (sender ip, sender mac)
    pub arp: Option<(String, String)>,
    pub dhcp: Option<Dhcp>,
}

/// First value of `key` in `layer` as text (EK gives strings, numbers,
/// booleans or arrays of them).
fn s(layer: Option<&Value>, key: &str) -> Option<String> {
    let v = layer?.get(key)?;
    let v = match v {
        Value::Array(a) => a.first()?,
        v => v,
    };
    match v {
        Value::String(x) => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn n<T: std::str::FromStr>(layer: Option<&Value>, key: &str) -> Option<T> {
    s(layer, key)?.parse().ok()
}

/// LLDP system capabilities (IEEE 802.1AB bit order).
pub fn lldp_caps(bits: u32) -> String {
    const NAMES: [&str; 8] = ["Other", "Repeater", "Bridge", "WLAN-AP", "Router", "Phone", "DOCSIS", "Station"];
    caps(bits, &NAMES)
}

/// CDP capabilities.
pub fn cdp_caps(bits: u32) -> String {
    const NAMES: [&str; 8] = ["Router", "TB-Bridge", "SR-Bridge", "Switch", "Host", "IGMP", "Repeater", "Phone"];
    caps(bits, &NAMES)
}

fn caps(bits: u32, names: &[&str]) -> String {
    names.iter().enumerate().filter(|(i, _)| bits & (1 << i) != 0).map(|(_, n)| *n).collect::<Vec<_>>().join(",")
}

/// Parse one EK line; `None` for index lines.
pub fn parse_frame(line: &str) -> Option<Frame> {
    if !line.contains("\"layers\"") {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let ts_ms: f64 = v.get("timestamp").and_then(Value::as_str).and_then(|t| t.parse().ok()).unwrap_or(0.0);
    let l = v.get("layers")?;
    let eth = l.get("eth");
    let mut f = Frame {
        t: ts_ms / 1000.0,
        src_mac: s(eth, "eth_eth_src").unwrap_or_default(),
        dst_mac: s(eth, "eth_eth_dst").unwrap_or_default(),
        vlan: n(l.get("vlan"), "vlan_vlan_id"),
        ..Default::default()
    };
    if let Some(x) = l.get("lldp") {
        let x = Some(x);
        f.lldp = Some(Neighbor {
            proto: "LLDP",
            name: s(x, "lldp_lldp_tlv_system_name").unwrap_or_default(),
            chassis: s(x, "lldp_lldp_chassis_id_mac").or_else(|| s(x, "lldp_lldp_chassis_id")).unwrap_or_default(),
            port_id: s(x, "lldp_lldp_port_id").unwrap_or_default(),
            port_desc: s(x, "lldp_lldp_port_desc").unwrap_or_default(),
            mgmt_ip: s(x, "lldp_lldp_mgn_addr_ip4").or_else(|| s(x, "lldp_lldp_mgn_addr_ip6")).unwrap_or_default(),
            native_vlan: n(x, "lldp_lldp_ieee_802_1_port_vlan_id"),
            vlan_name: s(x, "lldp_lldp_ieee_802_1_vlan_name").unwrap_or_default(),
            voice_vlan: n(x, "lldp_lldp_media_vlan_id"),
            caps: n(x, "lldp_lldp_tlv_enable_system_cap").or_else(|| n(x, "lldp_lldp_tlv_system_cap")).map(lldp_caps).unwrap_or_default(),
            platform: s(x, "lldp_lldp_tlv_system_desc").unwrap_or_default(),
            vtp_domain: String::new(),
        });
    }
    if let Some(x) = l.get("cdp") {
        let x = Some(x);
        f.cdp = Some(Neighbor {
            proto: "CDP",
            name: s(x, "cdp_cdp_deviceid").unwrap_or_default(),
            chassis: f.src_mac.clone(),
            port_id: s(x, "cdp_cdp_portid").unwrap_or_default(),
            port_desc: String::new(),
            mgmt_ip: s(x, "cdp_cdp_nrgyz_ip_address").unwrap_or_default(),
            native_vlan: n(x, "cdp_cdp_native_vlan"),
            vlan_name: String::new(),
            voice_vlan: n(x, "cdp_cdp_voice_vlan"),
            caps: n(x, "cdp_cdp_capabilities").map(cdp_caps).unwrap_or_default(),
            platform: s(x, "cdp_cdp_platform").unwrap_or_default(),
            vtp_domain: s(x, "cdp_cdp_vtp_management_domain").unwrap_or_default(),
        });
    }
    if let Some(x) = l.get("stp") {
        let x = Some(x);
        f.stp = Some(Stp {
            version: match n::<u8>(x, "stp_stp_version") {
                Some(0) => "STP",
                Some(2) => "RSTP",
                Some(3) => "MSTP",
                _ => "STP?",
            },
            root_prio: n(x, "stp_stp_root_prio").unwrap_or(0),
            root_ext: n(x, "stp_stp_root_ext").unwrap_or(0),
            root_mac: s(x, "stp_stp_root_hw").unwrap_or_default(),
            bridge_prio: n(x, "stp_stp_bridge_prio").unwrap_or(0),
            bridge_mac: s(x, "stp_stp_bridge_hw").unwrap_or_default(),
            root_cost: n(x, "stp_stp_root_cost").unwrap_or(0),
        });
    }
    if let Some(x) = l.get("eapol") {
        let e = l.get("eap");
        f.eapol = Some((n(Some(x), "eapol_eapol_version").unwrap_or(0), n(e, "eap_eap_code"), n(e, "eap_eap_type")));
    }
    if let Some(x) = l.get("arp") {
        let x = Some(x);
        if let (Some(ip), Some(mac)) = (s(x, "arp_arp_src_proto_ipv4"), s(x, "arp_arp_src_hw_mac")) {
            f.arp = Some((ip, mac));
        }
    }
    if let Some(x) = l.get("dhcp") {
        let x = Some(x);
        f.dhcp = Some(Dhcp {
            msg: n(x, "dhcp_dhcp_option_dhcp").unwrap_or(0),
            server: s(x, "dhcp_dhcp_option_dhcp_server_id").or_else(|| s(l.get("ip"), "ip_ip_src")).unwrap_or_default(),
            your_ip: s(x, "dhcp_dhcp_ip_your").unwrap_or_default(),
            mask: s(x, "dhcp_dhcp_option_subnet_mask").unwrap_or_default(),
            router: s(x, "dhcp_dhcp_option_router").unwrap_or_default(),
            dns: s(x, "dhcp_dhcp_option_domain_name_server").unwrap_or_default(),
            lease_s: n(x, "dhcp_dhcp_option_ip_address_lease_time"),
        });
    }
    Some(f)
}

/// Interface state from `ip -j link show dev <iface>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IpLink {
    pub name: String,
    pub operstate: String,
    pub lower_up: bool,
    pub mac: String,
    pub permaddr: Option<String>,
    pub mtu: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LeaseInfo {
    pub ip: String,
    pub prefix: Option<u8>,
    pub gateway: Option<String>,
}

/// Lowercase with colons, or `None` for a zero, broadcast or multicast address.
pub fn normalize_unicast_mac(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let sep = if trimmed.contains(':') && !trimmed.contains('-') {
        ':'
    } else if trimmed.contains('-') && !trimmed.contains(':') {
        '-'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut bytes = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        bytes[i] = u8::from_str_radix(part, 16).ok()?;
    }
    if bytes == [0; 6] || bytes == [0xff; 6] || (bytes[0] & 0x01) != 0 {
        return None;
    }
    Some(format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
    ))
}

/// The last three octets, for the status badge.
pub fn mac_suffix(mac: &str) -> String {
    let norm = mac.trim().replace('-', ":").to_ascii_lowercase();
    let parts: Vec<&str> = norm.split(':').collect();
    if parts.len() == 6 {
        format!("{}:{}:{}", parts[3], parts[4], parts[5])
    } else {
        norm
    }
}

/// RFC 7844: no `-H`, `-F` or system config, so the hostname is never sent.
pub fn dhclient_rfc7844_argv(iface: &str, lease_path: &str, pid_path: &str) -> Vec<String> {
    ["dhclient", "-1", "-4", "-cf", "/dev/null", "-lf", lease_path, "-pf", pid_path, iface]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// RFC 7844: no `-h` or `/etc/dhcpcd.conf`, so the hostname is never sent.
pub fn dhcpcd_rfc7844_argv(iface: &str) -> Vec<String> {
    ["dhcpcd", "-1", "-4", "-t", "20", "-f", "/dev/null", "-F", "disable", iface]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn guard_argv(helper: &str, action: &str, iface: &str, mac: Option<&str>) -> Vec<String> {
    let mut v = vec!["sudo".to_string(), "-n".to_string(), helper.to_string(), action.to_string(), iface.to_string()];
    if let Some(m) = mac {
        v.push(m.to_string());
    }
    v
}

/// The bare IPv4 line, and the optional `cidr=<ip>/<prefix>` and `gw=<ip>` lines.
pub fn parse_lease_output(stdout: &str) -> Option<LeaseInfo> {
    let mut ip: Option<String> = None;
    let mut prefix: Option<u8> = None;
    let mut gateway: Option<String> = None;
    for line in stdout.lines().map(str::trim) {
        if let Some(cidr) = line.strip_prefix("cidr=") {
            if let Some((addr, p)) = cidr.split_once('/') {
                if let (Ok(parsed_ip), Ok(parsed_p)) = (addr.parse::<std::net::Ipv4Addr>(), p.parse::<u8>()) {
                    if parsed_p <= 32 {
                        if ip.is_none() {
                            ip = Some(parsed_ip.to_string());
                        }
                        prefix = Some(parsed_p);
                    }
                }
            }
        } else if let Some(gw) = line.strip_prefix("gw=") {
            if let Ok(parsed_gw) = gw.parse::<std::net::Ipv4Addr>() {
                gateway = Some(parsed_gw.to_string());
            }
        } else if ip.is_none() {
            if let Ok(parsed_ip) = line.parse::<std::net::Ipv4Addr>() {
                ip = Some(parsed_ip.to_string());
            }
        }
    }
    ip.map(|ip| LeaseInfo { ip, prefix, gateway })
}

pub fn parse_guard_permaddr(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("permaddr="))
        .and_then(normalize_unicast_mac)
}

pub fn parse_ip_link(json: &str) -> Option<IpLink> {
    let v: Value = serde_json::from_str(json).ok()?;
    let x = v.as_array()?.first()?;
    Some(IpLink {
        name: x.get("ifname")?.as_str()?.to_string(),
        operstate: x.get("operstate").and_then(Value::as_str).unwrap_or("").to_string(),
        lower_up: x.get("flags").and_then(Value::as_array).is_some_and(|f| f.iter().any(|f| f == "LOWER_UP")),
        mac: x.get("address").and_then(Value::as_str).unwrap_or("").to_string(),
        permaddr: x.get("permaddr").and_then(Value::as_str).and_then(normalize_unicast_mac),
        mtu: x.get("mtu").and_then(Value::as_u64).unwrap_or(0) as u32,
    })
}

/// `255.255.255.0` -> 24.
pub fn mask_prefix(mask: &str) -> Option<u8> {
    let m: std::net::Ipv4Addr = mask.parse().ok()?;
    let bits = u32::from(m);
    (bits.leading_ones() + bits.trailing_zeros() == 32).then_some(bits.leading_ones() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    fn frames() -> Vec<Frame> {
        read_fixture("jack/tshark_ek_passive.jsonl").unwrap().lines().filter_map(parse_frame).collect()
    }

    #[test]
    fn lldp_and_cdp_neighbours() {
        let f = frames();
        assert_eq!(f.len(), 14);
        let l = f.iter().find_map(|x| x.lldp.clone()).unwrap();
        assert_eq!(l.name, "core-sw1.corp.lan");
        assert_eq!(l.port_id, "Gi1/0/24");
        assert_eq!(l.mgmt_ip, "10.0.20.2");
        assert_eq!((l.native_vlan, l.voice_vlan), (Some(20), Some(120)));
        assert_eq!(l.vlan_name, "DATA");
        assert_eq!(l.caps, "Bridge,Router");
        let c = f.iter().find_map(|x| x.cdp.clone()).unwrap();
        assert_eq!((c.name.as_str(), c.port_id.as_str()), ("core-sw1", "GigabitEthernet1/0/24"));
        assert_eq!(c.platform, "cisco WS-C3850-48P");
        assert_eq!(c.caps, "Router,Switch,IGMP");
        assert_eq!(c.vtp_domain, "CORP");
        assert!((f[0].t - 1_796_313_600.0).abs() < 0.001);
    }

    #[test]
    fn stp_eapol_vlan_arp_dhcp() {
        let f = frames();
        let stp = f.iter().find_map(|x| x.stp.clone()).unwrap();
        assert_eq!((stp.version, stp.root_prio, stp.root_ext), ("RSTP", 24576, 20));
        assert_eq!(f.iter().find_map(|x| x.eapol), Some((2, Some(1), Some(1))));
        let mut vlans: Vec<u16> = f.iter().filter_map(|x| x.vlan).collect();
        vlans.sort();
        vlans.dedup();
        assert_eq!(vlans, vec![20, 30]);
        assert!(f.iter().any(|x| x.arp.as_ref().is_some_and(|a| a.0 == "10.0.20.1")));
        let d = f.iter().find_map(|x| x.dhcp.clone()).unwrap();
        assert_eq!((d.msg, d.server.as_str(), d.your_ip.as_str(), d.router.as_str()), (2, "10.0.20.1", "10.0.20.77", "10.0.20.1"));
        assert_eq!(mask_prefix(&d.mask), Some(24));
        assert_eq!(d.lease_s, Some(86400));
    }

    #[test]
    fn ip_link_and_helpers() {
        let l = parse_ip_link(&read_fixture("jack/ip_link_eth0.json").unwrap()).unwrap();
        assert_eq!((l.operstate.as_str(), l.lower_up, l.mtu), ("UP", true, 1500));
        assert_eq!(l.mac, "52:54:00:f6:8a:7a");
        assert_eq!(l.permaddr, None);
        let with_perm = r#"[{"ifname":"lan0","operstate":"UP","flags":["UP","LOWER_UP"],"address":"00:50:56:AA:30:07","permaddr":"B8:27:EB:11:22:33","mtu":1500}]"#;
        let lp = parse_ip_link(with_perm).unwrap();
        assert_eq!(lp.permaddr.as_deref(), Some("b8:27:eb:11:22:33"));
        assert_eq!(mask_prefix("255.255.240.0"), Some(20));
        assert_eq!(mask_prefix("255.0.255.0"), None);
        assert!(tshark_argv("eth0").contains(&CAPTURE_FILTER.to_string()));
        assert!(!CAPTURE_FILTER.ends_with("or vlan"), "bare vlan clause would capture bulk trunk traffic");
    }

    #[test]
    fn mac_normalization_rejects_invalid_and_multicast() {
        assert_eq!(normalize_unicast_mac("00:50:56:AA:30:07").as_deref(), Some("00:50:56:aa:30:07"));
        assert_eq!(normalize_unicast_mac("3C-22-FB-11-22-33").as_deref(), Some("3c:22:fb:11:22:33"));
        assert_eq!(mac_suffix("00:50:56:AA:30:07"), "aa:30:07");
        for bad in [
            "",
            "00:00:00:00:00:00",
            "ff:ff:ff:ff:ff:ff",
            "01:80:c2:00:00:0e",
            "01:00:0c:cc:cc:cc",
            "33:33:00:00:00:01",
            "00:50:56-aa:30:07",
            "00:50:56:aa:30",
            "zz:50:56:aa:30:07",
        ] {
            assert_eq!(normalize_unicast_mac(bad), None, "expected reject for {bad:?}");
        }
    }

    #[test]
    fn rfc7844_dhcp_argv_omits_hostname_options() {
        let dhc = dhclient_rfc7844_argv("lan0", "/run/dhclient.lease", "/run/dhclient.pid");
        assert_eq!(dhc, ["dhclient", "-1", "-4", "-cf", "/dev/null", "-lf", "/run/dhclient.lease", "-pf", "/run/dhclient.pid", "lan0"]);
        for forbidden in ["-H", "-h", "--hostname", "-F"] {
            assert!(!dhc.iter().any(|a| a == forbidden), "dhclient must omit {forbidden}: {dhc:?}");
        }
        assert!(!dhc.iter().any(|a| a.contains("host-name")));

        let lcd = dhcpcd_rfc7844_argv("lan0");
        assert_eq!(lcd, ["dhcpcd", "-1", "-4", "-t", "20", "-f", "/dev/null", "-F", "disable", "lan0"]);
        for forbidden in ["-h", "--hostname", "-H"] {
            assert!(!lcd.iter().any(|a| a == forbidden), "dhcpcd must omit {forbidden}: {lcd:?}");
        }

        let ga = guard_argv("/usr/bin/cz-jack-guard", "clone", "lan0", Some("00:50:56:aa:30:07"));
        assert_eq!(ga, ["sudo", "-n", "/usr/bin/cz-jack-guard", "clone", "lan0", "00:50:56:aa:30:07"]);
    }

    #[test]
    fn lease_and_permaddr_output_parsing() {
        let simple = parse_lease_output("10.0.20.77\n").unwrap();
        assert_eq!(simple, LeaseInfo { ip: "10.0.20.77".into(), prefix: None, gateway: None });
        let full = parse_lease_output("10.0.30.42\ncidr=10.0.30.42/24\ngw=10.0.30.1\n").unwrap();
        assert_eq!(full, LeaseInfo { ip: "10.0.30.42".into(), prefix: Some(24), gateway: Some("10.0.30.1".into()) });
        assert_eq!(parse_lease_output("not-an-ip\n"), None);
        assert_eq!(parse_guard_permaddr("guarded\npermaddr=B8:27:EB:11:22:33\n").as_deref(), Some("b8:27:eb:11:22:33"));
        assert_eq!(parse_guard_permaddr("guarded\npermaddr=01:80:c2:00:00:0e\n"), None);
    }

    #[test]
    fn tshark_and_dumpcap_are_stateless_and_bounded() {
        let ts = tshark_argv("eth0");
        for flag in [
            "-n",
            "-l",
            "-Q",
            "-M",
            TSHARK_RESET_PACKETS,
            "-a",
            "duration:65",
            "-c",
            "4000",
            "-o",
            "tcp.desegment_tcp_streams:FALSE",
            "ip.defragment:FALSE",
            "-f",
            CAPTURE_FILTER,
            "-T",
            "ek",
        ] {
            assert!(ts.iter().any(|a| a == flag), "missing tshark flag {flag}: {ts:?}");
        }
        let dc = dumpcap_argv("eth0", "/tmp/test.pcapng");
        for flag in ["-q", "-i", "eth0", "-f", CAPTURE_FILTER, "-a", "duration:65", "filesize:2048", "-c", "4000", "-w", "/tmp/test.pcapng"] {
            assert!(dc.iter().any(|a| a == flag), "missing dumpcap flag {flag}: {dc:?}");
        }
        assert!(CAPTURE_DURATION_S.parse::<f64>().unwrap() > crate::state::EAPOL_WAIT_S);
        assert!(CAPTURE_FILTER.contains("udp port 67 or udp port 68"));
        assert!(CAPTURE_FILTER.contains("or (vlan and ("));
    }
}
