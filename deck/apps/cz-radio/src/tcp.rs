//! The `rtl_tcp` server: its addresses, its keys and its clients.

use std::net::Ipv4Addr;
use std::path::Path;

use cz_hub::{Kind, Target};
use cz_kit::system::{self, parse_proc_tcp, wired_first};
use cz_kit::Softkey;
use cz_runner::Spec;

pub const USB_GADGET_IP: &str = "10.55.0.1";
pub const RTL_TCP_PORT: u16 = 1234;
const TCP_ESTABLISHED: u8 = 0x01;
/// With the default of 500, a client on slow Wi-Fi hears a new frequency half a minute late.
const MAX_QUEUED_BUFFERS: &str = "8";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanEndpoint {
    pub iface: String,
    pub ip: Ipv4Addr,
}

impl LanEndpoint {
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.ip, RTL_TCP_PORT)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetEndpoints {
    pub usb_gadget_up: bool,
    pub lan_ifaces: Vec<LanEndpoint>,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TcpBind {
    #[default]
    UsbGadget,
    Lan(usize),
}

impl TcpBind {
    pub fn is_lan(self) -> bool {
        matches!(self, Self::Lan(_))
    }

    pub fn ip_string(self, endpoints: &NetEndpoints) -> String {
        match self {
            Self::UsbGadget => USB_GADGET_IP.into(),
            Self::Lan(i) => endpoints
                .lan_ifaces
                .get(i)
                .map(|e| e.ip.to_string())
                .unwrap_or_else(|| USB_GADGET_IP.into()),
        }
    }

    pub fn iface_label(self, endpoints: &NetEndpoints) -> String {
        match self {
            Self::UsbGadget => {
                if endpoints.usb_gadget_up {
                    "USB0".into()
                } else {
                    "USB0 off".into()
                }
            }
            Self::Lan(i) => endpoints
                .lan_ifaces
                .get(i)
                .map(|e| format!("{} LAN", e.iface))
                .unwrap_or_else(|| "LAN".into()),
        }
    }

    pub fn endpoint_addr(self, endpoints: &NetEndpoints) -> String {
        format!("{}:{}", self.ip_string(endpoints), RTL_TCP_PORT)
    }

    pub fn connect_uri(self, endpoints: &NetEndpoints) -> String {
        format!("rtltcp://{}:{}", self.ip_string(endpoints), RTL_TCP_PORT)
    }

    pub fn to_hub_target(self, endpoints: &NetEndpoints) -> Target {
        Target::new(
            Kind::Uri,
            self.connect_uri(endpoints),
            crate::APP,
            format!("rtl_tcp ({})", self.iface_label(endpoints)),
        )
    }
}

/// Always one address, never `0.0.0.0`.
pub fn tcp_spec(dev_idx: usize, bind: TcpBind, endpoints: &NetEndpoints) -> Spec {
    let ip = bind.ip_string(endpoints);
    // Into a pipe, `rtl_tcp` holds back "listening" until 4 KiB are full.
    Spec::new("stdbuf")
        .args([
            "-oL",
            "rtl_tcp",
            "-d",
            &dev_idx.to_string(),
            "-a",
            &ip,
            "-p",
            &RTL_TCP_PORT.to_string(),
            "-n",
            MAX_QUEUED_BUFFERS,
        ])
        .fixture("radio/rtl_tcp.log")
}

/// `[6]`: USB or LAN address. Stealth Mode locks the step to LAN.
pub fn bind_toggle_softkey(
    bind: TcpBind,
    endpoints: &NetEndpoints,
    running: bool,
    stealth: bool,
) -> Softkey {
    match bind {
        TcpBind::UsbGadget => {
            Softkey::probe("LAN IP", stealth).enabled(!running && (stealth || !endpoints.lan_ifaces.is_empty()))
        }
        TcpBind::Lan(_) => Softkey::new("USB IP").enabled(!running),
    }
}

/// `[8]`: start or stop. Stealth Mode locks a start on LAN.
pub fn stream_softkey(
    bind: TcpBind,
    running: bool,
    sdr_ready: bool,
    stealth: bool,
) -> Softkey {
    if running {
        return Softkey::new("Stop").active(true);
    }
    if bind.is_lan() {
        Softkey::probe("Stream", stealth).enabled(sdr_ready)
    } else {
        Softkey::new("Stream").enabled(sdr_ready)
    }
}

fn parse_mock_ifaces(raw: &str) -> NetEndpoints {
    let mut raw_pairs: Vec<(String, Ipv4Addr)> = Vec::new();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        let Some((name, cidr)) = trimmed.split_once('=') else {
            continue;
        };
        let ip_str = cidr.split('/').next().unwrap_or(cidr).trim();
        if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
            raw_pairs.push((name.trim().to_string(), ip));
        }
    }
    classify_endpoints(raw_pairs)
}

fn classify_endpoints(pairs: Vec<(String, Ipv4Addr)>) -> NetEndpoints {
    let mut usb_gadget_up = false;
    let mut lan_names: Vec<String> = Vec::new();
    let mut lan_map: Vec<(String, Ipv4Addr)> = Vec::new();
    for (name, ip) in pairs {
        if ip.is_loopback() {
            continue;
        }
        if name.starts_with("usb") && ip.to_string() == USB_GADGET_IP {
            usb_gadget_up = true;
            continue;
        }
        if !lan_names.contains(&name) {
            lan_names.push(name.clone());
        }
        lan_map.push((name, ip));
    }
    let ordered = wired_first(lan_names);
    let mut lan_ifaces = Vec::new();
    for iface in ordered {
        if let Some((_, ip)) = lan_map.iter().find(|(n, _)| n == &iface) {
            lan_ifaces.push(LanEndpoint { iface, ip: *ip });
        }
    }
    NetEndpoints {
        usb_gadget_up,
        lan_ifaces,
    }
}

pub fn discover_endpoints() -> NetEndpoints {
    if let Ok(mock) = std::env::var("CZ_RADIO_MOCK_IFACES") {
        let t = mock.trim();
        if t.eq_ignore_ascii_case("none") {
            return NetEndpoints::default();
        }
        return parse_mock_ifaces(t);
    }
    let pairs = system::ipv4_addrs()
        .into_iter()
        .map(|a| (a.name, a.addr))
        .collect();
    classify_endpoints(pairs)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TcpClientState {
    pub listening: bool,
    pub log_clients: u32,
    pub last_line: String,
}

impl TcpClientState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn feed_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.contains("listening") {
            self.listening = true;
        } else if low.contains("client accepted") {
            self.listening = true;
            self.log_clients = self.log_clients.saturating_add(1);
        } else if low.contains("comm recv bye") || low.contains("client disconnected") {
            self.log_clients = self.log_clients.saturating_sub(1);
        }
        self.last_line = trimmed.to_string();
    }
}

pub fn is_queue_line(line: &str) -> bool {
    line.starts_with("ll+") || line.starts_with("ll-")
}

pub fn count_established_clients_in(proc_root: &Path, port: u16) -> u32 {
    ["net/tcp", "net/tcp6"]
        .iter()
        .filter_map(|rel| std::fs::read_to_string(proc_root.join(rel)).ok())
        .flat_map(|t| parse_proc_tcp(&t))
        .filter(|&(lp, _rp, st)| lp == port && st == TCP_ESTABLISHED)
        .count() as u32
}

pub fn count_established_clients() -> u32 {
    count_established_clients_in(Path::new("/proc"), RTL_TCP_PORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bind_is_strictly_usb_gadget_and_never_wildcard() {
        let eps = parse_mock_ifaces("wlan0=192.168.10.25/24,lan0=10.0.20.15/24,usb0=10.55.0.1/24");
        assert!(eps.usb_gadget_up);
        assert_eq!(eps.lan_ifaces.len(), 2);
        assert_eq!(eps.lan_ifaces[0].iface, "lan0");
        assert_eq!(eps.lan_ifaces[1].iface, "wlan0");

        let spec = tcp_spec(0, TcpBind::UsbGadget, &eps);
        let cmd = spec.display();
        assert!(cmd.contains("-a 10.55.0.1"));
        assert!(cmd.contains("-p 1234"));
        assert!(!cmd.contains("0.0.0.0"));

        let lan_spec = tcp_spec(0, TcpBind::Lan(0), &eps);
        assert!(lan_spec.display().contains("-a 10.0.20.15"));
    }

    #[test]
    fn a_slow_client_never_waits_behind_a_long_queue() {
        let spec = tcp_spec(0, TcpBind::UsbGadget, &NetEndpoints::default());
        let queued: u32 = spec.args[spec.args.iter().position(|a| a == "-n").unwrap() + 1]
            .parse()
            .unwrap();
        // 0 is no limit.
        assert!((1..=16).contains(&queued));
        assert!(is_queue_line("ll+, now 9") && is_queue_line("ll-, now 8"));
        assert!(!is_queue_line("set freq 433920000"));
    }

    #[test]
    fn stealth_gates_lan_toggle_and_lan_stream_start() {
        let eps = parse_mock_ifaces("lan0=10.0.20.15/24,usb0=10.55.0.1/24");

        assert!(stream_softkey(TcpBind::UsbGadget, false, true, true).usable());

        let toggle_locked = bind_toggle_softkey(TcpBind::UsbGadget, &eps, false, true);
        assert!(toggle_locked.locked);
        assert!(!toggle_locked.usable());

        let stream_locked = stream_softkey(TcpBind::Lan(0), false, true, true);
        assert!(stream_locked.locked);
        assert!(!stream_locked.usable());

        let toggle_ok = bind_toggle_softkey(TcpBind::UsbGadget, &eps, false, false);
        assert!(toggle_ok.usable());
        let stream_ok = stream_softkey(TcpBind::Lan(0), false, true, false);
        assert!(stream_ok.usable());

        assert!(stream_softkey(TcpBind::Lan(0), true, true, true).usable());
    }

    #[test]
    fn tracks_rtl_tcp_lines_and_proc_net_tcp_clients() {
        let mut st = TcpClientState::default();
        st.feed_line("listening...");
        assert!(st.listening);
        assert_eq!(st.log_clients, 0);
        st.feed_line("client accepted!");
        assert_eq!(st.log_clients, 1);
        st.feed_line("comm recv bye");
        assert_eq!(st.log_clients, 0);

        let tmp = std::env::temp_dir().join(format!("cz-radio-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("net")).unwrap();
        // Port 1234 == 0x04D2
        std::fs::write(
            tmp.join("net/tcp"),
            "  sl  local_address rem_address   st\n   0: 0100370A:04D2 00000000:0000 0A 0\n   1: 0100370A:04D2 0200370A:D431 01 0\n",
        )
        .unwrap();
        assert_eq!(count_established_clients_in(&tmp, 1234), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
