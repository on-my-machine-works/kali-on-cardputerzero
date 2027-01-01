//! `tshark -T ek -e ...` lines -> [`Pkt`] records, and the capture commands.

use serde::Deserialize;
use std::collections::HashMap;

/// Fields asked from tshark (`-e`), in order. mDNS and LLMNR queries are
/// `dns.qry.name` too (there is no `mdns.dns.qry.name` field); they are told
/// apart by `frame.protocols`.
pub const FIELDS: &[&str] = &[
    "frame.time_epoch",
    "frame.len",
    "frame.protocols",
    "eth.src",
    "sll.src.eth",
    "ip.src",
    "ip.dst",
    "ipv6.src",
    "ipv6.dst",
    "tcp.srcport",
    "tcp.dstport",
    "udp.srcport",
    "udp.dstport",
    "dns.qry.name",
    "dns.flags.response",
    "tls.handshake.extensions_server_name",
    "http.host",
    "arp.opcode",
    "arp.src.hw_mac",
    "arp.src.proto_ipv4",
    "arp.dst.proto_ipv4",
    "arp.isgratuitous",
    "arp.duplicate-address-detected",
    "dhcp.option.dhcp",
    "dhcp.ip.your",
    "dhcp.option.dhcp_server_id",
];

/// Capture filter presets of the decoding lenses: (label, filter).
pub const BPF_PRESETS: [(&str, &str); 4] = [
    ("All", ""),
    ("No-SSH/KVM", "not port 22 and not port 8899 and not port 5900"),
    ("DNS+TLS", "port 53 or port 5353 or port 5355 or tcp port 443 or tcp port 80"),
    ("LAN Bcast", "broadcast or multicast or arp"),
];

/// Capture filter presets of the raw packet view: (label, filter).
pub const RAW_PRESETS: [(&str, &str); 5] = [
    ("All", ""),
    ("DNS/DHCP", "port 53 or port 67 or port 68"),
    ("Web/TLS", "tcp port 80 or tcp port 443 or tcp port 8080"),
    ("ARP/ICMP", "arp or icmp or icmp6"),
    ("EAPOL", "ether proto 0x888e"),
];

fn uri_host_port_bpf(trimmed: &str) -> Option<String> {
    let (_, rest) = trimmed.split_once("://")?;
    let auth = rest.split(['/', '?', '#']).next()?;
    let hostport = auth.rsplit_once('@').map_or(auth, |(_, hp)| hp);
    if let Some(rem) = hostport.strip_prefix('[') {
        let (v6, tail) = rem.split_once(']')?;
        v6.parse::<std::net::Ipv6Addr>().ok()?;
        if let Some(p_str) = tail.strip_prefix(':') {
            let p: u16 = p_str.parse().ok()?;
            if p > 0 {
                return Some(format!("host {v6} and port {p}"));
            }
        }
        return Some(format!("host {v6}"));
    }
    if let Some((h, p_str)) = hostport.split_once(':') {
        if !p_str.contains(':') {
            if let Ok(p) = p_str.parse::<u16>() {
                if p > 0 && (h.parse::<std::net::IpAddr>().is_ok() || cz_hub::target::is_hostname(h, true)) {
                    return Some(format!("host {} and port {p}", h.trim_end_matches('.')));
                }
            }
        }
    }
    if hostport.parse::<std::net::IpAddr>().is_ok() || cz_hub::target::is_hostname(hostport, true) {
        return Some(format!("host {}", hostport.trim_end_matches('.')));
    }
    None
}

/// An empty filter means every packet.
pub fn normalize_bpf_input(raw: &str) -> Result<String, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("Invalid filter characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 240 {
        return Err("Filter too long");
    }
    if !trimmed.contains(char::is_whitespace) {
        if let Some(bpf) = uri_host_port_bpf(trimmed) {
            return Ok(bpf);
        }
        if let Some(rem) = trimmed.strip_prefix('[') {
            if let Some((v6, tail)) = rem.split_once(']') {
                if v6.parse::<std::net::Ipv6Addr>().is_ok() {
                    if let Some(p_str) = tail.strip_prefix(':') {
                        if let Ok(p) = p_str.parse::<u16>() {
                            if p > 0 {
                                return Ok(format!("host {v6} and port {p}"));
                            }
                        }
                    } else if tail.is_empty() {
                        return Ok(format!("host {v6}"));
                    }
                }
            }
        }
        match cz_hub::classify(trimmed) {
            Some(cz_hub::Kind::Ip) => return Ok(format!("host {trimmed}")),
            Some(cz_hub::Kind::Cidr) => return Ok(format!("net {trimmed}")),
            Some(cz_hub::Kind::Mac | cz_hub::Kind::Bssid) => {
                return Ok(format!("ether host {}", trimmed.replace('-', ":").to_ascii_lowercase()));
            }
            Some(cz_hub::Kind::Fqdn) if cz_hub::target::is_hostname(trimmed, true) => {
                return Ok(format!("host {}", trimmed.trim_end_matches('.')));
            }
            _ => {}
        }
        if let Some((h, p_str)) = trimmed.split_once(':') {
            if !p_str.contains(':') {
                if let Ok(p) = p_str.parse::<u16>() {
                    if p > 0 {
                        if h.is_empty() {
                            return Ok(format!("port {p}"));
                        }
                        if h.parse::<std::net::IpAddr>().is_ok() || cz_hub::target::is_hostname(h, true) {
                            return Ok(format!("host {} and port {p}", h.trim_end_matches('.')));
                        }
                    }
                }
            }
        }
        if let Ok(p) = trimmed.parse::<u16>() {
            if p > 0 {
                return Ok(format!("port {p}"));
            }
        }
    }
    Ok(trimmed.to_string())
}

/// The raw packet view: `dumpcap` captures, `tcpdump` prints one line a packet.
/// tcpdump only reads what it is handed, so it needs no privileges, and the pair
/// stays small where tshark holds tens of megabytes. The interface and the
/// filter are arguments of the script, never part of it.
pub fn raw_argv(iface: &str, bpf: &str) -> Vec<String> {
    const SCRIPT: &str = "if [ -n \"$2\" ]; then set -- \"$1\" -f \"$2\"; else set -- \"$1\"; fi; \
dumpcap -q -P -w - -i \"$@\" | tcpdump -l -n -q -t -r -";
    ["sh", "-c", SCRIPT, "pktlens-raw", iface, bpf].iter().map(|s| s.to_string()).collect()
}

/// A recording of everything on `iface`, whatever the view filters.
pub fn record_argv(iface: &str, path: &str) -> Vec<String> {
    ["dumpcap", "-q", "-P", "-i", iface, "-w", path].iter().map(|s| s.to_string()).collect()
}

/// The addresses in a tcpdump line, in order. It writes a port as one more
/// dotted part: `10.0.0.5.443`, `fe80::1.5353`.
pub fn raw_ips(line: &str) -> Vec<std::net::IpAddr> {
    line.split_whitespace()
        .filter_map(|w| {
            let w = w.trim_end_matches([':', ',']);
            w.parse().ok().or_else(|| w.rsplit_once('.')?.0.parse().ok())
        })
        .collect()
}

/// `tshark` argv for a live capture on `iface` with capture filter `bpf`.
/// `-Q` only quiets stderr (`-q` is documented to drop packet output when
/// capturing), `-n` does no name lookups (passive), `-M` resets dissector
/// state every 20000 packets to keep memory flat inside the 96M cgroup.
pub fn tshark_argv(iface: &str, bpf: &str) -> Vec<String> {
    let mut v: Vec<String> = ["tshark", "-i", iface, "-n", "-l", "-Q", "-M", "20000"].iter().map(|s| s.to_string()).collect();
    if !bpf.is_empty() {
        v.push("-f".into());
        v.push(bpf.into());
    }
    v.extend(["-T", "ek"].map(String::from));
    for f in FIELDS {
        v.push("-e".into());
        v.push((*f).into());
    }
    v
}

/// Ring buffer: 2 files x 15 MiB under `dir`.
pub fn dumpcap_argv(iface: &str, bpf: &str, dir: &str) -> Vec<String> {
    let mut v: Vec<String> = ["dumpcap", "-q", "-i", iface].iter().map(|s| s.to_string()).collect();
    if !bpf.is_empty() {
        v.push("-f".into());
        v.push(bpf.into());
    }
    v.extend(["-b", "files:2", "-b", "filesize:15360", "-w"].map(String::from));
    v.push(format!("{dir}/ring.pcapng"));
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameKind {
    Dns,
    Mdns,
    Llmnr,
}

impl NameKind {
    pub fn as_str(self) -> &'static str {
        match self {
            NameKind::Dns => "DNS",
            NameKind::Mdns => "mDNS",
            NameKind::Llmnr => "LLMNR",
        }
    }
}

/// One decoded packet: only what the lenses need.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pkt {
    pub t: f64,
    pub len: u32,
    pub protos: String,
    pub mac: String,
    pub src: String,
    pub dst: String,
    pub sport: Option<u16>,
    pub dport: Option<u16>,
    pub names: Vec<String>,
    pub dns_response: Option<bool>,
    pub sni: Option<String>,
    pub http_host: Option<String>,
    pub arp_op: Option<u8>,
    pub arp_mac: String,
    pub arp_ip: String,
    pub arp_target: String,
    pub arp_gratuitous: bool,
    pub arp_dup: bool,
    pub dhcp_type: Option<u8>,
    pub dhcp_your: String,
    pub dhcp_server: String,
}

impl Pkt {
    /// The innermost application protocol tshark named (`dns`, `tls`, `arp`, ...).
    pub fn top_proto(&self) -> &str {
        self.protos.rsplit(':').next().unwrap_or("")
    }

    pub fn name_kind(&self) -> NameKind {
        if self.protos.contains(":mdns") || self.sport == Some(5353) || self.dport == Some(5353) {
            NameKind::Mdns
        } else if self.protos.contains(":llmnr") || self.dport == Some(5355) || self.sport == Some(5355) {
            NameKind::Llmnr
        } else {
            NameKind::Dns
        }
    }

    /// A query (not an answer): the response flag when tshark gave it, else
    /// "sent to the name-service port".
    pub fn is_query(&self) -> bool {
        match self.dns_response {
            Some(r) => !r,
            None => matches!(self.dport, Some(53) | Some(5353) | Some(5355)) && self.sport != Some(53),
        }
    }
}

#[derive(Deserialize)]
struct EkLine {
    #[serde(default)]
    timestamp: Option<String>,
    layers: HashMap<String, Vec<String>>,
}

fn flag(v: &str) -> bool {
    matches!(v, "1" | "True" | "true")
}

/// Parse one EK line; `None` for `{"index":..}` lines and junk.
pub fn parse_ek(line: &str) -> Option<Pkt> {
    if !line.contains("\"layers\"") {
        return None;
    }
    let ek: EkLine = serde_json::from_str(line).ok()?;
    let l = &ek.layers;
    let one = |k: &str| l.get(k).and_then(|v| v.first()).map(String::as_str);
    let s = |k: &str| one(k).unwrap_or("").to_string();
    let port = |a: &str, b: &str| one(a).or(one(b)).and_then(|p| p.parse().ok());
    let t = one("frame_time_epoch")
        .and_then(|v| v.parse().ok())
        .or_else(|| ek.timestamp.as_deref().and_then(|ms| ms.parse::<f64>().ok()).map(|ms| ms / 1000.0))
        .unwrap_or(0.0);
    let src = one("ip_src").or(one("ipv6_src")).or(one("arp_src_proto_ipv4")).unwrap_or("").to_string();
    let dst = one("ip_dst").or(one("ipv6_dst")).or(one("arp_dst_proto_ipv4")).unwrap_or("").to_string();
    let mut names: Vec<String> = l.get("dns_qry_name").cloned().unwrap_or_default();
    names.dedup();
    Some(Pkt {
        t,
        len: one("frame_len").and_then(|v| v.parse().ok()).unwrap_or(0),
        protos: s("frame_protocols"),
        mac: one("eth_src").or(one("sll_src_eth")).unwrap_or("").to_string(),
        src,
        dst,
        sport: port("tcp_srcport", "udp_srcport"),
        dport: port("tcp_dstport", "udp_dstport"),
        names,
        dns_response: one("dns_flags_response").map(flag),
        sni: one("tls_handshake_extensions_server_name").map(str::to_string),
        http_host: one("http_host").map(str::to_string),
        arp_op: one("arp_opcode").and_then(|v| v.parse().ok()),
        arp_mac: s("arp_src_hw_mac"),
        arp_ip: s("arp_src_proto_ipv4"),
        arp_target: s("arp_dst_proto_ipv4"),
        arp_gratuitous: one("arp_isgratuitous").is_some_and(flag),
        arp_dup: one("arp_duplicate-address-detected").is_some_and(flag),
        dhcp_type: one("dhcp_option_dhcp").and_then(|v| v.parse().ok()),
        dhcp_your: s("dhcp_ip_your"),
        dhcp_server: s("dhcp_option_dhcp_server_id"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cz_runner::fixture::read_fixture;

    fn pkts(n: &str) -> Vec<Pkt> {
        read_fixture(&format!("pktlens/{n}")).unwrap().lines().filter_map(parse_ek).collect()
    }

    #[test]
    fn ek_records() {
        let p = pkts("tshark_ek_fields_ext.jsonl");
        assert_eq!(p.len(), 147);
        assert!(p.iter().all(|x| x.t > 1.7e9 && x.len > 0));
        let q = p.iter().find(|x| x.names.first().map(String::as_str) == Some("kali.org")).unwrap();
        assert_eq!(q.name_kind(), NameKind::Dns);
        assert!(p.iter().any(|x| x.sni.as_deref() == Some("kali.org")));
        assert!(p.iter().any(|x| x.http_host.as_deref() == Some("example.com")));
        // The old fields-only fixture (no epoch) still parses via the EK timestamp.
        let old = pkts("tshark_ek_fields.jsonl");
        assert_eq!(old.len(), 147);
        assert!((old[0].t - 1_796_314_541.536).abs() < 0.01);
    }

    #[test]
    fn crafted_l2_records() {
        let p = pkts("tshark_ek_fields_crafted.jsonl");
        let mdns = p.iter().find(|x| x.names.first().map(String::as_str) == Some("printer.local")).unwrap();
        assert_eq!(mdns.name_kind(), NameKind::Mdns);
        assert!(mdns.is_query());
        assert!(p.iter().any(|x| x.arp_gratuitous && x.arp_ip == "10.0.20.50"));
        assert!(p.iter().any(|x| x.arp_dup && x.arp_mac == "de:ad:be:ef:00:15"));
        let ack = p.iter().find(|x| x.dhcp_type == Some(5)).unwrap();
        assert_eq!((ack.src.as_str(), ack.dhcp_your.as_str()), ("10.0.20.1", "10.0.20.77"));
        assert!(p.iter().any(|x| x.name_kind() == NameKind::Llmnr));
    }

    #[test]
    fn raw_lines_name_their_hosts() {
        let ips = |l: &str| raw_ips(l).iter().map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(ips("IP 10.0.20.15.51514 > 104.18.4.159.443: tcp 517"), ["10.0.20.15", "104.18.4.159"]);
        assert_eq!(ips("IP 10.0.20.15 > 10.0.20.1: ICMP echo request, id 7, seq 1, length 64"), ["10.0.20.15", "10.0.20.1"]);
        assert_eq!(ips("IP6 fe80::1.5353 > ff02::fb.5353: UDP, length 33"), ["fe80::1", "ff02::fb"]);
        assert_eq!(ips("ARP, Request who-has 10.0.20.1 tell 10.0.20.50, length 28"), ["10.0.20.1", "10.0.20.50"]);
        assert!(ips("EAPOL start (1) v2, len 0").is_empty());
    }

    /// Runs the real script on stand-ins for the two tools.
    #[test]
    fn raw_script_passes_the_filter_as_one_argument() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("cz-pktlens-raw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (tool, body) in [("dumpcap", "for a; do echo \"<$a>\"; done"), ("tcpdump", "cat")] {
            let p = dir.join(tool);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let run = |bpf: &str| {
            let a = raw_argv("lan0", bpf);
            let out = std::process::Command::new(&a[0]).args(&a[1..]).env("PATH", &path).output().unwrap();
            String::from_utf8(out.stdout).unwrap().replace('\n', "")
        };
        assert_eq!(run(""), "<-q><-P><-w><-><-i><lan0>");
        assert_eq!(run(RAW_PRESETS[4].1), "<-q><-P><-w><-><-i><lan0><-f><ether proto 0x888e>");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commands() {
        let t = tshark_argv("eth0", BPF_PRESETS[1].1).join(" ");
        assert!(
            t.starts_with("tshark -i eth0 -n -l -Q -M 20000 -f not port 22 and not port 8899 and not port 5900 -T ek -e frame.time_epoch")
        );
        assert!(!t.contains("mdns.dns.qry.name"));
        let d = dumpcap_argv("eth0", "", "/tmp/cz-pktlens").join(" ");
        assert_eq!(d, "dumpcap -q -i eth0 -b files:2 -b filesize:15360 -w /tmp/cz-pktlens/ring.pcapng");
    }

    #[test]
    fn normalizes_pasted_targets_and_preserves_bpf_expressions() {
        assert_eq!(normalize_bpf_input("  "), Ok(String::new()));
        assert_eq!(normalize_bpf_input("10.0.20.15"), Ok("host 10.0.20.15".into()));
        assert_eq!(normalize_bpf_input("2001:db8::1"), Ok("host 2001:db8::1".into()));
        assert_eq!(normalize_bpf_input("10.0.20.0/24"), Ok("net 10.0.20.0/24".into()));
        assert_eq!(normalize_bpf_input("AA-BB-CC-11-22-33"), Ok("ether host aa:bb:cc:11:22:33".into()));
        assert_eq!(normalize_bpf_input("443"), Ok("port 443".into()));
        assert_eq!(normalize_bpf_input(":8080"), Ok("port 8080".into()));
        assert_eq!(normalize_bpf_input("10.0.20.15:8443"), Ok("host 10.0.20.15 and port 8443".into()));
        assert_eq!(normalize_bpf_input("intranet.lan"), Ok("host intranet.lan".into()));
        assert_eq!(normalize_bpf_input("https://10.0.20.15:8443/api"), Ok("host 10.0.20.15 and port 8443".into()));
        assert_eq!(normalize_bpf_input("https://kali.org/docs"), Ok("host kali.org".into()));
        for primitive in ["arp", "icmp", "icmp6", "tcp", "udp"] {
            assert_eq!(normalize_bpf_input(primitive), Ok(primitive.into()));
        }
        assert_eq!(normalize_bpf_input("tcp port 443 and not host 10.0.0.1"), Ok("tcp port 443 and not host 10.0.0.1".into()));
        assert!(normalize_bpf_input("host 10.0.0.1\nrm").is_err());
    }
}
