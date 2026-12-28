//! Everything that `up` can check before it changes something. A wrong profile, a missing program
//! or an unknown server must not cost the tunnel that is up now.

use std::path::{Path, PathBuf};

use cz_os::users;

use super::cli::Up;
use super::device::Device;
use super::endpoint::{Ligolo, Proxy, Ssh, Tailscale};
use super::error::{refused, Result};
use super::files::{read_checked, read_file, Owner};
use super::json::{parse, Map, Value};
use super::network::LAN;
use super::profile::{is_known_hosts, is_private_key, Kind, Profile};
use super::routes::{Wanted, TAP_LINK};
use super::singbox;
use super::state::State;
use super::store::PERSISTENT;
use super::switches::{engines_of, is_device_tunnel, Switches, SCENES};
use super::text::strip;
use super::wireguard::{self, Wg};

pub struct Plan {
    pub scene: String,
    pub switches: Switches,
    pub profile: Option<String>,
    /// The program of the engine. Empty without one.
    pub program: String,
    pub target: Target,
    /// The address of the server, when a scene needs it. Under a kill switch, no DNS works.
    pub address: Option<String>,
    /// `hotspot` or `lan`.
    pub share_mode: String,
    pub ca_cert: Option<String>,
}

pub enum Target {
    Proxy(Proxy),
    Wg(Wg),
    SingBox { outbound: Map, shown: String },
    Ssh { ssh: Ssh, login: Login },
    Ligolo(Ligolo),
    Tailscale(Tailscale),
    Tor,
}

/// What `ssh` needs from the user. The worker cannot read their home folder.
#[derive(Default)]
pub struct Login {
    /// File names without the instance, and private keys.
    pub keys: Vec<(String, String)>,
    pub known_hosts: String,
    /// The user gave the host keys, so an unknown one is an error.
    pub is_pinned: bool,
}

impl Plan {
    /// `before` is the session that ends for this one.
    pub fn new(device: &Device, up: &Up, before: &State) -> Result<Plan> {
        let mut upstream = up.upstream.as_deref();
        let mut profile = None;
        match up.profile.as_deref() {
            Some(uri) if uri.contains("://") => upstream = upstream.or(Some(uri)),
            Some(name) => profile = Some(device.profile(name)?),
            None => {}
        }
        let given = Given {
            device,
            up,
            upstream: upstream.filter(|text| !text.is_empty()),
            profile: profile.as_ref(),
        };
        let scene = up
            .scene
            .as_deref()
            .or(given.profile.map(|p| p.scene.as_str()));
        let Some(scene) = scene.filter(|scene| !scene.is_empty()) else {
            return refused(format!("Missing --scene <{}>", SCENES.join("|")));
        };
        let switches = given.switches(scene)?;
        let program = device.engine_program(&switches.engine)?;
        if switches.engine == "tor" && is_device_tunnel(&switches.scope) {
            device.engine_program("hev")?;
        }
        let (target, is_probed) = given.target(scene, &switches)?;
        let name = given.profile.map(|p| p.name.clone());
        let mut plan = Plan {
            // The panel shows the tunnel over USB by this name, too.
            profile: name.or_else(|| {
                let is_usb = is_probed || (scene == "sidekick" && switches.scope == "global-tun");
                is_usb.then(|| "host-auto".into())
            }),
            scene: scene.into(),
            program,
            target,
            address: None,
            share_mode: match up.share_mode.as_deref() {
                Some("to-lan" | "lan") => "lan".into(),
                _ => "hotspot".into(),
            },
            ca_cert: given.ca_cert(scene)?,
            switches,
        };
        plan.check_network(device, before)?;
        plan.address = plan.resolve(device)?;
        Ok(plan)
    }

    pub fn link(&self) -> Option<&'static str> {
        let engine = self.switches.engine.as_str();
        match self.switches.scope.as_str() {
            "global-tun" | "gateway-share" | "reverse-pivot" if engine == "wg" => Some("wg0"),
            "global-tun" | "gateway-share" => Some("tun0"),
            "ingress-tap" if engine == "hev" => Some(TAP_LINK),
            "reverse-pivot" if engine == "tailscale" => Some("tailscale0"),
            _ => None,
        }
    }

    /// Nothing of somebody else is in the way.
    fn check_network(&self, device: &Device, before: &State) -> Result<()> {
        if let Some(link) = self.link() {
            device.check_link_is_free(link, &before.owned.ifaces)?;
        }
        let wanted = match self.switches.scope.as_str() {
            "global-tun" | "gateway-share" => {
                let state = State {
                    switches: self.switches.clone(),
                    has_ipv6_tun: matches!(&self.target, Target::Wg(wg) if wg.has_ipv6()),
                    bypass_uid: match self.target {
                        Target::Tor => device.tor_uid(),
                        _ => None,
                    },
                    ..State::default()
                };
                let share = device.share().filter(|_| self.scene == "travel-router");
                Wanted::device(&state, share.as_ref(), None)
            }
            "ingress-tap" if self.switches.engine == "hev" => Wanted::tap(),
            _ => return Ok(()),
        };
        device.check_routes_are_free(&wanted, &before.owned.routing)
    }

    fn resolve(&self, device: &Device) -> Result<Option<String>> {
        let scope = self.switches.scope.as_str();
        let host = match &self.target {
            Target::Proxy(proxy) if is_device_tunnel(scope) || scope == "ingress-tap" => {
                proxy.host.clone()
            }
            Target::Wg(wg) => match wg.server() {
                Some((host, _)) => host,
                None => return Ok(None),
            },
            Target::SingBox { outbound, .. } => singbox::server(outbound).0.into(),
            _ => return Ok(None),
        };
        match device.resolve(&host) {
            // `sing-box` can ask by itself later, and so does a dropbox when the cable is in.
            Err(_) if scope == "local-socks" => Ok(None),
            Err(_) if scope == "reverse-pivot" && !device.has_link(LAN) => Ok(None),
            found => found.map(Some),
        }
    }
}

struct Given<'a> {
    device: &'a Device,
    up: &'a Up,
    upstream: Option<&'a str>,
    profile: Option<&'a Profile>,
}

impl Given<'_> {
    /// Options count more than the profile, and the profile more than the scene.
    fn switches(&self, scene: &str) -> Result<Switches> {
        let mut switches = Switches::preset(scene)?;
        let is_given = |key: &str| self.up.switches.iter().any(|(k, _)| *k == key);
        if let Some(profile) = self.profile {
            for (key, value) in &profile.switches.0 {
                switches.set(key, value.as_text().unwrap_or_default());
            }
            let mut scopes = self.up.switches.iter().filter(|(key, _)| *key == "scope");
            let scope = scopes
                .next_back()
                .map_or(&switches.scope, |(_, scope)| scope);
            if profile.engine != "none" && engines_of(scope).contains(&profile.engine.as_str()) {
                switches.engine.clone_from(&profile.engine);
            }
        }
        for (key, value) in &self.up.switches {
            switches.set(key, value);
        }
        if scene == "sidekick" && switches.scope == "global-tun" {
            if !is_given("engine") && switches.engine == "none" {
                switches.engine = "hev".into();
            }
            if !is_given("dns") && switches.dns == "untouched" {
                switches.dns = "tunnel-strict".into();
            }
        } else if !is_given("engine") {
            if let Some(engine) = self.engine_of_upstream(scene, &switches) {
                switches.engine = engine.into();
            }
        }
        switches.checked(scene)
    }

    /// The engine that understands the address.
    fn engine_of_upstream(&self, scene: &str, switches: &Switches) -> Option<&'static str> {
        let proxy = match self.profile.map(|p| &p.kind) {
            Some(Kind::Proxy(proxy)) => Some(proxy.uri.as_str()),
            _ => None,
        };
        let address = self.upstream.or(proxy)?;
        let scheme = address
            .split_once("://")
            .map(|(scheme, _)| scheme.to_lowercase());
        let is_wg = switches.engine == "wg";
        let is_wg_profile = self.profile.is_some_and(|p| p.engine == "wg");
        match (scene, scheme.as_deref().unwrap_or_default()) {
            ("shield" | "travel-router", _) if !is_wg || is_wg_profile => None,
            ("shield" | "travel-router" | "iot-tap", "socks5" | "socks5h") => Some("hev"),
            ("shield" | "travel-router", "http" | "https") => Some("sing-box"),
            ("iot-tap", "http" | "https" | "socks4" | "socks4a") => Some("redsocks"),
            ("surgical", "socks5" | "socks5h" | "socks4" | "socks4a" | "http" | "https") => {
                Some("none")
            }
            (
                "shield" | "travel-router" | "surgical",
                "ss" | "vless" | "trojan" | "hy2" | "hysteria2",
            ) => Some("sing-box"),
            ("dropbox", "ssh") => Some("ssh"),
            ("dropbox", "ligolo") => Some("ligolo"),
            ("dropbox", "tailscale") => Some("tailscale"),
            ("dropbox", "") if address.starts_with("tskey-") => Some("tailscale"),
            ("dropbox", "") if address.contains('@') => Some("ssh"),
            _ => None,
        }
    }

    /// The server, and whether it was found on the USB host.
    fn target(&self, scene: &str, switches: &Switches) -> Result<(Target, bool)> {
        let kind = self.profile.map(|p| &p.kind);
        let target = match switches.engine.as_str() {
            "wg" => Target::Wg(self.wireguard(scene)?),
            "sing-box" => {
                let (outbound, shown) = self.sing_box()?;
                Target::SingBox { outbound, shown }
            }
            "ssh" => {
                let ssh = match (kind, self.upstream) {
                    (Some(Kind::Ssh { ssh, .. }), _) => ssh.clone(),
                    (_, Some(address)) => Ssh::parse(address)?,
                    _ if scene == "dropbox" => return refused(
                        "Dropbox SSH mode requires --upstream ssh://[user@]jumpbox[:port] or --profile <name>",
                    ),
                    _ => return refused(
                        "Surgical SSH mode requires --upstream ssh://[user@]host[:port] or --profile <name>",
                    ),
                };
                Target::Ssh {
                    ssh,
                    login: self.login(switches.storage == PERSISTENT)?,
                }
            }
            "ligolo" => Target::Ligolo(match (kind, self.upstream) {
                (Some(Kind::Ligolo(ligolo)), _) => ligolo.clone(),
                (_, Some(address)) => Ligolo::parse(address)?,
                _ => return refused(
                    "Dropbox Ligolo-ng mode requires --upstream ligolo://<c2-host>[:443] or --profile <name>",
                ),
            }),
            "tailscale" => Target::Tailscale(match (kind, self.upstream) {
                (Some(Kind::Tailscale(tailscale)), _) => tailscale.clone(),
                (_, Some(address)) => Tailscale::parse(address)?,
                _ => return refused(
                    "Dropbox Tailscale mode requires --upstream tailscale://<authkey> or --profile <name>",
                ),
            }),
            "tor" => Target::Tor,
            engine => return self.proxy(scene, engine),
        };
        Ok((target, false))
    }

    fn proxy(&self, scene: &str, engine: &str) -> Result<(Target, bool)> {
        let is_auto = |address: &str| address == "host-auto";
        let saved = match self.profile.map(|p| &p.kind) {
            Some(Kind::Proxy(proxy)) => Some(proxy),
            _ => None,
        };
        let is_missing = self.upstream.map_or(saved.is_none(), is_auto);
        let is_probed = scene == "sidekick" && (is_missing || self.up.from_host);
        let proxy = match (self.upstream, saved) {
            _ if is_probed => Proxy::parse(&self.device.find_host_proxy(engine == "hev")?)?,
            (Some(address), _) if !is_auto(address) => Proxy::parse(address)?,
            (None, Some(proxy)) => proxy.clone(),
            _ => return refused(match scene {
                "iot-tap" => "Scene 'iot-tap' requires --upstream <socks5|http>://<workstation-ip>:<port> or --profile <name>".into(),
                "surgical" => format!("Surgical mode with --engine {engine} requires --upstream <socks5|http>://host:port"),
                _ => "Engine 'hev' requires --upstream socks5://host:port or --profile <name>".into(),
            }),
        };
        if engine == "hev" && scene != "surgical" && !proxy.is_socks5() {
            return refused(format!(
                "hev-socks5-tunnel requires a socks5:// or socks5h:// upstream (got {}://)",
                proxy.scheme
            ));
        }
        Ok((Target::Proxy(proxy), is_probed))
    }

    fn wireguard(&self, scene: &str) -> Result<Wg> {
        let text = match (self.profile, self.upstream) {
            (
                Some(Profile {
                    kind: Kind::Wg(wg), ..
                }),
                _,
            ) => return Ok(wg.clone()),
            (None, Some(path)) => read_file(Path::new(path))?,
            _ => None,
        };
        match text {
            Some(text) => wireguard::parse(&text),
            None if scene == "dropbox" => refused(
                "Dropbox WireGuard mode requires a WireGuard profile (--profile <name>) or --upstream /path/to/wg.conf",
            ),
            None => refused(
                "Engine 'wg' requires a WireGuard profile (--profile <name>, or import one first via cz-tunnel import)",
            ),
        }
    }

    fn sing_box(&self) -> Result<(Map, String)> {
        let from_uri = |uri: &str| singbox::from_uri(uri).map(|s| (s.outbound, s.shown));
        if let Some(upstream) = self.upstream {
            let Some(text) = read_file(Path::new(upstream))? else {
                return from_uri(upstream);
            };
            return match parse(&text) {
                Ok(Value::Map(config)) => singbox::from_config(&config),
                Ok(_) => refused(format!("{upstream} must be a JSON object")),
                Err(e) => refused(format!("Cannot read sing-box config {upstream}: {e}")),
            };
        }
        match self.profile.map(|p| &p.kind) {
            Some(Kind::SingBox { outbound, .. }) => {
                Ok((outbound.clone(), singbox::shown(outbound)))
            }
            Some(Kind::Proxy(proxy)) => from_uri(&proxy.uri),
            _ => refused(
                "Engine 'sing-box' requires a sing-box profile (--profile <name>) or \
                 --upstream <ss|vless|trojan|hy2|socks5|http>://...",
            ),
        }
    }

    /// For the device under test, which has to trust it.
    fn ca_cert(&self, scene: &str) -> Result<Option<String>> {
        if scene != "iot-tap" {
            return Ok(None);
        }
        if let Some(path) = &self.up.ca_cert {
            return match read_file(Path::new(path))? {
                None => refused(format!("CA certificate file not found: {path}")),
                found => Ok(found),
            };
        }
        for folder in [&self.device.run_dir, &self.device.etc_dir] {
            if let Some(found) = read_file(&folder.join("ca.crt"))? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn login(&self, is_persistent: bool) -> Result<Login> {
        let (saved_key, saved_hosts) = match self.profile.map(|p| &p.kind) {
            Some(Kind::Ssh {
                private_key,
                known_hosts,
                ..
            }) => (private_key.clone(), known_hosts.clone()),
            _ => (None, None),
        };
        let key = match &self.up.ssh_key {
            Some(path) => Some(self.given_file(path, "identity key", |text| {
                if is_private_key(text) {
                    return Ok(());
                }
                refused(format!("Invalid SSH private key format in {path}"))
            })?),
            None => saved_key,
        };
        let hosts = match &self.up.ssh_known_hosts {
            Some(path) => Some(self.given_file(path, "known_hosts", |text| {
                if is_known_hosts(text) {
                    return Ok(());
                }
                refused(format!("Invalid or empty SSH known_hosts file: {path}"))
            })?),
            None => saved_hosts,
        };
        let homes = self.device.homes();
        let whole = |text: String| format!("{}\n", strip(&text));
        Ok(Login {
            is_pinned: hosts.is_some(),
            known_hosts: match hosts {
                Some(hosts) => whole(hosts),
                None => self.device.known_hosts(&homes, is_persistent),
            },
            keys: match key {
                Some(key) => vec![(String::new(), whole(key))],
                None => found_keys(&homes)
                    .into_iter()
                    .enumerate()
                    .map(|(i, key)| (format!("-id_{i}"), whole(key)))
                    .collect(),
            },
        })
    }

    /// A file of the user who typed the command. `sudo` can read all files, and they cannot.
    fn given_file(
        &self,
        path: &str,
        what: &str,
        check: impl Fn(&str) -> Result<()>,
    ) -> Result<String> {
        let caller = self.device.var("SUDO_UID").and_then(|uid| uid.parse().ok());
        let owner = caller.map_or(Owner::Anybody, Owner::RootOr);
        let Some(text) = read_checked(Path::new(path), owner)? else {
            return refused(format!(
                "SSH {what} file not found (or is a symlink): {path}"
            ));
        };
        check(&text)?;
        Ok(text)
    }
}

impl Device {
    /// `tor` runs as this user, and its own traffic goes around the tunnel.
    pub fn tor_uid(&self) -> Option<u32> {
        match self.var("CZ_TUNNEL_TOR_UID") {
            Some(uid) => uid.parse().ok(),
            None => users::user("debian-tor").map(|user| user.uid),
        }
    }

    /// Home folders with keys for `ssh`, and who must own the files.
    fn homes(&self) -> Vec<(PathBuf, Owner)> {
        if let Some(own) = self.var("CZ_TUNNEL_SSH_SEARCH_HOMES") {
            let homes = own.split(':').filter(|home| !home.trim().is_empty());
            return homes
                .map(|home| (home.trim().into(), Owner::Anybody))
                .collect();
        }
        let caller = self.var("SUDO_USER").filter(|user| *user != "root");
        let root = (users::euid() == 0).then_some("root");
        let mut homes: Vec<(PathBuf, Owner)> = Vec::new();
        for user in [caller, root, Some("kali")]
            .into_iter()
            .flatten()
            .filter_map(users::user)
        {
            if !homes.iter().any(|(home, _)| *home == user.home) {
                homes.push((user.home, Owner::Only(user.uid)));
            }
        }
        homes
    }

    /// Without the host keys, the first connection of each session would trust anybody.
    fn known_hosts(&self, homes: &[(PathBuf, Owner)], is_persistent: bool) -> String {
        let own = is_persistent.then(|| (self.etc_dir.join("known_hosts"), Owner::Anybody));
        let in_home = |(home, owner): &(PathBuf, Owner)| (home.join(".ssh/known_hosts"), *owner);
        let files = own.into_iter().chain(homes.iter().map(in_home));
        let mut lines: Vec<String> = Vec::new();
        for text in files.filter_map(|(path, owner)| read_checked(&path, owner).ok()?) {
            for line in text.lines().map(strip) {
                let is_new = !line.is_empty() && !lines.iter().any(|seen| seen == line);
                if is_new && !line.contains('\0') {
                    lines.push(line.into());
                }
            }
        }
        lines.iter().map(|line| format!("{line}\n")).collect()
    }
}

fn found_keys(homes: &[(PathBuf, Owner)]) -> Vec<String> {
    let names = ["id_ed25519", "id_ecdsa", "id_rsa"];
    let paths = homes
        .iter()
        .flat_map(|(home, owner)| names.map(|name| (home.join(".ssh").join(name), *owner)));
    let keys = paths.filter_map(|(path, owner)| read_checked(&path, owner).ok()?);
    keys.filter(|key| is_private_key(key)).collect()
}
