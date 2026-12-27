//! Finds the tunnel programs, and a proxy on the USB host.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use cz_os::signals::uninterrupted;

use super::device::Device;
use super::error::{failed, refused, told, Result, NOT_INSTALLED};
use super::files::is_program;
use super::process::Program;
use super::singbox::NEW_FORMAT;
use super::uri::host_port;

struct Engine {
    programs: &'static [&'static str],
    package: &'static str,
    /// The name in Extra Packages, for programs that are not in the image.
    extra: Option<&'static str>,
}

fn engine(name: &str) -> Engine {
    let (programs, package, extra): (&[_], _, _) = match name {
        "ssh" => (&["/usr/bin/ssh"], "openssh-client", None),
        "wg" => (&["/usr/bin/wg"], "wireguard-tools", None),
        "hev" => (&["/usr/bin/hev-socks5-tunnel"], "hev-socks5-tunnel", None),
        "redsocks" => (
            &["/usr/sbin/redsocks", "/usr/bin/redsocks"],
            "redsocks",
            None,
        ),
        "sing-box" => (&["/usr/bin/sing-box"], "sing-box", Some("sing-box")),
        "ligolo" => (
            &["/usr/bin/ligolo-agent", "/usr/bin/ligolo-ng"],
            "ligolo-ng",
            Some("Ligolo-ng"),
        ),
        "tailscale" => (&["/usr/bin/tailscale"], "tailscale", Some("Tailscale")),
        _ => (&["/usr/bin/tor", "/usr/sbin/tor"], "tor", Some("Tor")),
    };
    Engine {
        programs,
        package,
        extra,
    }
}

impl Device {
    pub fn engine_program(&self, name: &str) -> Result<String> {
        if name == "none" {
            return Ok(String::new());
        }
        let variable = format!("CZ_TUNNEL_BIN_{}", name.to_uppercase().replace('-', "_"));
        if let Some(own) = self.var(&variable) {
            if is_program(Path::new(own)) {
                return Ok(own.into());
            }
            return refused(format!("Configured engine binary not found: {own}"));
        }
        if self.sandbox && matches!(name, "wg" | "redsocks") {
            return Ok(format!("/usr/bin/{name}"));
        }
        let engine = engine(name);
        let is_there = |path: &&&str| is_program(Path::new(path));
        let found = engine.programs.iter().find(is_there);
        let found = found.map(|path| path.to_string()).or_else(|| {
            let names = engine
                .programs
                .iter()
                .filter_map(|path| path.rsplit('/').next());
            names
                .into_iter()
                .find_map(|name| self.program_in_path(name))
        });
        let has_daemon = name != "tailscale" || is_program(Path::new(&self.tailscaled()));
        if let Some(found) = found.filter(|_| has_daemon) {
            return Ok(found);
        }
        let package = engine.package;
        let why = match engine.extra {
            Some(label) => format!(
                "Engine '{name}' is not installed.\n\
                 Install from Extra Packages: Settings > Apps & Updates > Extra Packages > {label}\n\
                 Or run in terminal: cz-pkg install \"{label}\" {package}"
            ),
            None => format!(
                "Base engine '{name}' binary is missing (install package: sudo apt install {package})."
            ),
        };
        Err(told(why, NOT_INSTALLED))
    }

    pub fn tailscaled(&self) -> String {
        let own = self.var("CZ_TUNNEL_BIN_TAILSCALED");
        own.unwrap_or("/usr/sbin/tailscaled").into()
    }

    /// The config format changed between versions of `sing-box`.
    pub fn sing_box_version(&self, program: &str) -> (u32, u32) {
        if let Some(own) = self.var("CZ_TUNNEL_SINGBOX_VERSION") {
            return version_in(own).unwrap_or(NEW_FORMAT);
        }
        if self.sandbox {
            return NEW_FORMAT;
        }
        let question = Program {
            argv: &[program, "version"],
            limit: Some(Duration::from_millis(1500)),
            ..Program::default()
        };
        let done = uninterrupted(|| self.run(&question));
        let version = done.ok().and_then(|done| version_in(&done.text()));
        version.unwrap_or(NEW_FORMAT)
    }

    pub fn find_host_proxy(&self, only_socks: bool) -> Result<String> {
        let candidates = self.host_candidates();
        let found: Vec<_> = std::thread::scope(|scope| {
            let probe = |one| scope.spawn(move || probe(one, only_socks));
            let probes: Vec<_> = candidates.iter().map(probe).collect();
            probes
                .into_iter()
                .map(|p| p.join().unwrap_or_default())
                .collect()
        });
        if let Some(uri) = found.into_iter().flatten().next() {
            return Ok(uri);
        }
        let probed: Vec<_> = candidates.iter().map(|(h, p)| format!("{h}:{p}")).collect();
        failed(format!(
            "No {} listener responded within {} ms on {}.\n\
             Expose your host proxy on 10.55.0.2 (e.g. Allow LAN on :7890/:1080, or run \
             'ssh -R 1080 kali@10.55.0.1' from your laptop), or pass --upstream <proto>://host:port.",
            if only_socks { "SOCKS5" } else { "proxy" },
            CONNECT_LIMIT.as_millis(),
            probed.join(", ")
        ))
    }

    /// The first one that answers counts.
    fn host_candidates(&self) -> Vec<(String, u16)> {
        if let Some(own) = self.var("CZ_TUNNEL_HOST_CANDIDATES") {
            let candidate = |item: &str| {
                let (host, port) = item.trim().rsplit_once(':')?;
                Some((host.to_string(), port.parse().ok()?))
            };
            return own.split(',').filter_map(candidate).collect();
        }
        let host = self.var("CZ_TUNNEL_HOST_PEER").unwrap_or("10.55.0.2");
        let mut candidates: Vec<_> = [1080, 7890, 10808, 8080]
            .map(|port| (host.to_string(), port))
            .into();
        // `ssh -R 1080` from the USB host listens here.
        candidates.push(("127.0.0.1".into(), 1080));
        candidates
    }
}

fn version_in(text: &str) -> Option<(u32, u32)> {
    let words = text.split(|c: char| !c.is_ascii_digit() && c != '.');
    words.into_iter().find_map(|word| {
        let mut numbers = word.split('.').map(|n| n.parse().ok());
        Some((numbers.next()??, numbers.next()??))
    })
}

const CONNECT_LIMIT: Duration = Duration::from_millis(250);
const ANSWER_LIMIT: Duration = Duration::from_millis(120);

/// What listens on a port: it asks for SOCKS5 and for HTTP, the likely one first. A listener that
/// does not answer in time gets the usual protocol of its port.
fn probe((host, port): &(String, u16), only_socks: bool) -> Option<String> {
    let address = (host.as_str(), *port).to_socket_addrs().ok()?.next()?;
    let uri = |scheme| format!("{scheme}://{}", host_port(host, port));
    let kind = |question: &[u8]| match answer(address, question) {
        Some(answer) if answer.starts_with(b"\x05") => Some("socks5h"),
        Some(answer) if answer.starts_with(b"HTTP/") => Some("http"),
        _ => None,
    };
    TcpStream::connect_timeout(&address, CONNECT_LIMIT).ok()?;
    let socks = || kind(b"\x05\x01\x00");
    let http = || kind(b"OPTIONS * HTTP/1.0\r\nHost: localhost\r\n\r\n");
    if only_socks {
        return socks().filter(|kind| *kind == "socks5h").map(uri);
    }
    let is_http = matches!(port, 7890 | 8080);
    let found = match is_http {
        true => http().or_else(socks),
        false => socks().or_else(http),
    };
    Some(uri(found.unwrap_or(if is_http {
        "http"
    } else {
        "socks5h"
    })))
}

fn answer(address: SocketAddr, question: &[u8]) -> Option<Vec<u8>> {
    let mut to = TcpStream::connect_timeout(&address, CONNECT_LIMIT).ok()?;
    to.set_read_timeout(Some(ANSWER_LIMIT)).ok()?;
    to.set_write_timeout(Some(ANSWER_LIMIT)).ok()?;
    to.write_all(question).ok()?;
    let mut answer = vec![0; 16];
    let n = to.read(&mut answer).ok()?;
    answer.truncate(n);
    let _ = to.shutdown(Shutdown::Both);
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn versions() {
        assert_eq!(
            version_in("sing-box version 1.11.4\n\nEnvironment: go1.24"),
            Some((1, 11))
        );
        assert_eq!(version_in("1.13"), Some((1, 13)));
        assert_eq!(version_in("sing-box"), None);
    }

    fn listener(answer: &'static [u8]) -> (String, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let _ = client.read(&mut [0; 64]);
                    let _ = client.write_all(answer);
                });
            }
        });
        ("127.0.0.1".into(), port)
    }

    #[test]
    fn a_proxy_is_known_by_its_answer() {
        let ends = |uri: Option<String>, scheme: &str| {
            uri.is_some_and(|uri| uri.starts_with(&format!("{scheme}://127.0.0.1:")))
        };
        let socks = listener(b"\x05\x00");
        assert!(ends(probe(&socks, true), "socks5h") && ends(probe(&socks, false), "socks5h"));
        let http = listener(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        assert!(ends(probe(&http, false), "http"));
        assert_eq!(probe(&http, true), None);
        let other = listener(b"SSH-2.0-x\r\n");
        assert!(ends(probe(&other, false), "socks5h"));
        assert_eq!(probe(&other, true), None);
        let closed = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert_eq!(probe(&("127.0.0.1".into(), closed), false), None);
    }
}
