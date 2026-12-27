//! Checks from the outside: the address that a web server sees, and where DNS questions go.

use std::time::{Duration, Instant};

use super::device::Device;
use super::error::Result;
use super::json::{map, parse, Map, Value};
use super::net::is_address;
use super::network::{Table, IP};
use super::nft::{chain, drops_dns};
use super::process::Program;
use super::scenes::{PROXYCHAINS, PROXY_ENV};
use super::session::{storage_of, HOLD};
use super::state::State;
use super::switches::is_device_tunnel;
use super::text::{quoted, uncommented};
use super::uri::quote;

const URL: &str = "https://api.ipify.org";
const LIMIT: Duration = Duration::from_millis(2100);

#[derive(Default)]
struct Probe {
    address: Option<String>,
    milliseconds: i64,
    failure: Option<String>,
}

impl Device {
    pub fn verify(&self) -> Result<Map> {
        let state = self.current()?;
        if !state.active {
            let is_held = state.status == HOLD;
            let is_broken = is_held || state.failure_reason.is_some();
            return Ok(map! {
                "ok" => false,
                "active" => false,
                "status" => state.status.as_str(),
                "badge" => state.badge.as_str(),
                "scene" => state.scene.clone(),
                "tun_iface" => Value::Null,
                "protection" => if is_held { HOLD } else { "inactive" },
                "exit_ip" => Value::Null,
                "latency_ms" => Value::Null,
                "dns" => if is_held { self.dns_verdict(&state) } else { "INACTIVE" },
                "worker_healthy" => is_broken.then_some(false),
                "detail" => state.detail.as_str(),
            });
        }
        let failure = self.failure_of(&state);
        let is_healthy = failure.is_none();
        let dns = self.dns_verdict(&state);
        let probe = self.probe(&state);
        let is_dns_good = match dns {
            "OK" | "PORTAL-GRACE" => true,
            "UNTOUCHED" => state.switches.dns == "untouched",
            _ => false,
        };
        let ok = is_healthy && is_dns_good && probe.address.is_some();
        let protection = match () {
            _ if !is_healthy => "degraded",
            _ if state.status == "portal-grace" => "portal-grace",
            _ if ok && self.fake_net => "simulated",
            _ if ok => "verified",
            _ => "degraded",
        };
        let milliseconds = probe.address.as_ref().map(|_| probe.milliseconds);
        let detail = match (&probe.address, probe.failure.or(failure)) {
            (Some(address), _) if ok => {
                format!("Exit {address} ({} ms, DNS: {dns})", probe.milliseconds)
            }
            (_, Some(why)) => why,
            _ => format!("Verification failed (DNS: {dns})"),
        };
        Ok(map! {
            "ok" => ok,
            "active" => true,
            "status" => state.status.as_str(),
            "badge" => state.badge.as_str(),
            "scene" => state.scene.clone(),
            "tun_iface" => Some(state.tun_iface.as_str()).filter(|link| !link.is_empty()),
            "protection" => protection,
            "exit_ip" => probe.address,
            "latency_ms" => milliseconds,
            "dns" => dns,
            "worker_healthy" => is_healthy,
            "detail" => detail,
        })
    }

    fn dns_verdict(&self, state: &State) -> &'static str {
        let is_safe = match state.switches.scope.as_str() {
            _ if state.status == HOLD => {
                let is_closed = self.guard().iter().any(|rule| drops_dns(rule));
                return if is_closed { "BLOCKED" } else { "LEAK" };
            }
            _ if state.status == "portal-grace" || state.switches.in_grace() => {
                return "PORTAL-GRACE";
            }
            "local-socks" => self.proxychains_entry().is_some_and(|(_, has_dns)| has_dns),
            // With `socks5` and `socks4`, a program asks for the name itself.
            "env-only" => self.variable_proxy().is_some_and(|uri| {
                let scheme = uri.split("://").next().unwrap_or_default().to_lowercase();
                matches!(scheme.as_str(), "socks5h" | "socks4a" | "http" | "https")
            }),
            _ if state.switches.dns != "tunnel-strict" => return "UNTOUCHED",
            "ingress-tap" => {
                let Table::Loaded(table) = self.table() else {
                    return "LEAK";
                };
                let has =
                    |name, words: &dyn Fn(&str) -> bool| chain(&table, name).into_iter().any(words);
                has("prerouting_mangle", &|rule| {
                    rule.contains("192.168.0.0/16") && rule.contains("drop")
                }) && has("prerouting_dstnat", &|rule| {
                    rule.contains("dport 53") && (rule.contains("dnat") || rule.contains("accept"))
                })
            }
            _ => self.is_device_dns_safe(state),
        };
        if is_safe {
            "OK"
        } else {
            "LEAK"
        }
    }

    fn guard(&self) -> Vec<String> {
        match self.table() {
            Table::Loaded(table) => {
                let rules = chain(&table, "output_guard");
                rules.into_iter().map(str::to_string).collect()
            }
            _ => Vec::new(),
        }
    }

    fn is_device_dns_safe(&self, state: &State) -> bool {
        let guard = self.guard();
        let Some(drop) = guard.iter().position(|rule| drops_dns(rule)) else {
            return false;
        };
        // A rule for the local network before it would let questions out.
        let is_open = |rule: &String| {
            (rule.contains("wlan*") || rule.contains("lan*")) && rule.contains("accept")
        };
        if guard[..drop].iter().any(is_open) {
            return false;
        }
        let servers = &state.tunnel_dns;
        let is_redirected = match self.table() {
            Table::Loaded(table) => chain(&table, "output_dns_nat").iter().any(|rule| {
                rule.contains("dport 53")
                    && rule.contains("dnat to")
                    && servers.iter().any(|server| rule.contains(server.as_str()))
            }),
            _ => false,
        };
        let file = std::fs::read_to_string(self.dns_file(storage_of(state))).unwrap_or_default();
        let names = file
            .lines()
            .filter_map(|line| line.trim().strip_prefix("nameserver "));
        let names: Vec<_> = names.map(str::trim).collect();
        let is_ours = |name: &&str| servers.is_empty() || servers.iter().any(|s| s == name);
        let is_file_ours = !names.is_empty() && names.iter().all(is_ours);
        if !is_redirected && !is_file_ours {
            return false;
        }
        let server = servers.iter().find(|server| !server.contains(':'));
        match server.filter(|_| !self.fake_net && state.status == "up") {
            Some(server) => {
                let route = self.ask(&[IP, "-4", "route", "get", server]);
                let link = format!("dev {} ", state.iface());
                route.is_some_and(|route| route.ok() && route.text().contains(&link))
            }
            None => true,
        }
    }

    fn variable_proxy(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.run_file(PROXY_ENV)).ok()?;
        let mut lines = text.lines();
        let uri = lines.find_map(|line| line.strip_prefix("export ALL_PROXY=\""))?;
        Some(uri.strip_suffix('"')?.to_string())
    }

    /// The proxy in `proxychains.conf`, and whether it also resolves names.
    fn proxychains_entry(&self) -> Option<(String, bool)> {
        let text = std::fs::read_to_string(self.run_file(PROXYCHAINS)).ok()?;
        let has_dns = text.lines().any(|line| uncommented(line) == "proxy_dns");
        // A password can have a `#` in it.
        let entry = text.lines().find_map(|line| {
            let words: Vec<_> = line.split_whitespace().collect();
            let (scheme, rest) = words.split_first()?;
            let scheme = match *scheme {
                "socks5" => "socks5h",
                "socks4" => "socks4a",
                "http" => "http",
                _ => return None,
            };
            let [host, port, login @ ..] = rest else {
                return None;
            };
            let login: Vec<_> = login.iter().map(|word| quote(word, "")).collect();
            let at = if login.is_empty() { "" } else { "@" };
            Some(format!("{scheme}://{}{at}{host}:{port}", login.join(":")))
        });
        Some((entry?, has_dns))
    }

    fn probe(&self, state: &State) -> Probe {
        let is_shown = |uri: &String| uri.starts_with("http") || uri.starts_with("socks5");
        let scope = state.switches.scope.as_str();
        let proxy = match scope {
            "env-only" => self.variable_proxy(),
            "local-socks" => self.proxychains_entry().map(|(uri, _)| uri),
            "ingress-tap" => Some(state.upstream.clone()).filter(is_shown),
            _ => None,
        };
        let is_bound = is_device_tunnel(scope) && !self.fake_net && state.status == "up";
        let link = Some(state.iface()).filter(|link| is_bound && !link.is_empty());
        let curl = self.program_in_path("curl");
        let curl = curl.as_deref().unwrap_or("/usr/bin/curl");
        let mut argv = vec![
            curl,
            "-fsSL",
            "-4",
            "--connect-timeout",
            "1.2",
            "--max-time",
            "1.8",
        ];
        if let Some(link) = link {
            argv.extend(["--interface", link]);
        }
        // Every user can see the arguments of a program, so the password goes through a pipe.
        let config = proxy.map(|uri| format!("noproxy = \"\"\nproxy = \"{uri}\"\n"));
        if config.is_some() {
            argv.extend(["--config", "-"]);
        }
        argv.push(self.var("CZ_TUNNEL_VERIFY_URL").unwrap_or(URL));
        let start = Instant::now();
        let done = self.run(&Program {
            argv: &argv,
            input: config.as_deref(),
            limit: Some(LIMIT),
            ..Program::default()
        });
        let mut probe = Probe {
            milliseconds: i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX),
            ..Probe::default()
        };
        match done {
            Ok(done) if done.ok() => match address_in(&done.text()) {
                Ok(address) => probe.address = Some(address),
                Err(why) => probe.failure = Some(why),
            },
            Ok(done) if done.code.is_none() => {
                probe.failure = Some("Exit probe timed out (>2.0s)".into());
            }
            Ok(done) => probe.failure = Some(done.why()),
            Err(e) => probe.failure = Some(e.to_string()),
        }
        if let (Some(address), Some(link)) = (&probe.address, link) {
            if self.is_own_address(address, link) {
                probe.failure = Some(format!(
                    "Exit IP {address} matches local physical interface address \
                     (tunnel bypass detected)"
                ));
                probe.address = None;
            }
        }
        probe
    }

    /// The device has this address on another interface than the tunnel.
    fn is_own_address(&self, address: &str, tunnel: &str) -> bool {
        let shown = self.ask(&[IP, "-4", "-o", "addr", "show"]);
        let text = shown.map(|shown| shown.text()).unwrap_or_default();
        text.lines().any(|line| {
            let words: Vec<_> = line.split_whitespace().collect();
            let [_, link, _, own, ..] = words[..] else {
                return false;
            };
            link != "lo" && link != tunnel && own.split('/').next() == Some(address)
        })
    }
}

/// Plain text, or JSON with the key `ip`.
fn address_in(answer: &str) -> Result<String, String> {
    let line = answer.trim().lines().next().unwrap_or_default().trim();
    if is_address(line) {
        return Ok(line.into());
    }
    if let Ok(Value::Map(json)) = parse(answer) {
        if let Some(address) = json.text("ip").filter(|ip| is_address(ip)) {
            return Ok(address.into());
        }
    }
    let shown: String = line.chars().take(48).collect();
    Err(format!("Unexpected verify response: {}", quoted(&shown)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_in_an_answer() {
        assert_eq!(address_in("198.51.100.7\n").unwrap(), "198.51.100.7");
        assert_eq!(
            address_in("{\"ip\": \"2001:db8::1\"}\n").unwrap(),
            "2001:db8::1"
        );
        assert_eq!(
            address_in("<html>").unwrap_err(),
            "Unexpected verify response: '<html>'"
        );
        assert!(address_in("").is_err());
    }
}
