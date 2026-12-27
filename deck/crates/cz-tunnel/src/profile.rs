//! Saved profiles. Each one is checked when it is imported and again when it is read.

use super::endpoint::{
    host_token, is_fingerprint, remote_forwards, upstream_of_yaml, Ligolo, Proxy, Ssh, Tailscale,
    PROXY_SCHEMES, TAILSCALE_SHOWN,
};
use super::error::{refused, Result};
use super::json::{map, parse, pretty, Map, Value};
use super::net::is_address;
use super::singbox;
use super::switches::{Switches, ENGINES, KEYS as SWITCH_KEYS, SCENES};
use super::text::{is_name, is_space, quoted, quoted_list, strip};
use super::uri::{quote, redact};
use super::wireguard::{self, Wg};
use super::workers::hev_yaml;

const DEFAULT_TOR_UPSTREAM: &str = "socks5h://127.0.0.1:9050";
const LONGEST_KEY: usize = 16384;

#[rustfmt::skip]
const KEYS: [&str; 23] = [
    "schema", "name", "scene", "engine", "upstream", "switches", "created_at", "raw_format",
    "raw_config", "raw_uri", "endpoint", "addresses", "allowed_ips", "dns_servers", "mtu",
    "wg_setconf", "hev_yaml", "ssh", "ssh_private_key", "ssh_known_hosts", "singbox_outbound",
    "ligolo", "tailscale",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub engine: String,
    pub scene: String,
    pub upstream: String,
    /// The switches that differ from the preset of the scene.
    pub switches: Map,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Wg(Wg),
    SingBox {
        outbound: Map,
        raw_format: Option<String>,
    },
    /// `hev`, `redsocks` and `none`.
    Proxy(Proxy),
    Ssh {
        ssh: Ssh,
        private_key: Option<String>,
        known_hosts: Option<String>,
    },
    Ligolo(Ligolo),
    Tailscale(Tailscale),
    Tor,
}

pub fn checked_name(name: &str) -> Result<&str> {
    if is_name(name) {
        return Ok(name);
    }
    // A pasted address or config can end up here, with its password.
    let shown = if name.contains([':', '@', '=']) {
        String::new()
    } else {
        format!(" {}", quoted(name))
    };
    refused(format!(
        "Invalid profile name{shown} (use 1-64 chars: letters, digits, '_', '.', '-')"
    ))
}

fn new(name: Option<&str>, suggested: &str, engine: &str, scene: &str) -> Result<Map> {
    let name = name.filter(|n| !n.is_empty()).unwrap_or(suggested);
    Ok(map! { "name" => checked_name(name)?, "engine" => engine, "scene" => scene })
}

fn dashes(host: &str) -> String {
    host.replace(':', "-")
}

/// A WireGuard config, a `hev` config, or an address, as fields for `Profile::checked`.
pub fn from_text(text: &str, name: Option<&str>) -> Result<Map> {
    let text = strip(text);
    if text.is_empty() {
        return refused("Empty URI cannot be imported");
    }
    if text.contains("[Interface]") && text.contains("[Peer]") {
        let mut out = new(name, "wg-import", "wg", "shield")?;
        out.set("raw_config", text);
        return Ok(out);
    }
    if text.contains("tunnel:") && text.contains("socks5:") {
        let Some(upstream) = upstream_of_yaml(text) else {
            return refused("hev-socks5-tunnel YAML is missing socks5.address or socks5.port");
        };
        let mut out = new(name, "hev-import", "hev", "shield")?;
        out.set("upstream", upstream);
        return Ok(out);
    }
    let scheme = text
        .split_once("://")
        .map(|(scheme, _)| scheme.to_lowercase());
    let scheme = scheme.as_deref().unwrap_or_default();
    if text.starts_with("tskey-") || scheme == "tailscale" {
        let tailscale = Tailscale::parse(text)?;
        let mut out = new(name, "tailscale-dropbox", "tailscale", "dropbox")?;
        out.set("tailscale", tailscale.to_json());
        return Ok(out);
    }
    if PROXY_SCHEMES.contains(&scheme) {
        let proxy = Proxy::parse(text)?;
        let scene = match () {
            _ if proxy.is_usb_host() => "sidekick",
            _ if proxy.is_socks5() => "shield",
            _ => "surgical",
        };
        let engine = if proxy.is_socks5() { "hev" } else { "none" };
        let suggested = format!("{}-{}-{}", proxy.scheme, dashes(&proxy.host), proxy.port);
        let mut out = new(name, &suggested, engine, scene)?;
        out.set("upstream", proxy.uri);
        return Ok(out);
    }
    if scheme == "ssh" || (scheme.is_empty() && text.contains('@') && !text.contains("://")) {
        let ssh = Ssh::parse(text)?;
        let scene = if ssh.remote_forwards.is_empty() {
            "surgical"
        } else {
            "dropbox"
        };
        let mut out = new(name, &format!("ssh-{}", dashes(&ssh.host)), "ssh", scene)?;
        out.set("ssh", ssh.to_json());
        return Ok(out);
    }
    if ["ss", "vless", "trojan", "hy2", "hysteria2"].contains(&scheme) {
        let shared = singbox::from_uri(text)?;
        let mut out = new(name, &shared.name, "sing-box", "shield")?;
        out.set("singbox_outbound", shared.outbound);
        out.set("raw_format", "sing-box-uri");
        return Ok(out);
    }
    if scheme == "ligolo" {
        let ligolo = Ligolo::parse(text)?;
        let mut out = new(
            name,
            &format!("ligolo-{}", dashes(&ligolo.host)),
            "ligolo",
            "dropbox",
        )?;
        out.set("ligolo", ligolo.to_json());
        return Ok(out);
    }
    let shown = if scheme.is_empty() {
        String::new()
    } else {
        format!(": {}", quoted(&redact(text)))
    };
    refused(format!(
        "Unsupported URI or profile format{shown} (supported: WireGuard [Interface]/[Peer], \
         socks5://, http://, ssh://, ss://, vless://, trojan://, hy2://, ligolo://, tailscale://)"
    ))
}

/// A plain `sing-box` config, as other apps export it.
pub fn from_sing_box(config: &Map, name: &str) -> Result<Map> {
    let (outbound, _) = singbox::from_config(config)?;
    let mut out = new(Some(name), "", "sing-box", "shield")?;
    out.set("singbox_outbound", outbound);
    out.set("raw_format", "sing-box-json");
    Ok(out)
}

/// The content of a file, or of stdin: our own profile format, a `sing-box` config, or the rest.
/// `stem` is the name when the content has none.
pub fn from_content(content: &str, name: Option<&str>, stem: &str) -> Result<Map> {
    let content = strip(content);
    if !content.starts_with('{') {
        return from_text(content, name);
    }
    let mut data = match parse(content) {
        Ok(Value::Map(data)) => data,
        Ok(_) => return refused("JSON profile must be an object"),
        Err(e) => return refused(format!("Invalid JSON profile: {e}")),
    };
    let own_name = data.get("name").filter(|v| v.is_true()).map(Value::to_text);
    let name = name
        .map(str::to_string)
        .or(own_name)
        .unwrap_or_else(|| stem.into());
    checked_name(&name)?;
    if data.get("outbounds").is_some() && data.get("engine").is_none() {
        return from_sing_box(&data, &name);
    }
    data.set("name", name);
    Ok(data)
}

fn text_of(from: &Map, key: &str) -> String {
    let value = from.get(key).filter(|v| v.is_true());
    strip(&value.map(Value::to_text).unwrap_or_default()).to_string()
}

fn port_in(from: &Map, default: u16, what: &str) -> Result<u16> {
    let Some(value) = from.get("port") else {
        return Ok(default);
    };
    let port = value.as_integer().and_then(|p| u16::try_from(p).ok());
    match port.filter(|p| *p != 0) {
        Some(port) => Ok(port),
        None => refused(format!("Invalid {what} port {}", value.quoted())),
    }
}

/// The checked switches of a scene with the ones of a profile. The engine comes from the profile,
/// except for a sidekick that only sets proxy variables.
fn check_switches(scene: &str, engine: &str, own: &Map) -> Result<()> {
    let mut switches = Switches::preset(scene)?;
    for (key, value) in &own.0 {
        switches.set(key, value.as_text().unwrap_or_default());
    }
    let only_variables = scene == "sidekick" && switches.scope == "env-only";
    if engine != "none" && own.get("engine").is_none() && !only_variables {
        switches.engine = engine.into();
    }
    switches.checked(scene).map(drop)
}

impl Profile {
    pub fn checked(from: &Map) -> Result<Profile> {
        let unknown = from.other_keys(&KEYS);
        if !unknown.is_empty() {
            let unknown = quoted_list(&unknown);
            return refused(format!(
                "Profile contains unsupported or untrusted fields: {unknown}"
            ));
        }
        let name = from.get("name").filter(|v| v.is_true());
        let name = checked_name(&name.map(Value::to_text).unwrap_or_default())?.to_string();
        let shown = quoted(&name);
        let engine = text_of(from, "engine");
        if !ENGINES.contains(&engine.as_str()) {
            let engine = quoted(&engine);
            return refused(format!("Profile {shown} specifies invalid engine {engine}"));
        }
        let scene = match from.given("scene") {
            None => None,
            Some(Value::Text(scene)) if scene.is_empty() => None,
            Some(Value::Text(scene)) if SCENES.contains(&scene.as_str()) => Some(scene.as_str()),
            Some(other) => {
                let scene = other.quoted();
                return refused(format!("Profile {shown} specifies invalid scene {scene}"));
            }
        };
        let switches = match from.given("switches") {
            None => Map::default(),
            Some(Value::Map(switches)) => switches.clone(),
            Some(_) => return refused(format!("Profile {shown} 'switches' must be an object")),
        };
        let unknown = switches.other_keys(&SWITCH_KEYS);
        if !unknown.is_empty() {
            let unknown = quoted_list(&unknown);
            return refused(format!(
                "Profile {shown} contains unknown switch overrides: {unknown}"
            ));
        }
        if let Some((key, _)) = switches.0.iter().find(|(_, v)| v.as_text().is_none()) {
            return refused(format!(
                "Profile {shown} switch {} must be a string",
                quoted(key)
            ));
        }

        let given = Given {
            from,
            shown,
            scene,
            engine: &engine,
        };
        let (kind, default_scene, upstream) = match engine.as_str() {
            "wg" => given.wireguard()?,
            "sing-box" => given.sing_box()?,
            "ssh" => given.ssh()?,
            "ligolo" => given.ligolo()?,
            "tailscale" => given.tailscale()?,
            "tor" => (Kind::Tor, "surgical", DEFAULT_TOR_UPSTREAM.into()),
            _ => given.proxy()?,
        };
        let scene = scene.unwrap_or(default_scene).to_string();
        check_switches(&scene, &engine, &switches)?;
        Ok(Profile {
            name,
            engine,
            scene,
            upstream,
            switches,
            kind,
        })
    }

    pub fn to_json(&self) -> Map {
        if let Kind::Wg(wg) = &self.kind {
            return wg.to_json(&self.name, &self.scene, &self.switches);
        }
        let mut out = map! {
            "schema" => 1u32,
            "name" => self.name.as_str(),
            "engine" => self.engine.as_str(),
            "scene" => self.scene.as_str(),
            "switches" => self.switches.clone(),
        };
        if let Kind::Ssh {
            private_key,
            known_hosts,
            ..
        } = &self.kind
        {
            for (key, value) in [
                ("ssh_private_key", private_key),
                ("ssh_known_hosts", known_hosts),
            ] {
                if let Some(value) = value {
                    out.set(key, value.as_str());
                }
            }
        }
        out.set("upstream", self.upstream.as_str());
        match &self.kind {
            Kind::SingBox {
                outbound,
                raw_format,
            } => {
                out.set("singbox_outbound", outbound.clone());
                if let Some(format) = raw_format {
                    out.set("raw_format", format.as_str());
                }
            }
            Kind::Proxy(_) => {
                if let Some(yaml) = self.hev_yaml() {
                    out.set("hev_yaml", yaml);
                }
            }
            Kind::Ssh { ssh, .. } => out.set("ssh", ssh.to_json()),
            Kind::Ligolo(ligolo) => out.set("ligolo", ligolo.to_json()),
            Kind::Tailscale(tailscale) => out.set("tailscale", tailscale.to_json()),
            Kind::Wg(_) | Kind::Tor => {}
        }
        out
    }

    fn hev_yaml(&self) -> Option<String> {
        match &self.kind {
            Kind::Proxy(proxy) if self.engine == "hev" => {
                let title = format!("Generated by cz-tunnel profile '{}'", self.name);
                Some(hev_yaml(&title, "tun0", proxy, &proxy.host))
            }
            _ => None,
        }
    }

    /// File names and contents. The `.json` file is last, because it is the one that counts.
    pub fn files(&self) -> Vec<(String, String)> {
        let mut files = Vec::new();
        if let Kind::Wg(wg) = &self.kind {
            files.push((format!("{}.conf", self.name), wg.quick.clone()));
        }
        if let Some(yaml) = self.hev_yaml() {
            files.push((format!("{}.yml", self.name), yaml));
        }
        let json = match &self.kind {
            // `sing-box` can run this file as it is.
            Kind::SingBox { outbound, .. }
                if self.scene == "shield" && self.switches.0.is_empty() =>
            {
                singbox::tunnel_config(outbound, "tun0", singbox::NEW_FORMAT)
            }
            _ => self.to_json(),
        };
        files.push((format!("{}.json", self.name), pretty(&json) + "\n"));
        files
    }

    /// The line for the panel, which has no secrets.
    pub fn summary(&self, storage: &str) -> Map {
        map! {
            "name" => self.name.as_str(),
            "storage" => storage,
            "scene" => self.scene.as_str(),
            "engine" => self.engine.as_str(),
            "upstream" => redact(&self.upstream),
        }
    }
}

type Made = (Kind, &'static str, String);

struct Given<'a> {
    from: &'a Map,
    /// The name of the profile, for errors.
    shown: String,
    scene: Option<&'a str>,
    engine: &'a str,
}

impl Given<'_> {
    fn upstream(&self) -> Option<&str> {
        self.from.text("upstream").filter(|u| !strip(u).is_empty())
    }

    fn texts(&self, key: &str, what: &str) -> Result<Vec<String>> {
        match self
            .from
            .get(key)
            .filter(|v| v.is_true())
            .map(Value::as_texts)
        {
            None => Ok(Vec::new()),
            Some(Some(list)) => Ok(list),
            Some(None) => refused(format!("WireGuard {key} must be a list of {what} strings")),
        }
    }

    fn wireguard(&self) -> Result<Made> {
        let text = |key| match self.from.get(key).filter(|v| v.is_true()) {
            None => Ok(None),
            Some(Value::Text(text)) => Ok(Some(text)),
            Some(_) => refused(format!("WireGuard {key} must be a string")),
        };
        let wg = if let Some(config) = text("raw_config")? {
            wireguard::parse(config)?
        } else if let Some(setconf) = text("wg_setconf")? {
            let addresses = self.texts("addresses", "CIDR")?;
            let dns = self.texts("dns_servers", "IP")?;
            if let Some(bad) = dns.iter().find(|item| !is_address(strip(item))) {
                return refused(format!("Invalid WireGuard DNS server {}", quoted(bad)));
            }
            let mtu = self.from.given("mtu").map(Value::to_text);
            wireguard::parse(&wireguard::with_interface(
                setconf,
                &addresses,
                &dns,
                mtu.as_deref(),
            ))?
        } else {
            return refused(format!(
                "WireGuard profile {} is missing [Interface]/[Peer] configuration",
                self.shown
            ));
        };
        let upstream = wg.upstream();
        Ok((Kind::Wg(wg), "shield", upstream))
    }

    fn sing_box(&self) -> Result<Made> {
        let raw = self.from.text("raw_uri").filter(|u| !strip(u).is_empty());
        let shown_only = |u: &&str| u.contains("://") && !u.contains("***");
        let outbound = if let Some(Value::Map(outbound)) = self.from.get("singbox_outbound") {
            singbox::checked(outbound)?
        } else if let Some(uri) = raw.or_else(|| self.upstream().filter(shown_only)) {
            singbox::from_uri(uri)?.outbound
        } else {
            return refused(format!(
                "sing-box profile {} requires a valid singbox_outbound or URI",
                self.shown
            ));
        };
        let upstream = singbox::shown(&outbound);
        let raw_format = self.from.text("raw_format").map(str::to_string);
        Ok((
            Kind::SingBox {
                outbound,
                raw_format,
            },
            "shield",
            upstream,
        ))
    }

    fn proxy(&self) -> Result<Made> {
        let scene = self.scene.map_or("None".into(), quoted);
        let only = |scenes: &[&str]| self.scene.is_none_or(|scene| scenes.contains(&scene));
        if self.engine == "none" && !only(&["sidekick", "surgical"]) {
            return refused(format!("Engine 'none' is not valid for scene {scene}"));
        }
        if self.engine == "redsocks" && !only(&["iot-tap"]) {
            return refused(format!(
                "Engine 'redsocks' is only valid for scene 'iot-tap' (got {scene})"
            ));
        }
        let given = self.from.get("upstream").filter(|v| v.is_true());
        let given_text = given.map(Value::to_text).unwrap_or_default();
        let mut upstream = self.upstream().map(str::to_string);
        if given_text.is_empty() || given_text.starts_with("hev://") {
            if let Some(yaml) = self.from.text("hev_yaml") {
                upstream = upstream_of_yaml(yaml);
            }
        }
        let Some(upstream) = upstream else {
            return refused(format!(
                "Profile {} requires a valid proxy upstream URI",
                self.shown
            ));
        };
        let proxy = Proxy::parse(&upstream)?;
        if self.engine == "hev" && !proxy.is_socks5() {
            return refused(format!(
                "Engine 'hev' requires a socks5:// or socks5h:// upstream (got {}://)",
                proxy.scheme
            ));
        }
        let scene = match self.engine {
            "redsocks" => "iot-tap",
            _ if proxy.is_usb_host() => "sidekick",
            "hev" => "shield",
            _ => "surgical",
        };
        let upstream = proxy.uri.clone();
        Ok((Kind::Proxy(proxy), scene, upstream))
    }

    fn ssh(&self) -> Result<Made> {
        let ssh = if let Some(Value::Map(ssh)) = self.from.get("ssh") {
            let unknown = ssh.other_keys(&["user", "host", "port", "remote_forwards", "uri"]);
            if !unknown.is_empty() {
                let unknown = quoted_list(&unknown);
                return refused(format!(
                    "Profile {} ssh block contains disallowed fields: {unknown}",
                    self.shown
                ));
            }
            let host = host_token(&text_of(ssh, "host"), "SSH host")?;
            let port = port_in(ssh, 22, "SSH")?;
            let user = text_of(ssh, "user");
            if !user.is_empty() && !is_name(&user) {
                return refused(format!("Invalid SSH user {}", quoted(&user)));
            }
            let forwards = match ssh
                .get("remote_forwards")
                .filter(|v| v.is_true())
                .map(Value::as_texts)
            {
                None => Vec::new(),
                Some(Some(list)) => remote_forwards(list.iter().map(String::as_str))?,
                Some(None) => return refused("SSH remote_forwards must be a list of strings"),
            };
            Ssh {
                user,
                host,
                port,
                remote_forwards: forwards,
            }
        } else if let Some(upstream) = self.upstream() {
            Ssh::parse(upstream)?
        } else {
            return refused(format!(
                "SSH profile {} requires an ssh block or ssh:// upstream",
                self.shown
            ));
        };
        let private_key = match self.from.given("ssh_private_key") {
            None => None,
            Some(Value::Text(key)) if key.chars().count() <= LONGEST_KEY && is_private_key(key) => {
                Some(format!("{}\n", strip(key)))
            }
            Some(_) => return refused("Invalid ssh_private_key PEM format"),
        };
        let known_hosts = match self.from.given("ssh_known_hosts") {
            None => None,
            Some(Value::Text(hosts))
                if hosts.chars().count() <= LONGEST_KEY && is_known_hosts(hosts) =>
            {
                Some(format!("{}\n", strip(hosts)))
            }
            Some(_) => return refused("Invalid ssh_known_hosts content"),
        };
        let scene = if ssh.remote_forwards.is_empty() {
            "surgical"
        } else {
            "dropbox"
        };
        let upstream = ssh.uri();
        let kind = Kind::Ssh {
            ssh,
            private_key,
            known_hosts,
        };
        Ok((kind, scene, upstream))
    }

    fn ligolo(&self) -> Result<Made> {
        let ligolo = if let Some(Value::Map(from)) = self.from.get("ligolo") {
            let known = ["host", "port", "connect", "fingerprint", "insecure", "uri"];
            let unknown = from.other_keys(&known);
            if !unknown.is_empty() {
                return refused(format!(
                    "Disallowed ligolo fields: {}",
                    quoted_list(&unknown)
                ));
            }
            let host = host_token(&text_of(from, "host"), "Ligolo-ng host")?;
            let port = port_in(from, 443, "Ligolo-ng")?;
            let fingerprint = text_of(from, "fingerprint");
            if !fingerprint.is_empty() && !is_fingerprint(&fingerprint) {
                return refused("Invalid Ligolo-ng TLS fingerprint");
            }
            Ligolo {
                host,
                port,
                fingerprint,
                insecure: from.get("insecure").is_some_and(Value::is_true),
            }
        } else if let Some(upstream) = self.upstream() {
            Ligolo::parse(upstream)?
        } else {
            return refused(format!(
                "Ligolo-ng profile {} requires ligolo:// upstream",
                self.shown
            ));
        };
        let upstream = ligolo.uri();
        Ok((Kind::Ligolo(ligolo), "dropbox", upstream))
    }

    fn tailscale(&self) -> Result<Made> {
        let tailscale = if let Some(Value::Map(from)) = self.from.get("tailscale") {
            let options = ["routes", "login_server", "hostname"];
            let unknown = from.other_keys(&["authkey", "uri", options[0], options[1], options[2]]);
            if !unknown.is_empty() {
                return refused(format!(
                    "Disallowed tailscale fields: {}",
                    quoted_list(&unknown)
                ));
            }
            let key = strip(from.text("authkey").unwrap_or_default());
            if key.is_empty()
                || key.chars().count() > 256
                || key.contains(|c| is_space(c) || c < '!')
            {
                return refused("Invalid Tailscale authkey");
            }
            let given = options.iter().filter_map(|name| {
                let value = from.get(name).filter(|v| v.is_true())?;
                Some(format!("{name}={}", quote(&value.to_text(), "/")))
            });
            let query = given.collect::<Vec<_>>().join("&");
            Tailscale::parse(&format!("tailscale://{}?{query}", quote(key, "")))?
        } else if let Some(upstream) = self.upstream() {
            Tailscale::parse(upstream)?
        } else {
            return refused(format!("Tailscale profile {} requires authkey", self.shown));
        };
        Ok((
            Kind::Tailscale(tailscale),
            "dropbox",
            TAILSCALE_SHOWN.into(),
        ))
    }
}

pub fn is_private_key(text: &str) -> bool {
    !text.contains('\0')
        && strip(text).starts_with("-----BEGIN ")
        && text.contains("PRIVATE KEY-----")
}

pub fn is_known_hosts(text: &str) -> bool {
    !text.contains('\0') && !strip(text).is_empty()
}

/// The address of a proxy that a sidekick found on the USB host.
pub fn host_proxy(uri: &str, name: Option<&str>) -> Result<Map> {
    let mut out = from_text(uri, Some(name.unwrap_or("host-auto")))?;
    out.set("engine", "none");
    out.set("scene", "sidekick");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(json: &str) -> Result<Profile> {
        Profile::checked(&from_content(json, None, "stem")?)
    }

    #[test]
    fn wireguard_from_parts_keeps_its_address() {
        let key = "A".repeat(43) + "=";
        let json = |more: &str| {
            format!(
                r#"{{"name": "p", "engine": "wg",
                    "wg_setconf": "[Interface]\nPrivateKey = {key}\n[Peer]\nPublicKey = {key}"{more}}}"#
            )
        };
        let profile = checked(&json(
            r#", "addresses": ["10.9.0.2/16 ", "fd00::2/64"], "dns_servers": ["10.9.0.1"], "mtu": 1300"#,
        ));
        let profile = profile.unwrap();
        let Kind::Wg(wg) = &profile.kind else {
            panic!("{profile:?}");
        };
        assert_eq!(
            (wg.addresses.as_slice(), wg.mtu),
            (
                ["10.9.0.2/16", "fd00::2/64"].map(String::from).as_slice(),
                1300
            )
        );
        assert_eq!(wg.dns_servers, ["10.9.0.1"]);
        assert_eq!(Profile::checked(&profile.to_json()).unwrap(), profile);

        for bad in [
            r#", "addresses": ["10.0.0.300/32"]"#,
            r#", "addresses": "10.0.0.3/32""#,
            r#", "dns_servers": ["dns.example"]"#,
            r#", "mtu": 100"#,
            r#", "mtu": true"#,
        ] {
            assert!(
                checked(&json(bad))
                    .unwrap_err()
                    .to_string()
                    .contains("WireGuard"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_tailscale_key_does_not_change_when_it_is_saved() {
        let json = r#"{"name": "t", "engine": "tailscale", "tailscale": {"authkey": "k%2F%25@A/", "routes": "none"}}"#;
        let profile = checked(json).unwrap();
        let Kind::Tailscale(tailscale) = &profile.kind else {
            panic!("{profile:?}");
        };
        assert_eq!(tailscale.authkey, "k%2F%25@A/");
        assert_eq!(Profile::checked(&profile.to_json()).unwrap(), profile);
    }

    #[test]
    fn a_profile_that_could_not_be_read_again_is_refused() {
        for bad in [
            r#"{"engine": "ligolo", "scene": "shield", "upstream": "ligolo://h"}"#,
            r#"{"engine": "tor", "switches": {"killswitch": "strict"}}"#,
            r#"{"engine": "tor", "switches": {"dns": "nope"}}"#,
        ] {
            assert!(checked(bad).is_err(), "{bad}");
        }
        assert_eq!(checked(r#"{"engine": "tor"}"#).unwrap().name, "stem");
    }
}
