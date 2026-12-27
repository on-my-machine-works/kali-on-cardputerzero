//! `sing-box` servers: from shared addresses, from its own JSON, and as a config for the worker.

use super::base64;
use super::endpoint::{host_token, Proxy, PROXY_SCHEMES};
use super::error::{refused, Result};
use super::json::{map, Map, Value};
use super::net::is_address;
use super::text::{is_space, quoted, quoted_list, slug, strip};
use super::uri::{bracketed, host_port, redact, split, unquote, Query};
use super::wireguard::MARK;

const TYPES: [&str; 6] = [
    "http",
    "hysteria2",
    "shadowsocks",
    "socks",
    "trojan",
    "vless",
];
#[rustfmt::skip]
const KEYS: [&str; 21] = [
    "type", "tag", "server", "server_port", "method", "password", "uuid", "flow", "network",
    "packet_encoding", "version", "username", "tls", "transport", "obfs", "up_mbps", "down_mbps",
    "plugin", "plugin_opts", "udp_over_tcp", "routing_mark",
];
#[rustfmt::skip]
const TEXT_KEYS: [&str; 10] = [
    "method", "password", "uuid", "flow", "network", "packet_encoding", "version", "username",
    "plugin", "plugin_opts",
];
const TLS_KEYS: [&str; 6] = [
    "enabled",
    "server_name",
    "insecure",
    "alpn",
    "utls",
    "reality",
];
const TRANSPORT_KEYS: [&str; 6] = ["type", "path", "headers", "service_name", "host", "method"];

/// A server from an address, with a name for its profile and the text to show.
#[derive(Debug)]
pub struct Shared {
    pub outbound: Map,
    pub name: String,
    pub shown: String,
}

fn outbound(kind: &str, host: &str, port: u16) -> Map {
    map! { "type" => kind, "tag" => "proxy", "server" => host, "server_port" => port }
}

fn name_or(title: &str, kind: &str, host: &str, port: u16) -> String {
    let name = slug(title);
    if name.is_empty() {
        format!("{kind}-{}-{port}", host.replace(':', "-"))
    } else {
        name
    }
}

/// `ss://`, `vless://`, `trojan://`, `hy2://`, or a proxy address.
pub fn from_uri(text: &str) -> Result<Shared> {
    let shared = read(text)?;
    Ok(Shared {
        outbound: checked(&shared.outbound)?,
        ..shared
    })
}

fn read(text: &str) -> Result<Shared> {
    let text = strip(text);
    let Some((scheme, rest)) = text.split_once("://") else {
        return refused("sing-box needs an address with a scheme, such as vless:// or trojan://");
    };
    let scheme = scheme.to_lowercase();
    if scheme == "ss" {
        return shadowsocks(rest);
    }
    let is_proxy = PROXY_SCHEMES.contains(&scheme.as_str());
    if is_proxy && !scheme.starts_with("socks4") {
        return proxy(&Proxy::parse(text)?, "");
    }

    let uri = split(text, &format!("{scheme}:// URI"))?;
    let host = uri.host();
    let Ok(port) = uri.port() else {
        return refused(format!("Invalid port in {scheme}:// URI"));
    };
    let Some(port) = port.filter(|p| *p != 0 && !host.is_empty()) else {
        return refused(format!("{scheme}:// URI requires valid host and port"));
    };
    let mut secret = unquote(uri.user());
    if let Some(password) = uri.password().filter(|p| !p.is_empty()) {
        secret = format!("{secret}:{}", unquote(password));
    }
    if secret.is_empty() {
        return refused(format!(
            "{scheme}:// URI requires UUID or password before '@'"
        ));
    }
    let query = Query::parse(&uri.query);
    let title = unquote(&uri.fragment);
    let shared = |kind: &str, outbound: Map| {
        Ok(Shared {
            outbound,
            name: name_or(&title, kind, &host, port),
            shown: format!("{kind}://***@{}", host_port(&host, port)),
        })
    };
    let with = |mut to: Map, more: [(&str, Option<Map>); 2]| {
        for (key, value) in more {
            if let Some(value) = value {
                to.set(key, value);
            }
        }
        to
    };
    match scheme.as_str() {
        "vless" => {
            let (tls, transport) = tls_and_transport(&query, &host, false)?;
            let mut server = outbound("vless", &host, port);
            server.set("uuid", secret);
            server.set(
                "packet_encoding",
                query.first("packetEncoding").unwrap_or("xudp"),
            );
            if let Some(flow) = query.first("flow") {
                server.set("flow", flow);
            }
            shared(
                "vless",
                with(server, [("tls", tls), ("transport", transport)]),
            )
        }
        "trojan" => {
            let plain = query
                .first("security")
                .is_some_and(|s| s.to_lowercase() == "none");
            let (tls, transport) = tls_and_transport(&query, &host, !plain)?;
            let mut server = outbound("trojan", &host, port);
            server.set("password", secret);
            shared(
                "trojan",
                with(server, [("tls", tls), ("transport", transport)]),
            )
        }
        "hy2" | "hysteria2" => {
            let (tls, _) = tls_and_transport(&query, &host, true)?;
            let mut server = outbound("hysteria2", &host, port);
            server.set("password", secret);
            server.set("tls", tls);
            if query
                .first("obfs")
                .is_some_and(|o| o.to_lowercase() == "salamander")
            {
                let Some(password) = query.first("obfs-password") else {
                    return refused("Hysteria2 obfs=salamander requires obfs-password=");
                };
                server.set(
                    "obfs",
                    map! { "type" => "salamander", "password" => password },
                );
            }
            shared("hy2", server)
        }
        _ if is_proxy => proxy(&Proxy::parse(text)?, &title),
        _ => refused(format!(
            "Unsupported sing-box URI scheme: {}",
            quoted(&scheme)
        )),
    }
}

fn proxy(proxy: &Proxy, title: &str) -> Result<Shared> {
    let socks4 = proxy.scheme == "socks4a";
    let kind = if proxy.is_socks5() || socks4 {
        "socks"
    } else {
        "http"
    };
    let mut server = outbound(kind, &proxy.host, proxy.port);
    if kind == "socks" {
        server.set("version", if socks4 { "4a" } else { "5" });
    }
    if !proxy.user.is_empty() {
        server.set("username", proxy.user.as_str());
        server.set("password", proxy.password.as_str());
    }
    if proxy.scheme == "https" {
        server.set(
            "tls",
            map! { "enabled" => true, "server_name" => proxy.host.as_str() },
        );
    }
    let kind = if socks4 { "socks4a" } else { kind };
    Ok(Shared {
        outbound: server,
        name: name_or(title, kind, &proxy.host, proxy.port),
        shown: if socks4 {
            redact(&proxy.uri)
        } else {
            proxy.uri.clone()
        },
    })
}

fn decode_text(text: &str) -> Result<String> {
    let text = base64::decode_loose(strip(text)).and_then(|raw| String::from_utf8(raw).ok());
    text.map_or_else(|| refused("Invalid base64 encoding in proxy URI"), Ok)
}

/// Two forms: `METHOD:PASSWORD@HOST:PORT`, where the part before `@` can be Base64, and all in Base64.
fn shadowsocks(rest: &str) -> Result<Shared> {
    let (body, title) = rest.split_once('#').unwrap_or((rest, ""));
    let (body, query) = body.split_once('?').unwrap_or((body, ""));
    let body = body.trim_end_matches('/');
    let (login, server) = match body.rsplit_once('@') {
        Some((login, server)) => {
            let login = unquote(login);
            let login = if login.contains(':') {
                login
            } else {
                decode_text(&login)?
            };
            (login, server.to_string())
        }
        None => match decode_text(body)?.rsplit_once('@') {
            Some((login, server)) => (login.to_string(), server.to_string()),
            None => return refused("Invalid Shadowsocks URI: missing '@host:port'"),
        },
    };
    let Some((method, password)) = login.split_once(':') else {
        return refused("Invalid Shadowsocks URI: expected method:password");
    };
    let uri = split(&format!("ss://***@{server}"), "Shadowsocks host")?;
    let host = uri.host();
    let Ok(port) = uri.port() else {
        return refused("Invalid Shadowsocks port");
    };
    let Some(port) = port.filter(|p| *p != 0 && !host.is_empty()) else {
        return refused("Invalid Shadowsocks host or port");
    };
    let mut out = outbound("shadowsocks", &host, port);
    out.set("method", method);
    out.set("password", password);
    if let Some(plugin) = Query::parse(query).first("plugin") {
        let plugin = unquote(plugin);
        let (name, options) = match plugin.split_once(';') {
            Some((name, options)) => (name, Some(options)),
            None => (plugin.as_str(), None),
        };
        out.set("plugin", name);
        if let Some(options) = options {
            out.set("plugin_opts", options);
        }
    }
    Ok(Shared {
        outbound: out,
        name: name_or(&unquote(title), "ss", &host, port),
        shown: format!("ss://***@{}", host_port(&host, port)),
    })
}

fn tls_and_transport(
    query: &Query,
    host: &str,
    force_tls: bool,
) -> Result<(Option<Map>, Option<Map>)> {
    let first = |name| query.first(name).unwrap_or_default();
    let security = first("security").to_lowercase();
    let reality = security == "reality";
    let mut tls = None;
    if force_tls || reality || security == "tls" {
        let mut out = map! { "enabled" => true };
        let name = query
            .first("sni")
            .or_else(|| query.first("peer"))
            .unwrap_or(host);
        out.set("server_name", name);
        if query.is_on(["insecure", "allowInsecure"]) {
            out.set("insecure", true);
        }
        let alpn = unquote(first("alpn"));
        let alpn: Vec<_> = alpn
            .split(',')
            .map(strip)
            .filter(|a| !a.is_empty())
            .collect();
        if !alpn.is_empty() {
            out.set("alpn", alpn);
        }
        if let Some(browser) = query.first("fp").or(reality.then_some("chrome")) {
            out.set("utls", map! { "enabled" => true, "fingerprint" => browser });
        }
        if reality {
            let Some(key) = query.first("pbk") else {
                return refused("Reality URI requires pbk= public key query parameter");
            };
            let id = first("sid");
            out.set(
                "reality",
                map! { "enabled" => true, "public_key" => key, "short_id" => id },
            );
        }
        tls = Some(out);
    }

    let kind = query
        .first("type")
        .or_else(|| query.first("net"))
        .unwrap_or("tcp")
        .to_lowercase();
    let host = query.first("host");
    let path = unquote(first("path"));
    let path_or_root = if path.is_empty() { "/" } else { &path };
    let transport = match kind.as_str() {
        "ws" => {
            let mut out = map! { "type" => "ws", "path" => path_or_root };
            if let Some(host) = host {
                out.set("headers", map! { "Host" => host });
            }
            out
        }
        "grpc" => {
            let mut out = map! { "type" => "grpc" };
            let service = query
                .first("serviceName")
                .unwrap_or(path.trim_start_matches('/'));
            if !service.is_empty() {
                out.set("service_name", service);
            }
            out
        }
        "http" | "h2" => {
            let mut out = map! { "type" => "http", "path" => path_or_root };
            if let Some(host) = host {
                let hosts: Vec<_> = host
                    .split(',')
                    .map(strip)
                    .filter(|h| !h.is_empty())
                    .collect();
                out.set("host", hosts);
            }
            out
        }
        "httpupgrade" => {
            let mut out = map! { "type" => "httpupgrade", "path" => path_or_root };
            if let Some(host) = host {
                out.set("host", host);
            }
            out
        }
        "tcp" | "none" | "raw" => return Ok((tls, None)),
        other => {
            return refused(format!(
                "Unsupported sing-box transport type {}",
                quoted(other)
            ))
        }
    };
    Ok((tls, Some(transport)))
}

fn port_of(outbound: &Map) -> Option<u16> {
    let port = outbound.get("server_port")?.as_integer()?;
    u16::try_from(port).ok().filter(|p| *p != 0)
}

/// Keeps only known fields. An imported file must not name files on this device, or listen here.
pub fn checked(from: &Map) -> Result<Map> {
    let unknown = from.other_keys(&KEYS);
    if !unknown.is_empty() {
        let unknown = quoted_list(&unknown);
        return refused(format!(
            "Unsupported or untrusted sing-box outbound fields: {unknown}"
        ));
    }
    let text = |key| from.get(key).map(Value::to_text).unwrap_or_default();
    let kind = strip(&text("type")).to_lowercase();
    if !TYPES.contains(&kind.as_str()) {
        return refused(format!(
            "Unsupported sing-box outbound type {} (allowed: {})",
            quoted(&kind),
            TYPES.join(", ")
        ));
    }
    let server = host_token(&text("server"), "sing-box server")?;
    let Some(port) = port_of(from) else {
        let port = from.get("server_port").unwrap_or(&Value::Null).quoted();
        return refused(format!("Invalid sing-box server_port: {port}"));
    };
    let mut out = outbound(&kind, &server, port);
    for key in TEXT_KEYS {
        match from.given(key) {
            None => {}
            Some(Value::Text(text)) if !text.contains('\0') => out.set(key, text.as_str()),
            Some(_) => return refused(format!("Invalid sing-box outbound {}", quoted(key))),
        }
    }
    for key in ["up_mbps", "down_mbps"] {
        match from.given(key) {
            None => {}
            Some(value) if value.as_integer().is_some_and(|n| n >= 0) => {
                out.set(key, value.clone())
            }
            Some(_) => return refused(format!("Invalid sing-box outbound {}", quoted(key))),
        }
    }
    match from.given("udp_over_tcp") {
        None => {}
        Some(value @ (Value::Bool(_) | Value::Map(_))) => out.set("udp_over_tcp", value.clone()),
        Some(_) => return refused("Invalid sing-box udp_over_tcp field"),
    }
    if let Some(obfs) = from.given("obfs") {
        let Some(obfs) = object(obfs, &["type", "password"]) else {
            return refused("Invalid sing-box obfs block");
        };
        match (obfs.text("type"), obfs.text("password")) {
            (Some("salamander"), Some(password)) => {
                out.set(
                    "obfs",
                    map! { "type" => "salamander", "password" => password },
                );
            }
            _ => return refused("Unsupported sing-box obfs type"),
        }
    }
    if let Some(tls) = from.given("tls") {
        out.set("tls", checked_tls(tls)?);
    }
    if let Some(transport) = from.given("transport") {
        out.set("transport", checked_transport(transport)?);
    }
    Ok(out)
}

fn object<'a>(value: &'a Value, known: &[&str]) -> Option<&'a Map> {
    value
        .as_map()
        .filter(|map| map.other_keys(known).is_empty())
}

fn is_on(map: &Map, key: &str) -> bool {
    map.get(key).is_none_or(Value::is_true)
}

fn checked_tls(tls: &Value) -> Result<Map> {
    let Some(tls) = tls.as_map() else {
        return refused("sing-box tls field must be an object");
    };
    let unknown = tls.other_keys(&TLS_KEYS);
    if !unknown.is_empty() {
        let unknown = quoted_list(&unknown);
        return refused(format!(
            "Disallowed sing-box tls fields (file paths forbidden): {unknown}"
        ));
    }
    let mut out = map! { "enabled" => is_on(tls, "enabled") };
    if let Some(name) = tls.get("server_name").filter(|name| name.is_true()) {
        let name = name.to_text();
        let name = strip(&name);
        if !name.chars().all(|c| c.is_ascii_graphic()) {
            return refused("Invalid sing-box tls.server_name");
        }
        out.set("server_name", name);
    }
    if let Some(insecure) = tls.get("insecure") {
        out.set("insecure", insecure.is_true());
    }
    if let Some(alpn) = tls.given("alpn") {
        match alpn.as_texts() {
            Some(names) if names.iter().all(|n| !n.is_empty()) => out.set("alpn", names),
            _ => return refused("Invalid sing-box tls.alpn"),
        }
    }
    if let Some(utls) = tls.given("utls") {
        let Some(utls) = object(utls, &["enabled", "fingerprint"]) else {
            return refused("Invalid sing-box tls.utls");
        };
        let browser = utls
            .get("fingerprint")
            .map_or("chrome".into(), Value::to_text);
        out.set(
            "utls",
            map! { "enabled" => is_on(utls, "enabled"), "fingerprint" => browser },
        );
    }
    if let Some(reality) = tls.given("reality") {
        let Some(reality) = object(reality, &["enabled", "public_key", "short_id"]) else {
            return refused("Invalid sing-box tls.reality");
        };
        let text =
            |key| strip(&reality.get(key).map(Value::to_text).unwrap_or_default()).to_string();
        let (key, id) = (text("public_key"), text("short_id"));
        if key.is_empty() || key.contains(is_space) || id.contains(is_space) {
            return refused("Invalid sing-box reality public_key/short_id");
        }
        let enabled = is_on(reality, "enabled");
        out.set(
            "reality",
            map! { "enabled" => enabled, "public_key" => key, "short_id" => id },
        );
    }
    Ok(out)
}

fn checked_transport(transport: &Value) -> Result<Map> {
    let Some(from) = object(transport, &TRANSPORT_KEYS) else {
        return refused("Invalid sing-box transport block");
    };
    let kind = from
        .get("type")
        .map(Value::to_text)
        .unwrap_or_default()
        .to_lowercase();
    if !["ws", "grpc", "http", "httpupgrade"].contains(&kind.as_str()) {
        return refused(format!(
            "Unsupported sing-box transport type {}",
            quoted(&kind)
        ));
    }
    let mut out = map! { "type" => kind };
    for key in ["path", "service_name"] {
        match from.given(key) {
            None => {}
            Some(Value::Text(text)) if !text.contains('\0') => out.set(key, text.as_str()),
            Some(_) => return refused(format!("Invalid sing-box transport.{key}")),
        }
    }
    match from.given("host") {
        None => {}
        Some(host) if host.as_text().is_some() || host.as_texts().is_some() => {
            out.set("host", host.clone())
        }
        Some(_) => return refused("Invalid sing-box transport.host"),
    }
    if let Some(headers) = from.given("headers") {
        let one_line = |text: &str| !text.contains(['\n', '\r']);
        match headers.as_map() {
            Some(map)
                if map
                    .0
                    .iter()
                    .all(|(k, v)| one_line(k) && v.as_text().is_some_and(one_line)) =>
            {
                out.set("headers", map.clone());
            }
            _ => return refused("Invalid sing-box transport.headers"),
        }
    }
    Ok(out)
}

/// The first server in a `sing-box` config, and the text to show.
pub fn from_config(config: &Map) -> Result<(Map, String)> {
    let Some(outbounds) = config
        .get("outbounds")
        .and_then(Value::as_list)
        .filter(|l| !l.is_empty())
    else {
        return refused("sing-box JSON config must contain a non-empty 'outbounds' list");
    };
    let is_server = |map: &&Map| {
        let kind = map
            .get("type")
            .map(Value::to_text)
            .unwrap_or_default()
            .to_lowercase();
        !["direct", "block", "dns", "selector", "urltest"].contains(&kind.as_str())
            && map.get("server").is_some_and(Value::is_true)
    };
    match outbounds.iter().filter_map(Value::as_map).find(is_server) {
        Some(server) => {
            let server = checked(server)?;
            let shown = shown(&server);
            Ok((server, shown))
        }
        None => refused("sing-box JSON config contains no proxy outbound with a 'server' field"),
    }
}

/// The address of a server that went through `checked`.
pub fn shown(outbound: &Map) -> String {
    let text = |key| outbound.text(key).unwrap_or_default();
    let port = port_of(outbound).unwrap_or_default();
    format!(
        "{}://***@{}:{port}",
        text("type"),
        bracketed(text("server"))
    )
}

pub fn server(outbound: &Map) -> (&str, u16) {
    (
        outbound.text("server").unwrap_or_default(),
        port_of(outbound).unwrap_or(443),
    )
}

/// Connects to an address that is resolved already. TLS still checks the name.
pub fn with_server(outbound: &Map, ip: &str) -> Map {
    let mut out = outbound.clone();
    let host = server(outbound).0;
    if let Some(tls) = outbound.get("tls").and_then(Value::as_map) {
        if tls.text("server_name").unwrap_or_default().is_empty() && !is_address(host) {
            let mut tls = tls.clone();
            tls.set("server_name", host);
            out.set("tls", tls);
        }
    }
    out.set("server", ip);
    out
}

/// A SOCKS and HTTP proxy on this device only.
pub fn local_proxy_config(outbound: &Map, port: u16) -> Map {
    let mut proxy = outbound.clone();
    proxy.set("tag", "proxy");
    let listen = map! {
        "type" => "mixed", "tag" => "mixed-in", "listen" => "127.0.0.1", "listen_port" => port,
    };
    map! {
        "log" => map! { "level" => "warn", "timestamp" => false },
        "inbounds" => vec![listen],
        "outbounds" => vec![proxy],
        "route" => map! { "final" => "proxy" },
    }
}

/// The first `sing-box` version with rule actions and typed DNS servers.
pub const NEW_FORMAT: (u32, u32) = (1, 12);

pub fn tunnel_config(outbound: &Map, tun: &str, version: (u32, u32)) -> Map {
    let new = version >= NEW_FORMAT;
    let mut proxy = outbound.clone();
    proxy.set("tag", "proxy");
    proxy.set("routing_mark", MARK);
    let mut inbound = map! {
        "type" => "tun",
        "tag" => "tun-in",
        "interface_name" => tun,
        "address" => vec!["198.18.0.1/30"],
        "mtu" => 1400u32,
        "auto_route" => false,
        "strict_route" => false,
        "stack" => "system",
    };
    let mut outbounds = vec![
        proxy,
        map! { "type" => "direct", "tag" => "direct", "routing_mark" => MARK },
    ];
    let (dns, rules);
    if new {
        dns = map! {
            "type" => "tcp", "tag" => "remote-dns", "server" => "1.1.1.1", "server_port" => 53u32,
            "detour" => "proxy",
        };
        rules = vec![
            map! { "action" => "sniff" },
            map! { "protocol" => "dns", "action" => "hijack-dns" },
        ];
    } else {
        inbound.set("sniff", true);
        outbounds.push(map! { "type" => "dns", "tag" => "dns-out" });
        dns = map! { "tag" => "remote-dns", "address" => "tcp://1.1.1.1", "detour" => "proxy" };
        rules = vec![map! { "protocol" => "dns", "outbound" => "dns-out" }];
    }
    map! {
        "log" => map! { "level" => "warn", "timestamp" => false },
        "dns" => map! { "servers" => vec![dns], "final" => "remote-dns" },
        "inbounds" => vec![inbound],
        "outbounds" => outbounds,
        "route" => map! { "rules" => rules, "final" => "proxy", "default_mark" => MARK },
    }
}
