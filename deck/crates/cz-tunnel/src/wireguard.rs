use super::base64;
use super::error::{refused, Result};
use super::json::{map, Map};
use super::net::{is_address, Net};
use super::text::{lines, number, quoted, strip, uncommented};
use super::uri::{split, Uri};

/// The mark on packets of a tunnel program, which go around the tunnel.
pub const MARK: u32 = 0x55;
pub const DEFAULT_MTU: u32 = 1420;
const MTU: std::ops::RangeInclusive<u32> = 576..=9000;
const HOOKS: [&str; 5] = ["preup", "postup", "predown", "postdown", "saveconfig"];
const WG_QUICK_ONLY: [&str; 4] = ["address", "dns", "mtu", "table"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wg {
    pub endpoint: String,
    pub addresses: Vec<String>,
    pub allowed_ips: Vec<String>,
    pub dns_servers: Vec<String>,
    pub mtu: u32,
    /// For `wg-quick`, without the hooks: an imported file must not run commands.
    pub quick: String,
    /// For `wg setconf`.
    pub setconf: String,
}

fn key(text: &str, field: &str) -> Result<String> {
    match base64::decode(text) {
        None => refused(format!("Invalid WireGuard {field} base64 encoding")),
        Some(raw) if raw.len() != 32 => refused(format!(
            "Invalid WireGuard {field} length (expected 32-byte key)"
        )),
        Some(_) => Ok(text.to_string()),
    }
}

/// `(key, value)` of one line, and `None` without a `=`.
pub fn setting(line: &str) -> Option<(&str, &str)> {
    line.split_once('=').map(|(k, v)| (strip(k), strip(v)))
}

pub fn section(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']').map(strip)
}

fn items(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(strip).filter(|item| !item.is_empty())
}

pub fn parse(text: &str) -> Result<Wg> {
    let mut wg = Wg {
        mtu: DEFAULT_MTU,
        ..Wg::default()
    };
    let (mut has_interface, mut has_peer) = (false, false);
    let (mut private, mut public) = (false, false);
    let mut inside = String::new();
    for line in lines(text) {
        let line = uncommented(line);
        if line.is_empty() {
            continue;
        }
        if let Some(name) = section(line) {
            inside = name.to_lowercase();
            wg.quick += &format!("[{name}]\n");
            wg.setconf += &format!("[{name}]\n");
            if inside == "interface" {
                has_interface = true;
                wg.setconf += &format!("FwMark = {MARK:#x}\n");
            }
            has_peer |= inside == "peer";
            continue;
        }
        let Some((name, value)) = setting(line) else {
            continue;
        };
        let lower = name.to_lowercase();
        let entry = format!("{name} = {value}\n");
        match inside.as_str() {
            "interface" => {
                let quick_only = WG_QUICK_ONLY.contains(&lower.as_str());
                let hook = HOOKS.contains(&lower.as_str());
                match lower.as_str() {
                    "privatekey" if !value.is_empty() => {
                        key(value, "PrivateKey")?;
                        private = true;
                    }
                    "address" => {
                        for item in items(value) {
                            if Net::parse(item).is_none() {
                                return refused(format!(
                                    "Invalid WireGuard Address {}",
                                    quoted(item)
                                ));
                            }
                            wg.addresses.push(item.to_string());
                        }
                    }
                    // A search domain can be here too.
                    "dns" => {
                        let servers = items(value).filter(|item| is_address(item));
                        wg.dns_servers.extend(servers.map(str::to_string));
                    }
                    "mtu" if !value.is_empty() => match number(value, MTU) {
                        Some(mtu) => wg.mtu = mtu,
                        None => return refused(format!("Invalid WireGuard MTU {}", quoted(value))),
                    },
                    "listenport" if !value.is_empty() => {
                        if number(value, 1..=65535).is_none() {
                            return refused(format!(
                                "Invalid WireGuard ListenPort {}",
                                quoted(value)
                            ));
                        }
                    }
                    "fwmark" => {}
                    _ if quick_only || hook => {}
                    _ => {
                        let name = quoted(name);
                        return refused(format!(
                            "Unsupported WireGuard [Interface] directive: {name}"
                        ));
                    }
                }
                if !hook {
                    wg.quick += &entry;
                }
                if !hook && !quick_only && lower != "fwmark" {
                    wg.setconf += &entry;
                }
            }
            "peer" => {
                match lower.as_str() {
                    "publickey" if !value.is_empty() => {
                        key(value, "PublicKey")?;
                        public = true;
                    }
                    "presharedkey" if !value.is_empty() => {
                        key(value, "PresharedKey")?;
                    }
                    "endpoint" if !value.is_empty() => {
                        check_endpoint(value)?;
                        if wg.endpoint.is_empty() {
                            wg.endpoint = value.to_string();
                        }
                    }
                    "allowedips" if !value.is_empty() => {
                        for item in items(value) {
                            if Net::parse(item).is_none() {
                                return refused(format!(
                                    "Invalid WireGuard AllowedIPs {}",
                                    quoted(item)
                                ));
                            }
                            wg.allowed_ips.push(item.to_string());
                        }
                    }
                    "persistentkeepalive" if !value.is_empty() => {
                        if number(value, 0..=65535).is_none() {
                            let value = quoted(value);
                            return refused(format!(
                                "Invalid WireGuard PersistentKeepalive {value}"
                            ));
                        }
                    }
                    _ => {
                        let name = quoted(name);
                        return refused(format!("Unsupported WireGuard [Peer] directive: {name}"));
                    }
                }
                wg.quick += &entry;
                wg.setconf += &entry;
            }
            other => return refused(format!("Unsupported WireGuard section [{other}]")),
        }
    }
    if !has_interface || !has_peer {
        return refused("WireGuard config must contain [Interface] and [Peer] sections");
    }
    if !private || !public {
        return refused("WireGuard config requires PrivateKey and Peer PublicKey");
    }
    Ok(wg)
}

/// Adds the settings that `wg setconf` does not accept.
pub fn with_interface(
    setconf: &str,
    addresses: &[String],
    dns: &[String],
    mtu: Option<&str>,
) -> String {
    let mut out = String::new();
    for line in lines(setconf) {
        out += line;
        out.push('\n');
        if section(uncommented(line)).is_some_and(|name| name.eq_ignore_ascii_case("interface")) {
            let settings = [
                ("Address", addresses.join(", ")),
                ("DNS", dns.join(", ")),
                ("MTU", mtu.unwrap_or_default().into()),
            ];
            for (name, value) in settings.iter().filter(|(_, value)| !value.is_empty()) {
                out += &format!("{name} = {value}\n");
            }
        }
    }
    out
}

fn check_endpoint(value: &str) -> Result<()> {
    let uri = split(&format!("wg://{value}"), "WireGuard Endpoint")?;
    let Ok(port) = uri.port() else {
        return refused(format!(
            "Invalid WireGuard Endpoint port in {}",
            quoted(value)
        ));
    };
    if uri.host().is_empty() || port.unwrap_or(0) == 0 {
        return refused(format!("Invalid WireGuard Endpoint {}", quoted(value)));
    }
    super::endpoint::host_token(&uri.host(), "WireGuard Endpoint").map(drop)
}

impl Wg {
    pub fn upstream(&self) -> String {
        let peer = if self.endpoint.is_empty() {
            "peer"
        } else {
            &self.endpoint
        };
        format!("wg://{peer}")
    }

    /// Host and port of the first peer that has an endpoint.
    pub fn server(&self) -> Option<(String, u16)> {
        let uri = Uri::parse(&format!("wg://{}", self.endpoint))?;
        let port = uri.port().ok()??;
        (port != 0 && !uri.host().is_empty()).then(|| (uri.host(), port))
    }

    pub fn has_ipv6(&self) -> bool {
        self.addresses.iter().any(|a| a.contains(':'))
            || self
                .allowed_ips
                .iter()
                .any(|a| a == "::/0" || a == "2000::/3")
    }

    pub fn to_json(&self, name: &str, scene: &str, switches: &Map) -> Map {
        map! {
            "schema" => 1u32,
            "name" => name,
            "engine" => "wg",
            "scene" => scene,
            "upstream" => self.upstream(),
            "endpoint" => self.endpoint.as_str(),
            "addresses" => self.addresses.clone(),
            "allowed_ips" => self.allowed_ips.clone(),
            "dns_servers" => self.dns_servers.clone(),
            "mtu" => self.mtu,
            "switches" => switches.clone(),
            "raw_format" => "wg-quick",
            "raw_config" => self.quick.as_str(),
            "wg_setconf" => self.setconf.as_str(),
        }
    }
}

fn in_peers(
    setconf: &str,
    mut each: impl FnMut(&str, bool, &mut String),
    mut end: impl FnMut(&mut String),
) -> String {
    let mut out = String::new();
    let mut peer = false;
    for line in lines(setconf) {
        if let Some(name) = section(strip(line)) {
            if peer {
                end(&mut out);
            }
            peer = name.eq_ignore_ascii_case("peer");
            out += line;
            out.push('\n');
            continue;
        }
        each(line, peer, &mut out);
    }
    if peer {
        end(&mut out);
    }
    out
}

fn names(line: &str, name: &str) -> bool {
    setting(line).is_some_and(|(k, _)| k.eq_ignore_ascii_case(name))
}

/// Puts the resolved address into the config: under a kill switch hold, `wg` cannot use DNS.
pub fn with_endpoint(setconf: &str, ip: &str, port: u16) -> String {
    let endpoint = super::uri::host_port(ip, port);
    let each = |line: &str, peer: bool, out: &mut String| {
        if peer && names(line, "endpoint") {
            *out += &format!("Endpoint = {endpoint}\n");
        } else {
            *out += line;
            out.push('\n');
        }
    };
    in_peers(setconf, each, |_| {})
}

/// Gives each peer a keepalive, so that a dropbox behind NAT stays reachable.
pub fn with_keepalive(setconf: &str, seconds: u32) -> String {
    let found = std::cell::Cell::new(false);
    let each = |line: &str, peer: bool, out: &mut String| {
        found.set(found.get() || (peer && names(line, "persistentkeepalive")));
        *out += line;
        out.push('\n');
    };
    in_peers(setconf, each, |out| {
        if !found.replace(false) {
            *out += &format!("PersistentKeepalive = {seconds}\n");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    #[test]
    fn hooks_do_not_get_through() {
        let text = format!(
            "[Interface]\nPrivateKey={KEY}\nPostUp = id\nsaveconfig = true\nFwMark = 7\nTable = off\nAddress = fd00::2/64,\n\
             [Peer]\npublickey = {KEY} # c\nEndPoint = [2001:db8::1]:51820\nAllowedIPs = ::/0\n"
        );
        let wg = parse(&text).unwrap();
        assert_eq!(
            wg.quick,
            format!(
                "[Interface]\nPrivateKey = {KEY}\nFwMark = 7\nTable = off\nAddress = fd00::2/64,\n\
                 [Peer]\npublickey = {KEY}\nEndPoint = [2001:db8::1]:51820\nAllowedIPs = ::/0\n"
            )
        );
        assert_eq!(
            wg.setconf,
            format!(
                "[Interface]\nFwMark = 0x55\nPrivateKey = {KEY}\n\
                 [Peer]\npublickey = {KEY}\nEndPoint = [2001:db8::1]:51820\nAllowedIPs = ::/0\n"
            )
        );
        assert_eq!(
            (wg.server(), wg.has_ipv6()),
            (Some(("2001:db8::1".into(), 51820)), true)
        );
        assert_eq!(parse(&wg.quick).unwrap(), wg);
    }

    #[test]
    fn each_peer_gets_a_keepalive_and_the_resolved_address() {
        let conf = "[Interface]\nEndpoint = kept\n[Peer]\nendpoint = a:1\nPersistentKeepalive = 5\n[Peer]\nPublicKey = x\n";
        assert_eq!(
            with_keepalive(&with_endpoint(conf, "2001:db8::9", 2), 25),
            "[Interface]\nEndpoint = kept\n[Peer]\nEndpoint = [2001:db8::9]:2\nPersistentKeepalive = 5\n\
             [Peer]\nPublicKey = x\nPersistentKeepalive = 25\n"
        );
    }
}
